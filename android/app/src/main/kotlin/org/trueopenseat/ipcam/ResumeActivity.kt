package org.trueopenseat.ipcam

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log

/**
 * Visible for a moment only: a service started from a visible activity may use the
 * camera, also after the activity is gone. Then whatever was on screen comes back.
 */
class ResumeActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private var deadline = 0L

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_resume)
    }

    override fun onResume() {
        super.onResume()
        if (!Prefs(this).enabled || !Permissions.camera(this)) {
            startActivity(Intent(this, MainActivity::class.java))
            finish()
            return
        }
        deadline = SystemClock.elapsedRealtime() + 8000
        try {
            CameraService.start(this, visible = true)
        } catch (e: IllegalStateException) {
            Log.w(TAG, "service start refused", e)
        }
        handler.post(check)
    }

    override fun onPause() {
        handler.removeCallbacks(check)
        super.onPause()
    }

    private val check = object : Runnable {
        override fun run() {
            val done = Live.service == Live.Service.RUNNING && Live.camera == Live.Camera.STREAMING
            if (done || SystemClock.elapsedRealtime() > deadline) finish() else handler.postDelayed(this, 200)
        }
    }
}
