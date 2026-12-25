package org.trueopenseat.ipcam

import android.Manifest
import android.app.NotificationManager
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.PowerManager

object Permissions {
    private fun has(c: Context, p: String) = c.checkSelfPermission(p) == PackageManager.PERMISSION_GRANTED

    fun camera(c: Context) = has(c, Manifest.permission.CAMERA)
    fun microphone(c: Context) = has(c, Manifest.permission.RECORD_AUDIO)
    fun notifications(c: Context) = c.getSystemService(NotificationManager::class.java).areNotificationsEnabled()
    fun unrestrictedBattery(c: Context) =
        c.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(c.packageName)

    /**
     * Android takes the permissions of apps that nobody opens for months, and from 12 on
     * stops their jobs too. A running service does not count as use.
     */
    fun mayBePaused(c: Context) = Build.VERSION.SDK_INT >= 30 && !c.packageManager.isAutoRevokeWhitelisted

    /** Permissions still to ask for. */
    fun missing(c: Context, sound: Boolean): Array<String> = buildList {
        if (!camera(c)) add(Manifest.permission.CAMERA)
        if (sound && !microphone(c)) add(Manifest.permission.RECORD_AUDIO)
        if (Build.VERSION.SDK_INT >= 33 && !has(c, Manifest.permission.POST_NOTIFICATIONS)) {
            add(Manifest.permission.POST_NOTIFICATIONS)
        }
    }.toTypedArray()
}
