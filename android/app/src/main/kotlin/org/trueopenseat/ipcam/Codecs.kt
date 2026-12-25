package org.trueopenseat.ipcam

import android.media.MediaCodecInfo
import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.Log

/** The encoders of this device, and whether they turned out to work. */
class Codecs {
    /** H.264 encoders that take a surface: hardware first, then software. */
    val h264: List<String> = find(MediaFormat.MIMETYPE_VIDEO_AVC)
        .filter {
            CodecCapabilities.COLOR_FormatSurface in
                it.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC).colorFormats
        }
        .sortedBy(::isSoftware).map { it.name }

    @Volatile private var h264Works = h264.isNotEmpty()
    @Volatile private var aacWorks = find(MediaFormat.MIMETYPE_AUDIO_AAC).isNotEmpty()

    init {
        Log.i(TAG, "H.264 encoders: $h264, AAC: $aacWorks")
    }

    fun publish() = NativeBridge.setEncoders(h264Works, aacWorks)

    fun h264Failed() {
        Log.e(TAG, "no H.264 encoder works; offering JPEG only")
        h264Works = false
        publish()
    }

    fun aacFailed() {
        Log.e(TAG, "the AAC encoder does not work; offering PCM only")
        aacWorks = false
        publish()
    }

    private fun find(mime: String): List<MediaCodecInfo> = try {
        MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filter { c ->
            c.isEncoder && c.supportedTypes.any { it.equals(mime, ignoreCase = true) }
        }
    } catch (e: RuntimeException) { // the media service may be restarting
        Log.w(TAG, "cannot list codecs", e)
        emptyList()
    }

    private fun isSoftware(c: MediaCodecInfo) = if (Build.VERSION.SDK_INT >= 29) c.isSoftwareOnly
    else c.name.startsWith("OMX.google.") || c.name.startsWith("c2.android.")
}
