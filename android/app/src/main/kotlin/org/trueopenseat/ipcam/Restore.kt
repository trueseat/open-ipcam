package org.trueopenseat.ipcam

/**
 * What to do when the service has to come back while no activity of ours is visible.
 *
 * - Before Android 11 (API 30) any foreground service may use the camera.
 * - From 11 on, a service started from the background gets no camera, and from 14 on
 *   starting it with type "camera" throws. A device owner is exempt.
 * - An app the user allowed to display over other apps may open an activity from the
 *   background; a service started from that visible activity may use the camera.
 */
object Restore {
    enum class Step {
        NOTHING,

        /** The service may open the camera at once. */
        START,

        /** Serve without a picture and let a small activity unlock the camera. */
        OPEN_ACTIVITY,

        /** Serve without a picture and ask for a tap on a notification. */
        ASK_FOR_TAP,

        /** Android took the permission back, or it was granted only once. */
        ASK_FOR_PERMISSION,
    }

    data class Facts(
        val sdk: Int,
        val enabled: Boolean,
        /** False if this is a boot and the user does not want a start on boot. */
        val wanted: Boolean,
        val cameraGranted: Boolean,
        val selfReopen: Boolean,
        val canOverlay: Boolean,
        val deviceOwner: Boolean,
    )

    fun decide(f: Facts): Step = when {
        !f.enabled || !f.wanted -> Step.NOTHING
        !f.cameraGranted -> Step.ASK_FOR_PERMISSION
        f.sdk < 30 || f.deviceOwner -> Step.START
        f.selfReopen && f.canOverlay -> Step.OPEN_ACTIVITY
        else -> Step.ASK_FOR_TAP
    }
}
