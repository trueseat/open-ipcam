package org.trueopenseat.ipcam

import org.json.JSONObject
import java.security.SecureRandom

/** What the user chose. Free of Android classes, so it can be tested on a PC. */
data class Settings(
    val name: String,
    val port: Int,
    val username: String,
    val password: String,
    val deviceId: String,
    val microphone: Boolean = false,
    val onvif: Boolean = true,
    /** Refuse everything unencrypted; ONVIF is then off too. */
    val tlsOnly: Boolean = false,
    val height: Int = 720,
    val fps: Int = 15,
    /** Extra clockwise turn on top of the automatic orientation. */
    val rotation: Int = 0,
    val recordOnMotion: Boolean = false,
    val startOnBoot: Boolean = true,
    /** Reopen by itself after a restart, using "Display over other apps". */
    val selfReopen: Boolean = false,
) {
    enum class Problem { NAME, PORT, LOGIN }

    fun problem(): Problem? = when {
        name.isBlank() -> Problem.NAME
        // Ports below 1024 are reserved for the system.
        port !in 1024..65535 -> Problem.PORT
        username.isBlank() || password.length < MIN_PASSWORD || ':' in username -> Problem.LOGIN
        else -> null
    }

    /** The `Config` of crates/core. */
    fun toConfigJson(recordingsDir: String?, tlsDir: String): String = JSONObject()
        .put("name", name)
        .put("port", port)
        .put("username", username)
        .put("password", password)
        .put("device_id", deviceId)
        .put("onvif", onvif)
        .put("tls_dir", tlsDir)
        .put("tls_only", tlsOnly)
        .put("record_on_motion", recordOnMotion && recordingsDir != null)
        .apply { if (recordingsDir != null) put("recordings_dir", recordingsDir) }
        .toString()

    companion object {
        const val MIN_PASSWORD = 6

        // Without characters that are easily mistaken for each other.
        private const val ALPHABET = "abcdefghjkmnpqrstuvwxyz23456789"

        fun newPassword(random: SecureRandom = SecureRandom()): String =
            String(CharArray(12) { ALPHABET[random.nextInt(ALPHABET.length)] })
    }
}
