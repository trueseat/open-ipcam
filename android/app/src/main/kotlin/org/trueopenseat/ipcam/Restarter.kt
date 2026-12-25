package org.trueopenseat.ipcam

import android.app.admin.DevicePolicyManager
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.SystemClock
import android.provider.Settings.canDrawOverlays
import android.util.Log

/** Brings the service back after a reboot, an update or a kill. */
object Restarter {
    fun facts(c: Context, wanted: Boolean): Restore.Facts {
        val prefs = Prefs(c)
        return Restore.Facts(
            sdk = Build.VERSION.SDK_INT,
            enabled = prefs.enabled,
            wanted = wanted,
            cameraGranted = Permissions.camera(c),
            selfReopen = prefs.load().selfReopen,
            canOverlay = canDrawOverlays(c),
            deviceOwner = c.getSystemService(DevicePolicyManager::class.java)?.isDeviceOwnerApp(c.packageName) == true,
        )
    }

    /** For the life of the process: a reboot starts afresh. */
    val limit = UnlockLimit()

    fun run(c: Context, wanted: Boolean = true) {
        if (Live.service == Live.Service.RUNNING) return
        when (Restore.decide(facts(c, wanted))) {
            Restore.Step.NOTHING -> return
            Restore.Step.ASK_FOR_PERMISSION -> return Notices.askForPermission(c)
            else -> CameraService.start(c, visible = false)
        }
        unlockCamera(c)
    }

    /** Opens the small activity that gets us the camera, if the user allowed that. */
    fun unlockCamera(c: Context) {
        if (Restore.decide(facts(c, wanted = true)) != Restore.Step.OPEN_ACTIVITY) return
        if (!limit.allow(SystemClock.elapsedRealtime())) return
        try {
            c.startActivity(Intent(c, ResumeActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        } catch (e: RuntimeException) {
            Log.w(TAG, "cannot reopen", e)
        }
    }
}

class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            Intent.ACTION_BOOT_COMPLETED -> {
                val prefs = Prefs(context)
                if (!prefs.load().startOnBoot) {
                    // Otherwise the periodic check would start it later.
                    prefs.enabled = false
                    CheckJob.cancel(context)
                }
                Restarter.run(context)
            }
            Intent.ACTION_MY_PACKAGE_REPLACED -> Restarter.run(context)
        }
    }
}

/** Every 15 minutes: is the service still there? Some vendors kill it regardless. */
class CheckJob : JobService() {
    override fun onStartJob(params: JobParameters): Boolean {
        Restarter.run(this)
        return false
    }

    override fun onStopJob(params: JobParameters) = false

    companion object {
        private const val ID = 1

        fun schedule(c: Context) {
            val js = c.getSystemService(JobScheduler::class.java)
            if (js.getPendingJob(ID) != null) return
            js.schedule(
                JobInfo.Builder(ID, ComponentName(c, CheckJob::class.java))
                    .setPeriodic(JobInfo.getMinPeriodMillis()).setPersisted(true).build(),
            )
        }

        fun cancel(c: Context) = c.getSystemService(JobScheduler::class.java).cancel(ID)
    }
}
