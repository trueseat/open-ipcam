package org.trueopenseat.ipcam

import android.media.MediaCodecInfo
import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.SystemClock
import android.util.Log

/** The encoders of this device, and whether they turned out to work. Thread-safe. */
class Codecs {
    /** H.264 encoders that take a surface: hardware first, then software. */
    var h264: List<String> = emptyList()
        @Synchronized get
        private set
    private var hasAac = false
    private var h264FailedMs: Long? = null
    private var aacFailedMs: Long? = null
    private var graphics = true
    private var asked = false

    /** Without graphics no picture reaches the H.264 encoder. */
    @Synchronized
    fun setGraphics(ok: Boolean) {
        if (graphics == ok) return
        graphics = ok
        publish()
    }

    @Synchronized
    fun h264Failed() {
        Log.e(TAG, "no H.264 encoder works; offering JPEG only for now")
        h264FailedMs = SystemClock.elapsedRealtime()
        publish()
    }

    @Synchronized
    fun aacFailed() {
        Log.e(TAG, "the AAC encoder does not work; offering PCM only for now")
        aacFailedMs = SystemClock.elapsedRealtime()
        publish()
    }

    /** Tells the server; nothing else is offered to clients. */
    @Synchronized
    fun publish() {
        if (!asked) query()
        NativeBridge.setEncoders(
            h264.isNotEmpty() && h264FailedMs == null && graphics,
            hasAac && aacFailedMs == null,
        )
    }

    /** Asks again what was missing or broken; the media service may have been restarting. */
    @Synchronized
    fun refresh() {
        val now = SystemClock.elapsedRealtime()
        val again = { failed: Long? -> failed != null && now - failed > RETRY_MS }
        val h264Again = again(h264FailedMs)
        val aacAgain = again(aacFailedMs)
        if (h264.isNotEmpty() && hasAac && !h264Again && !aacAgain) return
        if (h264Again) h264FailedMs = null
        if (aacAgain) aacFailedMs = null
        query()
        publish()
    }

    private fun query() {
        asked = true
        h264 = find(MediaFormat.MIMETYPE_VIDEO_AVC).filter(::takesSurface).sortedBy(::isSoftware).map { it.name }
        hasAac = find(MediaFormat.MIMETYPE_AUDIO_AAC).isNotEmpty()
        Log.i(TAG, "H.264 encoders: $h264, AAC: $hasAac")
    }

    private fun takesSurface(c: MediaCodecInfo) = try {
        val formats = c.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC).colorFormats
        CodecCapabilities.COLOR_FormatSurface in formats
    } catch (e: RuntimeException) {
        Log.w(TAG, "cannot query ${c.name}", e)
        false
    }

    private fun find(mime: String): List<MediaCodecInfo> = try {
        MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filter { c ->
            c.isEncoder && c.supportedTypes.any { it.equals(mime, ignoreCase = true) }
        }
    } catch (e: RuntimeException) {
        Log.w(TAG, "cannot list codecs", e)
        emptyList()
    }

    private fun isSoftware(c: MediaCodecInfo) = if (Build.VERSION.SDK_INT >= 29) c.isSoftwareOnly
    else c.name.startsWith("OMX.google.") || c.name.startsWith("c2.android.")

    private companion object {
        const val RETRY_MS = 3_600_000L
    }
}
