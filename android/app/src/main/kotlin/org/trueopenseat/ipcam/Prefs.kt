package org.trueopenseat.ipcam

import android.annotation.SuppressLint
import android.content.Context
import android.os.Build
import java.util.UUID

/** Persistent state in app-private storage, which backups leave out. */
// commit() on purpose: the process may be killed right after.
@SuppressLint("ApplySharedPref")
class Prefs(context: Context) {
    private val p = context.applicationContext.getSharedPreferences("settings", Context.MODE_PRIVATE)

    /** The user started the camera and did not stop it. */
    var enabled: Boolean
        get() = p.getBoolean("enabled", false)
        set(v) { p.edit().putBoolean("enabled", v).commit() }

    var setupDone: Boolean
        get() = p.getBoolean("setup_done", false)
        set(v) { p.edit().putBoolean("setup_done", v).commit() }

    fun load(): Settings {
        if (!p.contains("device_id")) {
            save(
                Settings(
                    name = Build.MODEL.orEmpty().ifBlank { "Open IPCam" },
                    port = 8080,
                    username = "admin",
                    password = Settings.newPassword(),
                    deviceId = UUID.randomUUID().toString(),
                ),
            )
        }
        return Settings(
            name = p.getString("name", null).orEmpty(),
            port = p.getInt("port", 8080),
            username = p.getString("username", null).orEmpty(),
            password = p.getString("password", null).orEmpty(),
            deviceId = p.getString("device_id", null).orEmpty(),
            microphone = p.getBoolean("microphone", false),
            onvif = p.getBoolean("onvif", true),
            tlsOnly = p.getBoolean("tls_only", false),
            height = p.getInt("height", 720),
            fps = p.getInt("fps", 15),
            rotation = p.getInt("rotation", 0),
            recordOnMotion = p.getBoolean("record_on_motion", false),
            startOnBoot = p.getBoolean("start_on_boot", true),
            selfReopen = p.getBoolean("self_reopen", false),
        )
    }

    fun save(s: Settings) {
        p.edit()
            .putString("name", s.name)
            .putInt("port", s.port)
            .putString("username", s.username)
            .putString("password", s.password)
            .putString("device_id", s.deviceId)
            .putBoolean("microphone", s.microphone)
            .putBoolean("onvif", s.onvif)
            .putBoolean("tls_only", s.tlsOnly)
            .putInt("height", s.height)
            .putInt("fps", s.fps)
            .putInt("rotation", s.rotation)
            .putBoolean("record_on_motion", s.recordOnMotion)
            .putBoolean("start_on_boot", s.startOnBoot)
            .putBoolean("self_reopen", s.selfReopen)
            .commit()
    }

    /** Values changed by Home Assistant that should outlive a restart. */
    fun control(key: String): String? = p.getString("control_$key", null)

    fun saveControl(key: String, value: String) {
        if (key in KEPT) p.edit().putString("control_$key", value).apply()
    }

    val frontCamera get() = control("ffc") == "on"

    companion object {
        /** Not the torch: a restart must not switch on a light. */
        val KEPT = setOf("ffc", "night_vision", "quality", "motion_detect", "motion_limit")
    }
}
