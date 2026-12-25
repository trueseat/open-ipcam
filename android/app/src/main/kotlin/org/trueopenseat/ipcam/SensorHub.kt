package org.trueopenseat.ipcam

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.os.BatteryManager
import android.os.SystemClock

/** Reports battery, light, pressure and proximity, as far as the device has them. */
class SensorHub(private val context: Context, private val handler: SafeHandler) {
    private val manager = context.getSystemService(SensorManager::class.java)
    private val kinds = mapOf(
        Sensor.TYPE_LIGHT to ("light" to "lx"),
        Sensor.TYPE_PRESSURE to ("pressure" to "mbar"),
        Sensor.TYPE_PROXIMITY to ("proximity" to "cm"),
    )
    private val sent = HashMap<Int, Long>()

    fun start() {
        // Sticky: the current state arrives at once.
        context.registerReceiver(battery, IntentFilter(Intent.ACTION_BATTERY_CHANGED), null, handler)
        for (type in kinds.keys) {
            val s = manager.getDefaultSensor(type) ?: continue
            manager.registerListener(events, s, SensorManager.SENSOR_DELAY_NORMAL, handler)
        }
    }

    fun release() {
        manager.unregisterListener(events)
        runCatching { context.unregisterReceiver(battery) }
    }

    private val events = object : SensorEventListener {
        override fun onAccuracyChanged(s: Sensor, accuracy: Int) = Unit
        // The sensor manager uses only our looper, not our handler.
        override fun onSensorChanged(e: SensorEvent) = handler.guard { report(e) }
    }

    private fun report(e: SensorEvent) {
        val type = e.sensor.type
        val (name, unit) = kinds[type] ?: return
        val now = SystemClock.elapsedRealtime()
        // Proximity reports only changes, so each one counts.
        if (type != Sensor.TYPE_PROXIMITY && now - (sent[type] ?: -10_000) < 1000) return
        sent[type] = now
        NativeBridge.setSensor(name, unit, e.values[0].toDouble())
    }

    private val battery = object : BroadcastReceiver() {
        override fun onReceive(c: Context, i: Intent) {
            val level = i.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
            val scale = i.getIntExtra(BatteryManager.EXTRA_SCALE, 100)
            if (level >= 0 && scale > 0) NativeBridge.setSensor("battery_level", "%", level * 100.0 / scale)
            // Tenths of a degree and millivolts.
            i.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, Int.MIN_VALUE).takeIf { it != Int.MIN_VALUE }
                ?.let { NativeBridge.setSensor("battery_temp", "°C", it / 10.0) }
            i.getIntExtra(BatteryManager.EXTRA_VOLTAGE, 0).takeIf { it > 0 }
                ?.let { NativeBridge.setSensor("battery_voltage", "V", it / 1000.0) }
        }
    }
}
