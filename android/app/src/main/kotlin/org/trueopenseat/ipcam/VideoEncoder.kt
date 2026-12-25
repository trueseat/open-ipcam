package org.trueopenseat.ipcam

import android.media.MediaCodec
import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaFormat
import android.os.Bundle
import android.os.SystemClock
import android.view.Surface

/** One run of the hardware H.264 encoder, fed by [GlPipe]. Used on the camera thread. */
class VideoEncoder(
    codecName: String,
    private val gl: GlPipe,
    wanted: Picture.Dim,
    fps: Int,
    private val handler: SafeHandler,
    private val onFailure: (VideoEncoder, String) -> Unit,
) {
    private val codec = MediaCodec.createByCodecName(codecName)
    private var surface: Surface? = null
    private var released = false
    val dim: Picture.Dim
    val startedMs = SystemClock.elapsedRealtime()
    var lastOutputMs = startedMs
        private set

    /** Real pictures came out, not just the configuration. */
    var worked = false
        private set

    init {
        try {
            val caps = codec.codecInfo.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC).videoCapabilities
            // The wanted size, or the next smaller one of the same shape the codec takes.
            dim = listOf(6, 4, 3, 2).map { scaled(wanted, it) }
                .firstOrNull { caps == null || caps.isSizeSupported(it.width, it.height) }
                ?: error("no encoder for ${wanted.width}x${wanted.height}")
            val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, dim.width, dim.height)
            val bits = Picture.bitrate(dim, fps)
            format.setInteger(MediaFormat.KEY_COLOR_FORMAT, CodecCapabilities.COLOR_FormatSurface)
            format.setInteger(MediaFormat.KEY_BIT_RATE, caps?.bitrateRange?.clamp(bits) ?: bits)
            format.setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            format.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
            codec.setCallback(Output(), handler)
            codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            val s = codec.createInputSurface()
            surface = s
            codec.start()
            check(gl.addEncoder(s, dim, fps)) { "encoder surface refused" }
        } catch (e: RuntimeException) {
            release()
            throw e
        }
    }

    fun requestKeyframe() = attempt {
        codec.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) })
    }

    /** The camera delivers nothing, so the encoder cannot either. */
    fun excuse() {
        lastOutputMs = SystemClock.elapsedRealtime()
    }

    /** A failing codec costs this encoder only, not the camera. */
    private inline fun attempt(block: () -> Unit) {
        if (released) return
        try {
            block()
        } catch (e: RuntimeException) {
            onFailure(this, e.toString())
        }
    }

    fun release() {
        if (released) return
        released = true
        gl.removeEncoder()
        runCatching { codec.stop() }
        runCatching { codec.release() }
        surface?.release()
    }

    private inner class Output : MediaCodec.Callback() {
        // The codec has its own queue on our looper, so SafeHandler does not see these.
        override fun onOutputBufferAvailable(c: MediaCodec, index: Int, info: MediaCodec.BufferInfo) = attempt {
            if (info.size > 0) {
                val buffer = c.getOutputBuffer(index)
                if (buffer != null) {
                    lastOutputMs = SystemClock.elapsedRealtime()
                    if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0) worked = true
                    val key = info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
                    buffer.position(info.offset).limit(info.offset + info.size)
                    val data = if (info.offset == 0) buffer else buffer.slice()
                    NativeBridge.pushH264(data, info.size, info.presentationTimeUs, key, dim.width, dim.height)
                }
            }
            c.releaseOutputBuffer(index, false)
        }

        override fun onInputBufferAvailable(c: MediaCodec, index: Int) = Unit
        override fun onOutputFormatChanged(c: MediaCodec, format: MediaFormat) = Unit
        override fun onError(c: MediaCodec, e: MediaCodec.CodecException) = attempt { throw e }
    }

    companion object {
        /** [sixths] of the size, in whole macroblocks unless unchanged. */
        fun scaled(d: Picture.Dim, sixths: Int) = if (sixths == 6) {
            d
        } else {
            Picture.Dim((d.width * sixths / 6 / 16 * 16).coerceAtLeast(16), (d.height * sixths / 6 / 16 * 16).coerceAtLeast(16))
        }
    }
}
