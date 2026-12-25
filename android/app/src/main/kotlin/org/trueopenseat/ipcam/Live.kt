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
    @Volatile var camera = Camera.CLOSED
    @Volatile var serverError: String? = null
    @Volatile var engine: CameraEngine? = null
}
