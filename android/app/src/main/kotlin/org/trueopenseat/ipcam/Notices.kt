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
    private const val TAP_ID = 2
    private const val SERVICE_CHANNEL = "service"
    private const val TAP_CHANNEL = "resume"

    private fun manager(c: Context) = c.getSystemService(NotificationManager::class.java)

    fun createChannels(c: Context) {
        val quiet = NotificationChannel(
            SERVICE_CHANNEL, c.getString(R.string.channel_service), NotificationManager.IMPORTANCE_LOW,
        )
        quiet.setShowBadge(false)
        val loud = NotificationChannel(
            TAP_CHANNEL, c.getString(R.string.channel_resume), NotificationManager.IMPORTANCE_HIGH,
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
    fun askForTap(c: Context) {
        createChannels(c)
        manager(c).notify(
            TAP_ID,
            Notification.Builder(c, TAP_CHANNEL)
                .setSmallIcon(R.drawable.ic_camera)
                .setContentTitle(c.getString(R.string.resume_title))
                .setContentText(c.getString(R.string.resume_text))
                .setStyle(Notification.BigTextStyle().bigText(c.getString(R.string.resume_text)))
                .setContentIntent(open(c, ResumeActivity::class.java, 3))
                .setCategory(Notification.CATEGORY_ERROR)
                .setOnlyAlertOnce(true)
                .setAutoCancel(true)
                .build(),
        )
    }

    fun tapDone(c: Context) = manager(c).cancel(TAP_ID)
}
