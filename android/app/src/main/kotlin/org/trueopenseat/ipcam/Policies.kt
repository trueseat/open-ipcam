package org.trueopenseat.ipcam

// Decisions about repeated failures; free of Android classes. Times are milliseconds of
// a clock that never jumps.

/**
 * Which of several encoder set-ups to use next, best first. One that has worked gets
 * more chances, since codecs are also lost for passing reasons, such as another app
 * claiming them. After a step down, the best one is tried again from time to time.
 */
class EncoderPlan<T>(private val attempts: List<T>) {
    private var index = 0
    private var strikes = 0
    private var failures = 0
    private val proven = HashSet<Int>()
    private var goBackTo: Int? = null
    private var bestPause = MIN_PAUSE
    private var nextBest = 0L

    val current: T? get() = attempts.getOrNull(index)

    /** Real output arrived. */
    fun worked() {
        proven += index
        failures = 0
        goBackTo = null
        if (index == 0) bestPause = MIN_PAUSE
    }

    /** It has been working for a while. */
    fun healthy() {
        worked()
        strikes = 0
    }

    /** Time to wait before using [current], or null when nothing works on this device. */
    fun failed(now: Long): Long? {
        failures++
        val back = goBackTo
        goBackTo = null
        if (back != null) {
            index = back
            strikes = 0
            nextBest = now + bestPause
            return QUICK
        }
        if (index in proven && ++strikes < STRIKES) return Picture.backoffMs(strikes - 1)
        strikes = 0
        if (index == 0) nextBest = now + bestPause
        index = if (attempts.isEmpty()) 0 else (index + 1) % attempts.size
        if (proven.isEmpty() && failures >= 2 * attempts.size) return null
        // Quickly through all possibilities first: a client is waiting.
        val round = failures / attempts.size.coerceAtLeast(1)
        return if (round == 0) QUICK else Picture.backoffMs(round - 1)
    }

    fun bestIsDue(now: Long) = index != 0 && goBackTo == null && now >= nextBest

    /** Switches to the best set-up; should it fail, [failed] returns to this one. */
    fun tryBest() {
        goBackTo = index.takeIf { it in proven }
        index = 0
        strikes = 0
        bestPause = (bestPause * 2).coerceAtMost(MAX_PAUSE)
    }

    companion object {
        const val STRIKES = 3
        const val QUICK = 100L
        const val MIN_PAUSE = 10 * 60_000L
        const val MAX_PAUSE = 24 * 3_600_000L
    }
}

/**
 * How often the window that unlocks the camera may open by itself. A window that keeps
 * popping up in vain over the user's dashboard is worse than a missing picture.
 */
class UnlockLimit {
    private var tries = 0
    private var last = 0L
    private var refused = false

    @Synchronized
    fun allow(now: Long): Boolean {
        if (refused || (tries >= MAX && now - last < PAUSE)) return false
        tries++
        last = now
        return true
    }

    /** The window was visible and Android still withheld the camera. */
    @Synchronized
    fun refused() {
        refused = true
    }

    @Synchronized
    fun succeeded() {
        tries = 0
        refused = false
    }

    companion object {
        const val MAX = 3
        const val PAUSE = 6 * 3_600_000L
    }
}

/** Replacing a hanging camera thread leaks the old one, so there is a limit. */
class HangLimit {
    enum class Action { REPLACE, GIVE_UP, WAIT }

    private var hangs = 0
    private var last = 0L

    fun hung(now: Long): Action {
        if (now - last > CALM) hangs = 0
        if (hangs > MAX) return Action.WAIT
        last = now
        return if (++hangs > MAX) Action.GIVE_UP else Action.REPLACE
    }

    companion object {
        const val MAX = 5

        /** After this long without a hang, or after giving up, counting starts afresh. */
        const val CALM = 30 * 60_000L
    }
}
