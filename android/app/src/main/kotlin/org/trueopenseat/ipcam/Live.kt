package org.trueopenseat.ipcam

/** What the user interface shows about the running service. */
object Live {
    enum class Service {
        STOPPED,

        /** The server answers, but Android withholds the camera until an activity opens. */
        WAITING,
        RUNNING,
    }

    enum class Camera { CLOSED, OPENING, STREAMING, BUSY, BLOCKED, FAILED }

    @Volatile var service = Service.STOPPED
    @Volatile var serverError: String? = null
    /** Of the certificate for encrypted connections. */
    @Volatile var fingerprint: String? = null
    @Volatile var engine: CameraEngine? = null

    /** Of the current engine: one that is being closed no longer counts. */
    val camera get() = engine?.state ?: Camera.CLOSED
}
