package org.trueopenseat.ipcam

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock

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
        CameraService.start(this, visible = true)
        handler.post(check)
    }

    override fun onPause() {
        handler.removeCallbacks(check)
        super.onPause()
    }

    private val check = object : Runnable {
        override fun run() {
            // Once the service has the camera's permission it needs us no more; waiting for
            // the picture only makes sure that it was no false alarm.
            val undecided = Live.camera == Live.Camera.OPENING || Live.camera == Live.Camera.CLOSED
            val done = Live.service == Live.Service.RUNNING && !undecided
            if (done || SystemClock.elapsedRealtime() > deadline) finish() else handler.postDelayed(this, 200)
        }
    }
}
