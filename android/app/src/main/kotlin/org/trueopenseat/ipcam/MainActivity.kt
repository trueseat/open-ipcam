package org.trueopenseat.ipcam

import android.animation.ObjectAnimator
import android.annotation.SuppressLint
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Intent
import android.graphics.SurfaceTexture
import android.net.Uri
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.view.TextureView
import android.view.View
import android.view.WindowInsets
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.Spinner
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast
import java.net.Inet4Address
import java.net.NetworkInterface
import java.net.SocketException
import java.util.Locale
import android.provider.Settings as SystemSettings

/** The only real screen: set-up on first use, afterwards status and instructions. */
class MainActivity : Activity() {
    private lateinit var prefs: Prefs
    private val handler = Handler(Looper.getMainLooper())
    private var editing = false
    private var startAfterGrant = false
    private var bothCameras = false

    private val heights = listOf(1080, 720, 480, 360)
    private val rates = listOf(5, 10, 15, 20, 30)
    private val turns = listOf(0, 90, 180, 270)

    private fun <T : View> v(id: Int): T = findViewById(id)
    private fun text(id: Int) = v<EditText>(id).text.toString()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        prefs = Prefs(this)
        setContentView(R.layout.activity_main)
        fitScreen()
        editing = savedInstanceState?.getBoolean("editing") ?: !prefs.setupDone
        startAfterGrant = savedInstanceState?.getBoolean("start_after_grant") ?: false
        fillForm(prefs.load())

