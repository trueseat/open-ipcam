package org.trueopenseat.ipcam

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.util.Log
import org.json.JSONObject

/**
 * Runs the server and the camera for as long as the user wants it, independent of any
 * activity. It has two states: RUNNING, and WAITING, in which the server answers but
 * Android withholds the camera until an activity of ours has been visible.
 */
class CameraService : Service() {
    private lateinit var prefs: Prefs
    private val main = Handler(Looper.getMainLooper())
    private var wake: PowerManager.WakeLock? = null
    private var wifi: WifiManager.WifiLock? = null
    private var multicast: WifiManager.MulticastLock? = null
    private var hasMicrophone = false
    private var shownText = ""

    // Used on the control thread only.
    private var engine: CameraEngine? = null
    private var audio: AudioEngine? = null
    private var sensors: SensorHub? = null
    private val codecs by lazy { Codecs() }
    private var active = false
    private var serverFailures = 0
    private val hangs = HangLimit()

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        prefs = Prefs(this)
        Notices.createChannels(this)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            prefs.enabled = false
            CheckJob.cancel(this)
            Notices.actionDone(this)
            stopSelf()
            return START_NOT_STICKY
        }
        val visible = intent?.getBooleanExtra(EXTRA_VISIBLE, false) == true
        if (!goForeground(visible)) {
            Notices.askForTap(this)
            stopSelf()
            return START_NOT_STICKY
        }
        // startForeground() had to come first even if there is nothing to do.
        if (!prefs.enabled || !Permissions.camera(this)) {
            if (prefs.enabled) Notices.askForPermission(this)
            stopSelf()
            return START_NOT_STICKY
        }
        holdLocks()
        CheckJob.schedule(this)
        val reload = intent?.getBooleanExtra(EXTRA_RELOAD, false) == true
        control.post { bringUp(reload) }
        main.removeCallbacks(refresh)
        main.post(refresh)
        if (Live.service == Live.Service.WAITING) {
            Notices.askForTap(this)
            main.removeCallbacks(unlockAgain)
            for (delay in listOf(20_000L, 90_000L)) main.postDelayed(unlockAgain, delay)
        } else {
            main.removeCallbacks(unlockAgain)
            Notices.actionDone(this)
        }
        return START_STICKY
    }

    /** False when Android does not let us run at all right now. */
    private fun goForeground(visible: Boolean): Boolean {
        val microphone = prefs.load().microphone && Permissions.microphone(this)
        if (Live.service == Live.Service.RUNNING && (hasMicrophone == microphone || !visible)) return true
        val mayUseCamera = visible || Live.service == Live.Service.RUNNING ||
            Restore.decide(Restarter.facts(this, wanted = true)) == Restore.Step.START
        // From Android 14 on startForeground() itself tells whether the camera is allowed,
        // and may say yes where the rules above do not promise it.
        val startTellsCamera = Build.VERSION.SDK_INT >= 34
        if (Permissions.camera(this) && (mayUseCamera || startTellsCamera)) {
            var allowed = tryForeground(cameraTypes(microphone))
            if (!allowed && visible && Live.service == Live.Service.WAITING) {
                // Android remembers that this service was started at boot, and at boot no
                // camera is allowed. Only leaving the foreground makes it look again.
                stopForeground(STOP_FOREGROUND_REMOVE)
                allowed = tryForeground(cameraTypes(microphone))
            }
            if (allowed) {
                hasMicrophone = microphone
                Live.service = Live.Service.RUNNING
                Restarter.limit.succeeded()
                return true
            }
            if (visible) Restarter.limit.refused()
        }
        if (Live.service == Live.Service.RUNNING) return true
        val waiting = if (Build.VERSION.SDK_INT >= 34) ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE else 0
        if (!tryForeground(waiting)) return false
        Live.service = Live.Service.WAITING
        return true
    }

    private fun cameraTypes(microphone: Boolean): Int {
        if (Build.VERSION.SDK_INT < 30) return 0
        val sound = if (microphone) ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE else 0
        return ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA or sound
    }

    private fun tryForeground(types: Int): Boolean = try {
        val n = notification()
        if (Build.VERSION.SDK_INT >= 30) startForeground(Notices.SERVICE_ID, n, types)
        else startForeground(Notices.SERVICE_ID, n)
        true
    } catch (e: SecurityException) {
        Log.i(TAG, "foreground type $types refused: ${e.message}")
        false
    } catch (e: IllegalStateException) { // ForegroundServiceStartNotAllowedException
        Log.i(TAG, "foreground type $types refused: ${e.message}")
        false
    }

    private val unlockAgain = Runnable {
        if (Live.service == Live.Service.WAITING) Restarter.unlockCamera(this)
    }

    @Suppress("DEPRECATION") // From Android 14 on the old mode is an alias of the new one.
    @SuppressLint("WakelockTimeout") // Serving day and night is the purpose of this app.
    private fun holdLocks() {
        if (wake != null) return
        wake = getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "open-ipcam:server").apply { acquire() }
        val wm = applicationContext.getSystemService(WifiManager::class.java) ?: return
        // The low-latency mode works only with our own activity on screen, so take the
        // other one as long as it exists.
        val mode = if (Build.VERSION.SDK_INT >= 34) WifiManager.WIFI_MODE_FULL_LOW_LATENCY
        else WifiManager.WIFI_MODE_FULL_HIGH_PERF
        wifi = wm.createWifiLock(mode, "open-ipcam:wifi").apply { acquire() }
        // Without this many devices drop the multicast packets of ONVIF discovery.
        multicast = wm.createMulticastLock("open-ipcam:discovery").apply { acquire() }
        getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(network)
    }

    private val network = object : ConnectivityManager.NetworkCallback() {
        override fun onLinkPropertiesChanged(n: Network, p: LinkProperties) {
            // Several of these arrive while an address is being assigned.
            control.removeCallbacks(rejoin)
            control.postDelayed(rejoin, 2000)
        }
    }
    private val rejoin = Runnable { NativeBridge.networkChanged() }

    override fun onDestroy() {
        main.removeCallbacksAndMessages(null)
        Live.service = Live.Service.STOPPED
        if (wake != null) {
            runCatching { getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(network) }
        }
        control.post { tearDown() }
        runCatching { multicast?.release() }
        runCatching { wifi?.release() }
        runCatching { wake?.release() }
        super.onDestroy()
    }

    // Control thread

    private val retryServer = Runnable { bringUp(false) }

    private fun bringUp(reload: Boolean) {
        if (Live.service == Live.Service.STOPPED) return
        if (reload) tearDown()
        if (!active) {
            val settings = prefs.load()
            val recordings = getExternalFilesDir("recordings")?.path
            val error = NativeBridge.start(settings.toConfigJson(recordings, noBackupFilesDir.resolve("tls").path), callback)
            if (error != "") {
                Live.serverError = error ?: "internal error"
                Log.e(TAG, "server: $error")
                control.removeCallbacks(retryServer)
                control.postDelayed(retryServer, Picture.backoffMs(serverFailures++))
                return
            }
            active = true
            serverFailures = 0
            Live.serverError = null
            Live.fingerprint = runCatching { JSONObject(NativeBridge.status()!!).getString("fingerprint") }.getOrNull()
            codecs.publish()
            NativeBridge.declareSetting("quality", "75", "")
            for (key in Prefs.KEPT) prefs.control(key)?.let { NativeBridge.setSetting(key, it) }
            sensors = SensorHub(this, control).also { it.start() }
        }
        if (Live.service != Live.Service.RUNNING) return
        if (engine == null) engine = CameraEngine(this, prefs.load(), prefs, codecs).also {
            Live.engine = it
            it.start()
            // Viewers may have been waiting since before the camera was allowed.
            it.setH264Wanted(wantH264)
        }
        if (audio == null && hasMicrophone) audio = AudioEngine(codecs)
        audio?.aacWanted = wantAac
    }

    private fun tearDown() {
        control.removeCallbacks(retryServer)
        control.removeCallbacks(rejoin)
        sensors?.release()
        sensors = null
        audio?.release()
        audio = null
        engine?.release()
        engine = null
        Live.engine = null
        Live.serverError = null
        if (active) NativeBridge.stop()
        active = false
        wantH264 = false
        wantAac = false
    }

    private val callback = object : NativeBridge.Callback {
        override fun onCommand(key: String, value: String): String? {
            if (key in CAMERA_KEYS) {
                val e = Live.engine ?: return "the camera is not available at the moment"
                e.command(key, value)?.let { return it }
            }
            prefs.saveControl(key, value)
            return null
        }

        override fun onDemand(jpeg: Int, h264: Int, pcm: Int, aac: Int) {
            wantH264 = h264 > 0
            wantAac = aac > 0
            control.post {
                engine?.setH264Wanted(wantH264)
                audio?.aacWanted = wantAac
            }
        }
    }

    @Volatile private var wantH264 = false
    @Volatile private var wantAac = false

    // Main thread, every few seconds

    private val refresh = object : Runnable {
        override fun run() {
            main.postDelayed(this, 5000)
            val text = statusText()
            if (text != shownText) {
                shownText = text
                getSystemService(NotificationManager::class.java).notify(Notices.SERVICE_ID, notification())
            }
            control.post { replaceHangingEngine() }
        }
    }

    /** Drivers can block forever; then a new engine takes over with new threads. */
    private fun replaceHangingEngine() {
        val e = engine ?: return
        val now = SystemClock.elapsedRealtime()
        if (now - e.heartbeatMs < 45_000) return
        when (hangs.hung(now)) {
            HangLimit.Action.WAIT -> return
            HangLimit.Action.REPLACE -> {
                Log.e(TAG, "camera thread hangs; replacing it")
                e.release()
                engine = null
                bringUp(false)
            }
            HangLimit.Action.GIVE_UP -> {
                // A fresh process may help, but only where the camera then returns
                // without anybody there. Otherwise keep serving and ask for help.
                val step = Restore.decide(Restarter.facts(this, wanted = true))
                if (step == Restore.Step.START || step == Restore.Step.OPEN_ACTIVITY) {
                    Log.e(TAG, "camera thread keeps hanging; restarting the process")
                    tearDown()
                    // START_STICKY brings the service back.
                    Process.killProcess(Process.myPid())
                } else {
                    Notices.cameraStuck(this)
                }
            }
        }
    }

    private fun statusText(): String {
        Live.serverError?.let { return getString(R.string.status_server_error, it) }
        if (Live.service == Live.Service.WAITING) return getString(R.string.status_waiting)
        val clients = runCatching { JSONObject(NativeBridge.status() ?: "{}").optInt("video") }.getOrDefault(0)
        return when (Live.camera) {
            Live.Camera.STREAMING -> resources.getQuantityString(R.plurals.status_viewers, clients, clients)
            Live.Camera.BUSY -> getString(R.string.status_busy)
            Live.Camera.BLOCKED -> getString(R.string.status_blocked)
            Live.Camera.FAILED -> getString(R.string.status_failed)
            else -> getString(R.string.status_opening)
        }
    }

    private fun notification(): Notification {
        val stop = PendingIntent.getService(this, 1, intent(this).setAction(ACTION_STOP), PendingIntent.FLAG_IMMUTABLE)
        return Notices.service(this, statusText(), stop)
    }

    companion object {
        private const val ACTION_STOP = "org.trueopenseat.ipcam.STOP"
        private const val EXTRA_VISIBLE = "visible"
        private const val EXTRA_RELOAD = "reload"
        private val CAMERA_KEYS = setOf(
            "ffc", "torch", "focus", "zoom", "night_vision", "exposure_lock", "whitebalance_lock", "keyframe",
        )

        /**
         * One thread for the whole process, so that the end of one service and the
         * start of the next stay in order.
         */
        private val control by lazy { SafeHandler.onNewThread("ipcam-control") }

        private fun intent(c: Context) = Intent(c, CameraService::class.java)

        /** [visible]: called from an activity on screen, so Android grants the camera. */
        fun start(c: Context, visible: Boolean, reload: Boolean = false) {
            try {
                c.startForegroundService(intent(c).putExtra(EXTRA_VISIBLE, visible).putExtra(EXTRA_RELOAD, reload))
            } catch (e: IllegalStateException) { // ForegroundServiceStartNotAllowedException
                Log.i(TAG, "service start refused: ${e.message}")
                Notices.askForTap(c)
            }
        }

        /** The user's choice in the app; Home Assistant and the web page then show it too. */
        fun chooseCamera(c: Context, front: Boolean) {
            val value = if (front) "on" else "off"
            // An engine that starts later reads it from here.
            Prefs(c).saveControl("ffc", value)
            control.post { Live.engine?.command("ffc", value) }
        }

        fun stop(c: Context) {
            Prefs(c).enabled = false
            CheckJob.cancel(c)
            Notices.actionDone(c)
            c.stopService(intent(c))
        }
    }
}
