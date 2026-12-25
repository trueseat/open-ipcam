package org.trueopenseat.ipcam

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.ImageFormat
import android.graphics.Rect
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.hardware.display.DisplayManager
import android.media.ImageReader
import android.os.Build
import android.os.SystemClock
import android.util.Log
import android.view.Display
import android.view.Surface
import org.trueopenseat.ipcam.Picture.Dim

/**
 * Owns the camera and the H.264 encoder and keeps them going. All state lives on one
 * thread; public functions may be called from anywhere.
 *
 * Whatever goes wrong ends in [retry]: close everything, wait a little longer each time,
 * open again. A camera taken by another app is left alone until Android reports it free.
 */
class CameraEngine(
    context: Context,
    private val settings: Settings,
    prefs: Prefs,
    private val codecs: Codecs,
) {
    private val handler = SafeHandler.onNewThread("ipcam-camera") { retry("internal error: $it") }
    private val images = SafeHandler.onNewThread("ipcam-image")
    private val gl = GlPipe()
    private val cameras = context.getSystemService(CameraManager::class.java)
    private val displays = context.getSystemService(DisplayManager::class.java)

    private var running = false
    private var device: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var reader: ImageReader? = null
    private var glSurface: Surface? = null
    private var info: CameraCharacteristics? = null
    private var cameraId: String? = null
    private var openedMs = 0L
    private var failures = 0
    private var silentRuns = 0
    private var sizeIndex = 0
    private var declared = false

    private var encoder: VideoEncoder? = null
    private val attempts = Picture.encoderAttempts(codecs.h264)
    private var encoderFailures = 0
    private var encoderEverWorked = false
    private var h264Wanted = false
    @Volatile private var previewOn = false

    private var front = prefs.control("ffc") == "on"
    private var night = prefs.control("night_vision") == "on"
    private var torch = false
    private var focusHeld = false
    private var exposureLock = false
    private var whiteLock = false
    private var zoom = 100

    @Volatile private var rotation = 0
    @Volatile private var lastFrameMs = 0L
    private var lastFrameTsNs = 0L

    /** Size of the upright picture; null before the camera first opened. */
    @Volatile
    var pictureDim: Dim? = null
        private set

    /** Refreshed every few seconds; an old value means the camera thread hangs. */
    @Volatile
    var heartbeatMs = SystemClock.elapsedRealtime()
        private set

    fun start() = handler.post {
        if (running) return@post
        running = true
        displays.registerDisplayListener(displayListener, handler)
        cameras.registerAvailabilityCallback(availability, handler)
        handler.post(tick)
        open()
    }

    /** Asynchronous, so a hanging camera driver cannot block the caller. */
    fun release() {
        handler.post {
            running = false
            displays.unregisterDisplayListener(displayListener)
            cameras.unregisterAvailabilityCallback(availability)
            handler.removeCallbacksAndMessages(null)
            close()
            gl.release()
            images.looper.quitSafely()
            handler.looper.quitSafely()
        }
    }

    fun setH264Wanted(wanted: Boolean) = handler.post {
        h264Wanted = wanted
        handler.removeCallbacks(stopEncoder)
        // Clients that reconnect at once should not restart the codec.
        if (wanted) startEncoder() else handler.postDelayed(stopEncoder, 10_000)
    }

    fun setPreview(texture: SurfaceTexture?, dim: Dim) {
        if (texture != null) {
            val s = Surface(texture)
            previewOn = gl.addOutput("preview", s, dim, 30)
            s.release()
        } else {
            gl.removeOutput("preview")
            previewOn = false
        }
        handler.post { applyRequest() }
    }

    /** Null when accepted, else the reason. Called from server threads. */
    fun command(key: String, value: String): String? {
        val on = value == "on"
        val c = info ?: return "the camera is not available at the moment"
        when (key) {
            "torch" -> if (on && !hasTorch(c)) return "the active camera has no light"
            "focus" -> if (on && !hasFocus(c)) return "the active camera has a fixed focus"
            "zoom" -> {
                val z = value.toIntOrNull() ?: return "not a number"
                if (z !in 100..maxZoom(c)) return "zoom must be 100 to ${maxZoom(c)}"
            }
        }
        handler.post {
            when (key) {
                "ffc" -> if (front != on) {
                    front = on
                    resetControls()
                    sizeIndex = 0
                    failures = 0
                    close()
                    open()
                }
                "torch" -> torch = on
                "focus" -> {
                    focusHeld = on
                    if (on) triggerFocus()
                }
                "zoom" -> zoom = value.toInt()
                "night_vision" -> night = on
                "exposure_lock" -> exposureLock = on
                "whitebalance_lock" -> whiteLock = on
                "keyframe" -> encoder?.requestKeyframe()
            }
            if (key != "keyframe") applyRequest()
        }
        return null
    }

    // Opening and closing

    private val reopen = Runnable { open() }

    @SuppressLint("MissingPermission") // Checked by the service; a refusal is caught here.
    private fun open() {
        if (!running || device != null) return
        handler.removeCallbacks(reopen)
        Live.camera = Live.Camera.OPENING
        openedMs = SystemClock.elapsedRealtime()
        try {
            val id = pickCamera()
            val c = cameras.getCameraCharacteristics(id)
            cameraId = id
            info = c
            if (!declared) declareControls()
            handler.removeCallbacks(openTimeout)
            handler.postDelayed(openTimeout, 15_000)
            cameras.openCamera(id, DeviceCallback(), handler)
        } catch (e: CameraAccessException) {
            val blocked = e.reason == CameraAccessException.CAMERA_DISABLED
            retry("cannot open: ${e.message}", if (blocked) Live.Camera.BLOCKED else Live.Camera.BUSY)
        } catch (e: SecurityException) {
            retry("not allowed: ${e.message}", Live.Camera.BLOCKED)
        }
    }

    private val openTimeout = Runnable { if (session == null) retry("camera did not open in time") }

    private fun pickCamera(): String {
        val ids = cameras.cameraIdList
        check(ids.isNotEmpty()) { "this device has no camera" }
        val want = if (front) CameraMetadata.LENS_FACING_FRONT else CameraMetadata.LENS_FACING_BACK
        return ids.firstOrNull { facing(it) == want } ?: ids.first()
    }

    private fun facing(id: String) = cameras.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING)

    private inner class DeviceCallback : CameraDevice.StateCallback() {
        private var mine: CameraDevice? = null

        override fun onOpened(d: CameraDevice) {
            mine = d
            if (!running || device != null) {
                d.close()
                return
            }
            device = d
            createSession(d)
        }

        override fun onDisconnected(d: CameraDevice) {
            d.close()
            if (device == null || device === d) {
                sizeIndex = 0
                retry("taken by another app", Live.Camera.BUSY)
            }
        }

        override fun onError(d: CameraDevice, error: Int) {
            d.close()
            if (device != null && device !== d) return
            val busy = error == ERROR_CAMERA_IN_USE || error == ERROR_MAX_CAMERAS_IN_USE
            val state = when {
                busy -> Live.Camera.BUSY
                error == ERROR_CAMERA_DISABLED -> Live.Camera.BLOCKED
                else -> Live.Camera.FAILED
            }
            retry("camera error $error", state)
        }

        override fun onClosed(d: CameraDevice) {
            if (d === mine) mine = null
        }
    }

    private fun createSession(d: CameraDevice) {
        val map = info?.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
        val yuv = map?.getOutputSizes(ImageFormat.YUV_420_888).orEmpty().map { Dim(it.width, it.height) }
        val tex = map?.getOutputSizes(SurfaceTexture::class.java).orEmpty().map { Dim(it.width, it.height) }.toSet()
        // One size for both streams, so that JPEG and H.264 show the same picture.
        val sizes = Picture.candidates(yuv.filter { it in tex }.ifEmpty { yuv }, settings.height)
        if (sizes.isEmpty()) return retry("no usable picture size")
        val dim = sizes[sizeIndex % sizes.size]
        Log.i(TAG, "camera $cameraId at ${dim.width}x${dim.height}")

        val r = ImageReader.newInstance(dim.width, dim.height, ImageFormat.YUV_420_888, 3)
        reader = r
        r.setOnImageAvailableListener(::onImage, images)
        val g = gl.newInput(dim)
        glSurface = g
        pictureDim = dim
        updateRotation()
        val callback = object : CameraCaptureSession.StateCallback() {
            override fun onConfigured(s: CameraCaptureSession) {
                if (device !== d) return
                handler.removeCallbacks(openTimeout)
                session = s
                lastFrameMs = SystemClock.elapsedRealtime()
                applyRequest()
                if (h264Wanted) startEncoder()
            }

            override fun onConfigureFailed(s: CameraCaptureSession) {
                if (device !== d) return
                sizeIndex++
                retry("streams refused at ${dim.width}x${dim.height}")
            }
        }
        try {
            if (Build.VERSION.SDK_INT >= 28) {
                val outputs = listOf(OutputConfiguration(r.surface), OutputConfiguration(g))
                val type = SessionConfiguration.SESSION_REGULAR
                d.createCaptureSession(SessionConfiguration(type, outputs, { handler.post(it) }, callback))
            } else {
                @Suppress("DEPRECATION")
                d.createCaptureSession(listOf(r.surface, g), callback, handler)
            }
        } catch (e: CameraAccessException) {
            retry("no session: ${e.message}")
        }
    }

    private fun close() {
        handler.removeCallbacks(openTimeout)
        endEncoder()
        session = null
        runCatching { device?.close() }
        device = null
        val r = reader
        reader = null
        // On the thread that uses the images, so none is open.
        if (r != null) images.post { r.close() }
        glSurface = null
        Live.camera = Live.Camera.CLOSED
    }

    private fun retry(why: String, state: Live.Camera = Live.Camera.FAILED) {
        if (!running) return
        val wait = Picture.backoffMs(failures++)
        Log.w(TAG, "$why; next attempt in $wait ms")
        close()
        Live.camera = state
        handler.removeCallbacks(reopen)
        handler.postDelayed(reopen, wait)
    }

    private val availability = object : CameraManager.AvailabilityCallback() {
        override fun onCameraAvailable(id: String) {
            // Also called right after our own close(), hence only while another app had it.
            if (id == cameraId && device == null && Live.camera == Live.Camera.BUSY) {
                failures = 0
                handler.removeCallbacks(reopen)
                handler.postDelayed(reopen, 1000)
            }
        }
    }

    private val tick = object : Runnable {
        override fun run() {
            handler.postDelayed(this, 5000)
            val now = SystemClock.elapsedRealtime()
            heartbeatMs = now
            if (session == null) return
            if (now - lastFrameMs > 10_000) {
                // Endless silence at one size: the device may not cope with it.
                if (++silentRuns % 3 == 0) sizeIndex++
                retry("no frames")
                return
            }
            if (Live.camera == Live.Camera.STREAMING && now - openedMs > 30_000) {
                failures = 0
                silentRuns = 0
            }
            val e = encoder
            if (e != null && now - e.lastOutputMs > 8000) encoderFailed(e, "no output")
            else if (e != null && e.worked) {
                encoderEverWorked = true
                // Keeps the codec and size that work, but not the long waiting time.
                if (now - e.startedMs > 60_000) encoderFailures %= attempts.size
            }
        }
    }

    // Frames

    private fun onImage(r: ImageReader) {
        val image = r.acquireLatestImage() ?: return
        image.use {
            lastFrameMs = SystemClock.elapsedRealtime()
            if (Live.camera == Live.Camera.OPENING) Live.camera = Live.Camera.STREAMING
            val ns = it.timestamp
            if (ns - lastFrameTsNs in 0 until 800_000_000L / settings.fps) return
            lastFrameTsNs = ns
            val (y, u, v) = it.planes
            NativeBridge.pushYuv(
                y.buffer, u.buffer, v.buffer, it.width, it.height,
                y.rowStride, u.rowStride, u.pixelStride, ns / 1000, rotation,
            )
        }
    }

    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(id: Int) = Unit
        override fun onDisplayRemoved(id: Int) = Unit
        override fun onDisplayChanged(id: Int) {
            if (id == Display.DEFAULT_DISPLAY) updateRotation()
        }
    }

    private fun updateRotation() {
        val c = info ?: return
        val degrees = 90 * (displays.getDisplay(Display.DEFAULT_DISPLAY)?.rotation ?: 0)
        val sensor = c.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0
        val isFront = c.get(CameraCharacteristics.LENS_FACING) == CameraMetadata.LENS_FACING_FRONT
        val r = Picture.rotation(sensor, degrees, isFront, settings.rotation)
        val turned = r % 180 != rotation % 180
        rotation = r
        gl.rotation = r
        if (turned && encoder != null) {
            endEncoder()
            startEncoder()
        }
    }

    /** Clockwise turn from the sensor to the upright picture. */
    val currentRotation get() = rotation

    // H.264

    private val stopEncoder = Runnable {
        endEncoder()
        applyRequest()
    }
    private val restartEncoder = Runnable { if (h264Wanted) startEncoder() }

    private fun startEncoder() {
        handler.removeCallbacks(restartEncoder)
        val dim = pictureDim
        if (encoder != null || session == null || dim == null || attempts.isEmpty()) return
        val (codec, sixths) = attempts[encoderFailures % attempts.size]
        try {
            val size = VideoEncoder.scaled(dim, sixths).turned(rotation)
            encoder = VideoEncoder(codec, gl, size, settings.fps, handler, ::encoderFailed)
            applyRequest()
        } catch (e: Exception) { // IOException, or whatever the codec throws
            Log.w(TAG, "$codec at $sixths/6 of the size", e)
            encoderBackoff()
        }
    }

    private fun encoderFailed(e: VideoEncoder, why: String) {
        if (e !== encoder) return
        Log.w(TAG, "H.264 encoder: $why")
        endEncoder()
        encoderBackoff()
    }

    private fun encoderBackoff() {
        handler.removeCallbacks(restartEncoder)
        encoderFailures++
        if (!encoderEverWorked && encoderFailures >= 2 * attempts.size) return codecs.h264Failed()
        // Quickly through all possibilities first: a client is waiting.
        val round = encoderFailures / attempts.size
        handler.postDelayed(restartEncoder, if (round == 0) 100 else Picture.backoffMs(round - 1))
    }

    private fun endEncoder() {
        if (encoder?.worked == true) encoderEverWorked = true
        encoder?.release()
        encoder = null
    }

    // Controls

    private fun hasTorch(c: CameraCharacteristics) = c.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true
    private fun afModes(c: CameraCharacteristics) =
        c.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES) ?: IntArray(0)
    private fun hasFocus(c: CameraCharacteristics) = CameraMetadata.CONTROL_AF_MODE_AUTO in afModes(c)
    private fun maxZoom(c: CameraCharacteristics) =
        ((c.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 1f) * 100).toInt().coerceAtLeast(100)
    private fun hasNightScene(c: CameraCharacteristics) =
        c.get(CameraCharacteristics.CONTROL_AVAILABLE_SCENE_MODES)
            ?.contains(CameraMetadata.CONTROL_SCENE_MODE_NIGHT) == true
    private fun fpsRange(c: CameraCharacteristics, dark: Boolean) = Picture.fpsRange(
        c.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES).orEmpty().map { it.lower to it.upper },
        settings.fps, dark,
    )

    private fun resetControls() {
        // Reported values must not claim more than the new camera does.
        for ((k, v) in listOf(
            "torch" to "off", "focus" to "off", "exposure_lock" to "off",
            "whitebalance_lock" to "off", "zoom" to "100",
        )) NativeBridge.setSetting(k, v)
        torch = false
        focusHeld = false
        exposureLock = false
        whiteLock = false
        zoom = 100
    }

    /** Offers what at least one of the two cameras has. */
    private fun declareControls() {
        val all = cameras.cameraIdList.map { cameras.getCameraCharacteristics(it) }
        val sides = all.mapNotNull { it.get(CameraCharacteristics.LENS_FACING) }
        fun any(test: (CameraCharacteristics) -> Boolean) = all.any(test)
        fun switch(key: String, on: Boolean) =
            NativeBridge.declareSetting(key, if (on) "on" else "off", "on,off")
        if (CameraMetadata.LENS_FACING_FRONT in sides && CameraMetadata.LENS_FACING_BACK in sides) switch("ffc", front)
        if (any(::hasTorch)) switch("torch", false)
        if (any(::hasFocus)) switch("focus", false)
        if (any { hasNightScene(it) || fpsRange(it, true) != fpsRange(it, false) }) switch("night_vision", night)
        if (any { it.get(CameraCharacteristics.CONTROL_AE_LOCK_AVAILABLE) == true }) switch("exposure_lock", false)
        if (any { it.get(CameraCharacteristics.CONTROL_AWB_LOCK_AVAILABLE) == true }) switch("whitebalance_lock", false)
        if (any { maxZoom(it) > 100 }) NativeBridge.declareSetting("zoom", "100", "")
        declared = true
    }

    private fun request(d: CameraDevice, c: CameraCharacteristics): CaptureRequest.Builder {
        val b = d.createCaptureRequest(CameraDevice.TEMPLATE_RECORD)
        reader?.let { b.addTarget(it.surface) }
        if (encoder != null || previewOn) glSurface?.let(b::addTarget)
        fpsRange(c, night)?.let {
            b.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, android.util.Range(it.first, it.second))
        }
        b.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_ON)
        if (torch && hasTorch(c)) {
            b.set(CaptureRequest.FLASH_MODE, CameraMetadata.FLASH_MODE_TORCH)
        } else if (night && hasNightScene(c)) {
            b.set(CaptureRequest.CONTROL_MODE, CameraMetadata.CONTROL_MODE_USE_SCENE_MODE)
            b.set(CaptureRequest.CONTROL_SCENE_MODE, CameraMetadata.CONTROL_SCENE_MODE_NIGHT)
        }
        if (c.get(CameraCharacteristics.CONTROL_AE_LOCK_AVAILABLE) == true) {
            b.set(CaptureRequest.CONTROL_AE_LOCK, exposureLock)
        }
        if (c.get(CameraCharacteristics.CONTROL_AWB_LOCK_AVAILABLE) == true) {
            b.set(CaptureRequest.CONTROL_AWB_LOCK, whiteLock)
        }
        val modes = afModes(c)
        val continuous = listOf(
            CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_VIDEO,
            CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE,
        ).firstOrNull { it in modes }
        val af = if (focusHeld && hasFocus(c)) CameraMetadata.CONTROL_AF_MODE_AUTO else continuous
        if (af != null) b.set(CaptureRequest.CONTROL_AF_MODE, af)
        val area = c.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
        if (area != null && zoom > 100) {
            val factor = zoom.coerceAtMost(maxZoom(c))
            val w = area.width() * 100 / factor
            val h = area.height() * 100 / factor
            val x = (area.width() - w) / 2
            val y = (area.height() - h) / 2
            b.set(CaptureRequest.SCALER_CROP_REGION, Rect(x, y, x + w, y + h))
        }
        return b
    }

    private fun applyRequest() = capture { s, b -> s.setRepeatingRequest(b.build(), null, handler) }

    /** Focuses once; the repeating request then keeps that focus. */
    private fun triggerFocus() {
        applyRequest()
        capture { s, b ->
            b.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_START)
            s.capture(b.build(), null, handler)
        }
    }

    private inline fun capture(use: (CameraCaptureSession, CaptureRequest.Builder) -> Unit) {
        val s = session ?: return
        val d = device ?: return
        val c = info ?: return
        try {
            use(s, request(d, c))
        } catch (e: CameraAccessException) {
            retry("request refused: ${e.message}")
        } catch (e: IllegalStateException) {
            retry("session closed: ${e.message}")
        }
    }
}