        v<View>(R.id.camera_button).setOnClickListener { ask(false) }
        v<View>(R.id.battery_button).setOnClickListener { askBattery() }
        v<View>(R.id.unused_button).setOnClickListener { openUnusedSettings() }
        v<View>(R.id.vendor_button).setOnClickListener { openVendorSettings() }
        v<View>(R.id.start).setOnClickListener { saveAndStart() }
        v<View>(R.id.stop).setOnClickListener {
            CameraService.stop(this)
            showPreview(false)
            editing = true
            show()
        }
        v<View>(R.id.edit).setOnClickListener {
            if (editing) {
                editing = false
                show()
            } else {
                openSettings()
            }
        }
        v<Switch>(R.id.more).setOnCheckedChangeListener { _, on -> visible(R.id.more_group, on) }
        v<Switch>(R.id.tls_only).setOnCheckedChangeListener { _, on -> v<View>(R.id.onvif).isEnabled = !on }
        // onClick rather than onChange: only when the user does it, not on restore.
        v<Switch>(R.id.reopen).setOnClickListener {
            if (v<Switch>(R.id.reopen).isChecked && !SystemSettings.canDrawOverlays(this)) askOverlay()
        }
        v<View>(R.id.switch_camera).setOnClickListener {
            CameraService.chooseCamera(this, !prefs.frontCamera)
            showLens()
            show()
        }
        v<View>(R.id.preview_button).setOnClickListener { showPreview(preview == null) }
        v<View>(R.id.copy_own).setOnClickListener { copy(R.id.ha_own) }
        v<View>(R.id.copy_ipwebcam).setOnClickListener { copy(R.id.ha_ipwebcam) }
        v<View>(R.id.copy_onvif).setOnClickListener { copy(R.id.ha_onvif) }
    }

    override fun onSaveInstanceState(out: Bundle) {
        super.onSaveInstanceState(out)
        out.putBoolean("editing", editing)
        out.putBoolean("start_after_grant", startAfterGrant)
    }

    override fun onResume() {
        super.onResume()
        // Whatever stopped the service meanwhile, opening the app brings it back.
        if (prefs.enabled) {
            if (Permissions.camera(this)) CameraService.start(this, visible = true) else editing = true
        }
        bothCameras = hasBothCameras()
        handler.post(tick)
    }

    override fun onPause() {
        handler.removeCallbacks(tick)
        showPreview(false)
        super.onPause()
    }

    private val tick = object : Runnable {
        override fun run() {
            show()
            reattachPreview()
            handler.postDelayed(this, 1000)
        }
    }

    // Set-up

    private fun openSettings() {
        editing = true
        // Home Assistant may have switched the camera since the form was filled.
        showLens()
        show()
        // Runs after the layout that makes room for the card.
        v<View>(R.id.setup_card).post {
            ObjectAnimator.ofInt(v<View>(R.id.scroll), "scrollY", v<View>(R.id.setup_card).top).start()
        }
    }

    private fun showLens() = v<Spinner>(R.id.lens).setSelection(if (prefs.frontCamera) 1 else 0)

    private fun hasBothCameras(): Boolean = try {
        val cameras = getSystemService(CameraManager::class.java)
        val sides = cameras.cameraIdList.map {
            cameras.getCameraCharacteristics(it).get(CameraCharacteristics.LENS_FACING)
        }
        CameraMetadata.LENS_FACING_FRONT in sides && CameraMetadata.LENS_FACING_BACK in sides
    } catch (_: CameraAccessException) {
        false
    } catch (_: RuntimeException) { // some drivers throw this for a camera that is gone
        false
    }

    private fun fillForm(s: Settings) {
        v<EditText>(R.id.name).setText(s.name)
        v<EditText>(R.id.username).setText(s.username)
        v<EditText>(R.id.password).setText(s.password)
        v<EditText>(R.id.port).setText(String.format(Locale.ROOT, "%d", s.port))
        v<Switch>(R.id.sound).isChecked = s.microphone
        v<Switch>(R.id.boot).isChecked = s.startOnBoot
        v<Switch>(R.id.reopen).isChecked = s.selfReopen
        v<Switch>(R.id.onvif).isChecked = s.onvif
        v<Switch>(R.id.tls_only).isChecked = s.tlsOnly
        v<View>(R.id.onvif).isEnabled = !s.tlsOnly
        v<Switch>(R.id.record).isChecked = s.recordOnMotion
        choices(R.id.lens, listOf(R.string.lens_back, R.string.lens_front).map(::getString), if (prefs.frontCamera) 1 else 0)
        choices(R.id.resolution, heights.map { "$it" }, heights.indexOf(s.height))
        choices(R.id.fps, rates.map { "$it" }, rates.indexOf(s.fps))
        val names = turns.map { if (it == 0) getString(R.string.rotation_auto) else getString(R.string.rotation_extra, it) }
        choices(R.id.rotation, names, turns.indexOf(s.rotation))
        // Before Android 11 the camera comes back without help.
        visible(R.id.reopen_group, Build.VERSION.SDK_INT >= 30)
    }

    private fun choices(id: Int, names: List<String>, selected: Int) {
        val a = ArrayAdapter(this, android.R.layout.simple_spinner_item, names)
        a.setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item)
        v<Spinner>(id).adapter = a
        v<Spinner>(id).setSelection(selected.coerceAtLeast(0))
    }

    private fun readForm() = prefs.load().copy(
        name = text(R.id.name).trim(),
        username = text(R.id.username).trim(),
        password = text(R.id.password),
        port = text(R.id.port).toIntOrNull() ?: 0,
        microphone = v<Switch>(R.id.sound).isChecked,
        startOnBoot = v<Switch>(R.id.boot).isChecked,
        selfReopen = v<Switch>(R.id.reopen).isChecked,
        onvif = v<Switch>(R.id.onvif).isChecked,
        tlsOnly = v<Switch>(R.id.tls_only).isChecked,
        recordOnMotion = v<Switch>(R.id.record).isChecked,
        height = heights[v<Spinner>(R.id.resolution).selectedItemPosition],
        fps = rates[v<Spinner>(R.id.fps).selectedItemPosition],
        rotation = turns[v<Spinner>(R.id.rotation).selectedItemPosition],
    )

    private fun saveAndStart() {
        val s = readForm()
        val problem = when (s.problem()) {
            Settings.Problem.NAME -> getString(R.string.problem_name)
            Settings.Problem.PORT -> getString(R.string.problem_port)
            Settings.Problem.LOGIN -> getString(R.string.problem_login, Settings.MIN_PASSWORD)
            null -> null
        }
        if (s.problem() == Settings.Problem.PORT) v<Switch>(R.id.more).isChecked = true
        v<TextView>(R.id.problem).text = problem
        visible(R.id.problem, problem != null)
        if (problem != null) return
        prefs.save(s)
        if (bothCameras) prefs.saveControl("ffc", if (v<Spinner>(R.id.lens).selectedItemPosition == 1) "on" else "off")
        if (!Permissions.camera(this) || (s.microphone && !Permissions.microphone(this))) return ask(true)
        startNow()
    }

    private fun startNow() {
        prefs.setupDone = true
        prefs.enabled = true
        editing = false
        CameraService.start(this, visible = true, reload = true)
        show()
        v<View>(R.id.scroll).scrollTo(0, 0)
    }

    private fun ask(thenStart: Boolean) {
        startAfterGrant = thenStart
        val missing = Permissions.missing(this, v<Switch>(R.id.sound).isChecked)
        if (missing.isNotEmpty()) requestPermissions(missing, 1)
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<String>, results: IntArray) {
        if (results.isEmpty()) return // interrupted; the user can tap again
        when {
            !Permissions.camera(this) -> {
                if (!shouldShowRequestPermissionRationale(android.Manifest.permission.CAMERA)) {
                    Toast.makeText(this, R.string.permission_denied, Toast.LENGTH_LONG).show()
                    open(Intent(SystemSettings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri()))
                }
            }
            // A refused microphone must not hold up the camera.
            startAfterGrant -> startNow()
        }
        startAfterGrant = false
        show()
    }

    private fun packageUri() = Uri.fromParts("package", packageName, null)

    private fun open(i: Intent): Boolean = try {
        startActivity(i)
        true
    } catch (_: ActivityNotFoundException) {
        false
    } catch (_: SecurityException) { // exists, but is not for other apps
        false
    }

    // Google Play restricts this request to some kinds of apps; a camera that has to
    // answer at any time cannot do without the exemption.
    @SuppressLint("BatteryLife")
    private fun askBattery() {
        open(Intent(SystemSettings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, packageUri())) ||
            open(Intent(SystemSettings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
    }

    /** What AndroidX's createManageUnusedAppRestrictionsIntent() opens. */
    private fun openUnusedSettings() {
        val action = if (Build.VERSION.SDK_INT == 30) Intent.ACTION_AUTO_REVOKE_PERMISSIONS
        else SystemSettings.ACTION_APPLICATION_DETAILS_SETTINGS
        open(Intent(action, packageUri())) ||
            open(Intent(SystemSettings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri()))
    }

    private fun askOverlay() {
        open(Intent(SystemSettings.ACTION_MANAGE_OVERLAY_PERMISSION, packageUri())) ||
            open(Intent(SystemSettings.ACTION_MANAGE_OVERLAY_PERMISSION))
    }

    private fun openVendorSettings() {
        for ((pkg, cls) in VENDOR_SCREENS) if (open(Intent().setComponent(ComponentName(pkg, cls)))) return
        Toast.makeText(this, R.string.vendor_none, Toast.LENGTH_LONG).show()
        open(Intent(SystemSettings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri()))
    }

    // Status

    private fun visible(id: Int, on: Boolean) {
        v<View>(id).visibility = if (on) View.VISIBLE else View.GONE
    }

    private fun show() {
        val s = prefs.load()
        val on = prefs.enabled
        // The start button is part of the form, so a stopped camera needs it on screen.
        if (!on) editing = true
        visible(R.id.intro, !prefs.setupDone)
        visible(R.id.status_card, prefs.setupDone)
        visible(R.id.ha_card, on)
        visible(R.id.setup_card, editing)
        visible(R.id.stop, on)
        visible(R.id.edit, on)
        v<Button>(R.id.edit).setText(if (editing) R.string.edit_close else R.string.edit)
        visible(R.id.switch_camera, on && bothCameras)
        v<Button>(R.id.switch_camera).setText(if (prefs.frontCamera) R.string.use_back else R.string.use_front)
        visible(R.id.lens_group, bothCameras)
        val streaming = Live.camera == Live.Camera.STREAMING
        visible(R.id.preview_button, on && streaming)
        v<Button>(R.id.start).setText(if (on) R.string.save else R.string.start)

        val camera = Permissions.camera(this)
        button(R.id.camera_button, camera, R.string.camera_allow, R.string.camera_allowed)
        val battery = Permissions.unrestrictedBattery(this)
        button(R.id.battery_button, battery, R.string.battery_allow, R.string.battery_allowed)

        visible(R.id.unused_group, Build.VERSION.SDK_INT >= 30)
        val paused = Permissions.mayBePaused(this)
        button(R.id.unused_button, !paused, R.string.unused_allow, R.string.unused_allowed)

        v<TextView>(R.id.status).text = statusText()
        val ip = address()
        v<TextView>(R.id.address).text =
            if (ip == null) getString(R.string.no_address)
            else getString(R.string.address, "${if (s.tlsOnly) "https" else "http"}://$ip:${s.port}/")
        val fingerprint = Live.fingerprint?.takeIf { s.tlsOnly }
        v<TextView>(R.id.fingerprint).text = fingerprint?.let { getString(R.string.fingerprint, it) }
        visible(R.id.fingerprint, fingerprint != null)
        val host = ip ?: "?"
        v<TextView>(R.id.ha_own).text = getString(R.string.ha_own, host, s.port, s.username, s.password)
        v<TextView>(R.id.ha_ipwebcam).text = getString(R.string.ha_ipwebcam, host, s.port, s.username, s.password)
        v<TextView>(R.id.ha_onvif).text = getString(R.string.ha_onvif, host, s.port, s.username, s.password)
        for (id in listOf(R.id.ha_ipwebcam, R.id.copy_ipwebcam)) visible(id, !s.tlsOnly)
        for (id in listOf(R.id.ha_onvif, R.id.copy_onvif)) visible(id, s.onvif && !s.tlsOnly)

        val hints = listOfNotNull(
            getString(R.string.hint_camera).takeIf { !camera },
            getString(R.string.hint_unused).takeIf { paused },
            getString(R.string.hint_battery).takeIf { !battery },
            getString(R.string.hint_notifications).takeIf { !Permissions.notifications(this) },
            getString(R.string.hint_overlay).takeIf { s.selfReopen && !SystemSettings.canDrawOverlays(this) },
        )
        v<TextView>(R.id.hints).text = hints.joinToString("\n")
        visible(R.id.hints, on && hints.isNotEmpty())
    }

    private fun button(id: Int, done: Boolean, ask: Int, ok: Int) {
        v<Button>(id).isEnabled = !done
        v<Button>(id).setText(if (done) ok else ask)
    }

    private fun statusText(): String {
        Live.serverError?.let { return getString(R.string.status_server_error, it) }
        return getString(
            when (Live.service) {
                Live.Service.STOPPED -> R.string.status_stopped
                Live.Service.WAITING -> R.string.status_waiting
                Live.Service.RUNNING -> when (Live.camera) {
                    Live.Camera.BUSY -> R.string.status_busy
                    Live.Camera.BLOCKED -> R.string.status_blocked
                    Live.Camera.FAILED -> R.string.status_failed
                    Live.Camera.STREAMING -> R.string.channel_service
                    else -> R.string.status_opening
                }
            },
        )
    }

    /** The address in the home network; Wi-Fi before cable before anything else. */
    private fun address(): String? = try {
        NetworkInterface.getNetworkInterfaces().asSequence().filter { it.isUp && !it.isLoopback }
            .sortedBy { listOf("wlan", "eth").indexOfFirst(it.name::startsWith).let { i -> if (i < 0) 9 else i } }
            .flatMap { it.inetAddresses.asSequence() }
            .firstOrNull { it is Inet4Address && it.isSiteLocalAddress }?.hostAddress
    } catch (_: SocketException) {
        null
    }

    private fun copy(id: Int) {
        val clip = ClipData.newPlainText(getString(R.string.app_name), v<TextView>(id).text)
        // Keeps the password out of the system's clipboard preview.
        val key = if (Build.VERSION.SDK_INT >= 33) ClipDescription.EXTRA_IS_SENSITIVE else "android.content.extra.IS_SENSITIVE"
        clip.description.extras = PersistableBundle().apply { putBoolean(key, true) }
        getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
        if (Build.VERSION.SDK_INT < 33) Toast.makeText(this, R.string.copied, Toast.LENGTH_SHORT).show()
    }

    // Preview

    private var preview: TextureView? = null

    /** The view exists only while it shows something: removing it ends the output. */
    private fun showPreview(on: Boolean) {
        val frame = v<FrameLayout>(R.id.preview_frame)
        frame.removeAllViews()
        preview = null
        val engine = Live.engine
        val d = engine?.pictureDim?.turned(engine.currentRotation)
        previewDim = d
        if (on && d != null) {
            val width = v<View>(R.id.column).width - (64 * resources.displayMetrics.density).toInt()
            val limit = resources.displayMetrics.heightPixels * 6 / 10
            val scale = minOf(width.toFloat() / d.width, limit.toFloat() / d.height)
            preview = TextureView(this).also {
                it.contentDescription = getString(R.string.preview_description)
                it.surfaceTextureListener = previewListener
                frame.addView(it, (d.width * scale).toInt(), (d.height * scale).toInt())
            }
        }
        v<Button>(R.id.preview_button).setText(if (preview != null) R.string.preview_hide else R.string.preview_show)
    }

    /** The engine that draws into the preview. */
    private var previewEngine: CameraEngine? = null

    /** The picture the preview was laid out for. */
    private var previewDim: Picture.Dim? = null

    /**
     * New settings bring a new engine, which knows nothing of the preview; the other
     * camera may have a picture of another shape.
     */
    private fun reattachPreview() {
        val engine = Live.engine
        val dim = engine?.pictureDim?.turned(engine.currentRotation)
        if (preview == null || dim == null || (engine === previewEngine && dim == previewDim)) return
        // A new texture, since the old engine may still hold this one.
        showPreview(true)
    }

    private val previewListener = object : TextureView.SurfaceTextureListener {
        override fun onSurfaceTextureAvailable(t: SurfaceTexture, w: Int, h: Int) {
            previewEngine = Live.engine
            previewEngine?.setPreview(t, Picture.Dim(w, h))
        }

        override fun onSurfaceTextureSizeChanged(t: SurfaceTexture, w: Int, h: Int) = onSurfaceTextureAvailable(t, w, h)

        /** False: the engine releases the texture when it has stopped drawing. */
        override fun onSurfaceTextureDestroyed(t: SurfaceTexture): Boolean {
            val engine = previewEngine ?: return true
            previewEngine = null
            engine.endPreview()
            return false
        }

        override fun onSurfaceTextureUpdated(t: SurfaceTexture) = Unit
    }

    /** Leaves room for system bars and keyboard, and limits the width on tablets. */
    private fun fitScreen() {
        val scroll = v<View>(R.id.scroll)
        scroll.setOnApplyWindowInsetsListener { view, insets ->
            if (Build.VERSION.SDK_INT >= 30) {
                val i = insets.getInsets(
                    WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout() or WindowInsets.Type.ime(),
                )
                view.setPadding(i.left, i.top, i.right, i.bottom)
            }
            insets
        }
        val widest = (640 * resources.displayMetrics.density).toInt()
        if (resources.displayMetrics.widthPixels > widest) {
            v<View>(R.id.column).layoutParams = v<View>(R.id.column).layoutParams.apply { width = widest }
        }
    }

    private companion object {
        /** Undocumented and changing; a miss falls through to the next. */
        val VENDOR_SCREENS = listOf(
            "com.miui.securitycenter" to "com.miui.permcenter.autostart.AutoStartManagementActivity",
            "com.huawei.systemmanager" to
                "com.huawei.systemmanager.startupmgr.ui.StartupNormalAppListActivity",
            "com.coloros.safecenter" to "com.coloros.safecenter.permission.startup.StartupAppListActivity",
            "com.vivo.permissionmanager" to "com.vivo.permissionmanager.activity.BgStartUpManagerActivity",
            "com.samsung.android.lool" to "com.samsung.android.sm.battery.ui.BatteryActivity",
        )
    }
}
