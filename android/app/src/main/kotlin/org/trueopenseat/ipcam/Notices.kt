package org.trueopenseat.ipcam

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.graphics.drawable.Icon
import android.os.Build

object Notices {
    const val SERVICE_ID = 1
    private const val ACTION_ID = 2
    private const val SERVICE_CHANNEL = "service"
    private const val ACTION_CHANNEL = "resume"

    private fun manager(c: Context) = c.getSystemService(NotificationManager::class.java)

    fun createChannels(c: Context) {
        val quiet = NotificationChannel(
            SERVICE_CHANNEL, c.getString(R.string.channel_service), NotificationManager.IMPORTANCE_LOW,
        )
        quiet.setShowBadge(false)
        val loud = NotificationChannel(
            ACTION_CHANNEL, c.getString(R.string.channel_resume), NotificationManager.IMPORTANCE_HIGH,
        )
        manager(c).createNotificationChannels(listOf(quiet, loud))
    }

    private fun open(c: Context, activity: Class<out Activity>, code: Int) = PendingIntent.getActivity(
        c, code, Intent(c, activity).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK), PendingIntent.FLAG_IMMUTABLE,
    )

    fun service(c: Context, text: String, stop: PendingIntent): Notification {
        val b = Notification.Builder(c, SERVICE_CHANNEL)
            .setSmallIcon(R.drawable.ic_camera)
            .setContentTitle(c.getString(R.string.app_name))
            .setContentText(text)
            .setContentIntent(open(c, MainActivity::class.java, 2))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .addAction(
                Notification.Action.Builder(
                    Icon.createWithResource(c, R.drawable.ic_camera), c.getString(R.string.stop), stop,
                ).build(),
            )
        if (Build.VERSION.SDK_INT >= 31) b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
        return b.build()
    }

    /** One tap opens an activity for a moment, which is what gives the camera back. */
    fun askForTap(c: Context) = ask(c, R.string.resume_title, R.string.resume_text, ResumeActivity::class.java, 3)

    fun askForPermission(c: Context) =
        ask(c, R.string.permission_title, R.string.permission_text, MainActivity::class.java, 4)

    fun cameraStuck(c: Context) = ask(c, R.string.stuck_title, R.string.stuck_text, MainActivity::class.java, 4)

    private fun ask(c: Context, title: Int, text: Int, target: Class<out Activity>, code: Int) {
        createChannels(c)
        manager(c).notify(
            ACTION_ID,
            Notification.Builder(c, ACTION_CHANNEL)
                .setSmallIcon(R.drawable.ic_camera)
                .setContentTitle(c.getString(title))
                .setContentText(c.getString(text))
                .setStyle(Notification.BigTextStyle().bigText(c.getString(text)))
                .setContentIntent(open(c, target, code))
                .setCategory(Notification.CATEGORY_ERROR)
                .setOnlyAlertOnce(true)
                .setAutoCancel(true)
                .build(),
        )
    }

    fun actionDone(c: Context) = manager(c).cancel(ACTION_ID)
}
