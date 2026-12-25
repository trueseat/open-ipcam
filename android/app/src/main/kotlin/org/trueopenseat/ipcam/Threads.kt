package org.trueopenseat.ipcam

import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.Message
import android.util.Log
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

const val TAG = "OpenIPCam"

/**
 * A handler whose tasks cannot take the process down. Camera drivers and codecs throw
 * all sorts of unchecked exceptions, and a crash is costly: since Android 11 a service
 * restarted by the system gets no camera.
 */
class SafeHandler(looper: Looper, private val onFailure: (RuntimeException) -> Unit = {}) : Handler(looper) {
    override fun dispatchMessage(msg: Message) {
        guard { super.dispatchMessage(msg) }
    }

    /** For callbacks that do not come through this handler's queue. */
    inline fun guard(block: () -> Unit) {
        try {
            block()
        } catch (e: RuntimeException) {
            failed(e)
        }
    }

    @PublishedApi
    internal fun failed(e: RuntimeException) {
        Log.e(TAG, "error on ${looper.thread.name}", e)
        try {
            onFailure(e)
        } catch (e2: RuntimeException) {
            Log.e(TAG, "error while handling an error", e2)
        }
    }

    /** Runs [block] on this handler and waits; false when it did not finish in time. */
    fun runAndWait(timeoutMs: Long = 2000, block: () -> Unit): Boolean {
        if (Looper.myLooper() == looper) {
            guard(block)
            return true
        }
        val done = CountDownLatch(1)
        val posted = post {
            try {
                block()
            } finally {
                done.countDown()
            }
        }
        return posted && done.await(timeoutMs, TimeUnit.MILLISECONDS)
    }

    companion object {
        fun onNewThread(name: String, onFailure: (RuntimeException) -> Unit = {}): SafeHandler {
            val t = HandlerThread(name).apply { start() }
            return SafeHandler(t.looper, onFailure)
        }
    }
}
