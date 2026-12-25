package org.trueopenseat.ipcam

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaRecorder
import android.util.Log
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Reads the microphone for as long as it is enabled (the sound sensor needs it), and
 * encodes AAC while somebody listens. Reopens the microphone after failures.
 */
class AudioEngine(private val codecs: Codecs) {
    @Volatile private var running = true
    @Volatile var aacWanted = false
    private val thread = Thread(::loop, "ipcam-audio").apply { start() }

    fun release() {
        running = false
        thread.interrupt()
        thread.join(1500)
    }

    private fun loop() {
        var failures = 0
        while (running) {
            val began = System.nanoTime()
            try {
                record()
            } catch (e: RuntimeException) {
                Log.w(TAG, "microphone", e)
            }
            if (System.nanoTime() - began > 60_000_000_000L) failures = 0
            try {
                if (running) Thread.sleep(Picture.backoffMs(failures++))
            } catch (_: InterruptedException) {
                return
            }
        }
    }

    @SuppressLint("MissingPermission") // The service starts this only with the permission.
    private fun open(rate: Int): AudioRecord? {
        val channel = AudioFormat.CHANNEL_IN_MONO
        val min = AudioRecord.getMinBufferSize(rate, channel, AudioFormat.ENCODING_PCM_16BIT)
        if (min <= 0) return null
        val size = maxOf(min, rate) // half a second
        val r = AudioRecord(MediaRecorder.AudioSource.MIC, rate, channel, AudioFormat.ENCODING_PCM_16BIT, size)
        if (r.state == AudioRecord.STATE_INITIALIZED) return r
        r.release()
        return null
    }

    private fun record() {
        val mic = listOf(48_000, 44_100, 16_000).firstNotNullOfOrNull(::open) ?: error("not available")
        var aac: Aac? = null
        var aacFailures = 0
        try {
            val rate = mic.sampleRate
            mic.startRecording()
            check(mic.recordingState == AudioRecord.RECORDSTATE_RECORDING) { "in use" }
            NativeBridge.setAudioFormat(rate, 1)
            // 1024 samples: exactly one AAC frame.
            val buffer = ByteBuffer.allocateDirect(2048).order(ByteOrder.nativeOrder())
            while (running) {
                buffer.clear()
                val n = mic.read(buffer, buffer.capacity())
                check(n >= 0) { "read error $n" }
                if (n == 0) continue
                val tsUs = System.nanoTime() / 1000 - n / 2 * 1_000_000L / rate
                NativeBridge.pushPcm(buffer, n, tsUs)
                if (aacWanted) {
                    // A failing encoder must not take the microphone down with it.
                    try {
                        val a = aac ?: Aac(rate).also { aac = it }
                        buffer.position(0).limit(n)
                        a.encode(buffer, tsUs)
                    } catch (e: Exception) { // IOException, or whatever the codec throws
                        Log.w(TAG, "AAC encoder", e)
                        aac?.release()
                        aac = null
                        if (++aacFailures == 3) {
                            aacFailures = 0
                            aacWanted = false
                            codecs.aacFailed()
                        }
                    }
                } else {
                    aac?.release()
                    aac = null
                }
            }
        } finally {
            aac?.release()
            mic.release()
        }
    }

    private class Aac(rate: Int) {
        private val codec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
        private val info = MediaCodec.BufferInfo()

        init {
            val f = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_AAC, rate, 1)
            f.setInteger(MediaFormat.KEY_AAC_PROFILE, MediaCodecInfo.CodecProfileLevel.AACObjectLC)
            f.setInteger(MediaFormat.KEY_BIT_RATE, 64_000)
            f.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4096)
            try {
                codec.configure(f, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                codec.start()
            } catch (e: RuntimeException) {
                codec.release()
                throw e
            }
        }

        fun encode(pcm: ByteBuffer, tsUs: Long) {
            val i = codec.dequeueInputBuffer(20_000)
            // A full queue drops this chunk rather than falling behind.
            if (i >= 0) {
                val n = pcm.remaining()
                codec.getInputBuffer(i)?.apply { clear(); put(pcm) }
                codec.queueInputBuffer(i, 0, n, tsUs, 0)
            }
            while (true) {
                val o = codec.dequeueOutputBuffer(info, 0)
                if (o == MediaCodec.INFO_TRY_AGAIN_LATER) return
                if (o < 0) continue
                val config = info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
                val b = codec.getOutputBuffer(o)
                if (b != null && !config && info.size > 0) {
                    b.position(info.offset).limit(info.offset + info.size)
                    NativeBridge.pushAac(if (info.offset == 0) b else b.slice(), info.size, info.presentationTimeUs)
                }
                codec.releaseOutputBuffer(o, false)
            }
        }

        fun release() {
            runCatching { codec.stop() }
            runCatching { codec.release() }
        }
    }
}
