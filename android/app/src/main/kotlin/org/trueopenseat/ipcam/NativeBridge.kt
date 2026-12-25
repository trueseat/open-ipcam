package org.trueopenseat.ipcam

import java.nio.ByteBuffer

/**
 * Functions of libopen_ipcam.so (crates/android). All are safe to call at any time and
 * from any thread; without a running server they do nothing. Buffers must be direct.
 */
object NativeBridge {
    init {
        System.loadLibrary("open_ipcam")
    }

    /** Called from server threads; must return quickly. */
    interface Callback {
        /** Returns null when accepted, else the reason. */
        fun onCommand(key: String, value: String): String?

        /** Number of clients per kind of media. */
        fun onDemand(jpeg: Int, h264: Int, pcm: Int, aac: Int)
    }

    /** "" when running, else the reason; null after an internal error. Blocks shortly. */
    @JvmStatic external fun start(configJson: String, callback: Callback): String?

    /** Blocks up to a few seconds. */
    @JvmStatic external fun stop()

    @JvmStatic external fun networkChanged()

    @JvmStatic external fun pushYuv(
        y: ByteBuffer, u: ByteBuffer, v: ByteBuffer, width: Int, height: Int,
        yStride: Int, uvStride: Int, uvPixelStride: Int, tsUs: Long, rotation: Int,
    ): Boolean

    /** One codec output buffer starting at offset 0. */
    @JvmStatic external fun pushH264(data: ByteBuffer, size: Int, tsUs: Long, key: Boolean, width: Int, height: Int)

    /** Rate 0 means no microphone. */
    @JvmStatic external fun setAudioFormat(sampleRate: Int, channels: Int)

    /** What this device can encode. Clients are offered nothing else. */
    @JvmStatic external fun setEncoders(h264: Boolean, aac: Boolean)

    @JvmStatic external fun pushPcm(data: ByteBuffer, size: Int, tsUs: Long)

    @JvmStatic external fun pushAac(data: ByteBuffer, size: Int, tsUs: Long)

    @JvmStatic external fun setSensor(name: String, unit: String, value: Double)

    /** [avail] is comma separated; empty means a whole number. */
    @JvmStatic external fun declareSetting(key: String, value: String, avail: String)

    @JvmStatic external fun setSetting(key: String, value: String): Boolean

    /** JSON, or null when no server runs. */
    @JvmStatic external fun status(): String?
}
