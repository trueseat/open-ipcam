# Android app

An old wall tablet as a Home Assistant camera, while the dashboard stays on screen.
Android 8.0 (API 26) or later, no Google Play services.

## Set up

1. Open the app, allow the camera, and the microphone if you want sound.
2. Note or change the generated password.
3. Tap *Allow running all the time* (battery exemption).
4. Android 11 and later: tap *Keep working when not opened* and switch off the
   restriction for unused apps. Otherwise Android
   [withdraws the camera permission](https://developer.android.com/topic/performance/app-hibernation)
   after a few months in which nobody opened the app, even though it was running.
5. Tap *Start camera*, then open your dashboard app again.

The app then shows what to enter in Home Assistant. For an encrypted connection see
[home-assistant.md](home-assistant.md).

## After a restart

| Android | What happens after a reboot, an update or a kill |
|---|---|
| 8 to 10 | The camera starts by itself. |
| 11 and later | The server starts, but without a picture. A notification asks for one tap. |

Since Android 11 an app gets the camera only if its service was started while the app
was visible; from 14 on, starting a camera service from the background fails, and from
15 on explicitly so at boot
([background starts](https://developer.android.com/develop/background-work/services/fgs/restrictions-bg-start),
[Android 15 changes](https://developer.android.com/about/versions/15/behavior-changes-15)).
Ways around the tap:

- **Reopen by itself after a restart** (switch in the app, off by default). With the
  permission "Display over other apps", Android lets an app
  [open an activity from the background](https://developer.android.com/guide/components/activities/secure-bal).
  The app shows a small window, starts the camera and closes the window. Nothing is
  ever drawn over other apps. The tablet should have no PIN: Android announces the
  end of the boot only after the first unlock.
- **Device owner.** Android exempts device owners. The app honours this but offers no
  set-up for it, as it needs a factory reset and `adb`, and the app would have to
  contain a device administrator.
- **Default home app.** The system opens the home app at boot, but then this app would
  take the place of your launcher. Not implemented.

The window opens by itself at most three times in a row, and not again once Android has
refused the camera although the window was visible. The notification stays.

On Android 8 to 10 devices with Google Play, the Play Protect settings may contain a
similar switch for unused apps. The app cannot check that one.

Force-stopping the app in the system settings disables all automatic starts until it
is opened again. That is Android's rule.

## Staying alive

- Foreground service of type `camera` (and `microphone` if enabled and granted), type
  `specialUse` while it waits for the tap; partial wake lock, Wi-Fi lock, multicast lock.
- The camera is reopened after errors with waits of 1 to 30 seconds, and as soon as
  another app has released it. Without frames for 10 seconds it is restarted; if the
  device refuses the picture size, the next smaller one is used.
- H.264 tries every encoder of the device at several sizes, and returns to full size
  later. If none works, or OpenGL does not, the app offers JPEG only and tries again
  every hour.
- A hanging camera thread is replaced. If that does not help, the app restarts itself
  where the camera can then return without a tap; elsewhere it asks for help.
- The server keeps answering while the camera is away.
- A job checks every 15 minutes whether the service still runs.
- Some makers kill background apps anyway. *More settings from the device maker*
  opens their screen where known.

The camera stays open without viewers, because motion detection needs it. H.264 and
AAC are encoded only while somebody watches or a recording runs.

`adb logcat -s OpenIPCam` shows what happens, including the JPEG encoding time.
Recordings are in `Android/data/org.trueopenseat.ipcam/files/recordings` and are
deleted with the app.

## Build

JDK 17 or later, Android SDK 36, NDK 30.0.16248370, and Rust with

    rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android

    cd android
    ./gradlew assembleDebug lintDebug testDebugUnitTest

Gradle calls cargo itself, with the NDK's clang as linker; no `cargo-ndk` is needed.
Release builds use `Cargo.lock` as it is and contain no build paths. They are signed
only if `OPEN_IPCAM_KEYSTORE`, `OPEN_IPCAM_KEYSTORE_PASSWORD`, `OPEN_IPCAM_KEY_ALIAS`
and `OPEN_IPCAM_KEY_PASSWORD` are set.

## Trying the restart

    adb shell am broadcast -a android.intent.action.BOOT_COMPLETED -p org.trueopenseat.ipcam
    adb shell cmd jobscheduler run -f org.trueopenseat.ipcam 1
