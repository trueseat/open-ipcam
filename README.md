# Open IPCam

Turns an old Android tablet, a PC or a router with a USB webcam into a network
camera for Home Assistant. Everything stays on your own network: no account, no
cloud, no Google Play services.

> **Early test version.** It works with Home Assistant 2026.10 in tests with simulated
> cameras. It has hardly been used on real devices yet; reports are welcome.

| | Android 8+ | PC | Router |
|---|---|---|---|
| Camera | built in | USB webcam | USB webcam |
| ONVIF live video in Home Assistant | yes | yes, after `open-ipcam get-codec` | only if the webcam delivers H.264 |
| MJPEG and snapshots | yes | yes | yes |
| Motion detection | yes | yes | in builds with `decode` |
| Sound | yes | optional | no |
| Guide | [docs/android.md](docs/android.md) | [docs/pc.md](docs/pc.md) | [docs/router.md](docs/router.md) |

## Home Assistant

Add the **ONVIF** integration, which usually finds the camera by itself; otherwise
enter its address, port 8080, user name and password. The **Android IP Webcam**
integration works too and adds switches such as torch and night vision.

The device's clock must be right for ONVIF: switch on automatic date and time.

## Security

Keep a password set and do not open the port to the internet. Pictures and, with the
Android IP Webcam integration, the password travel unencrypted within your network.

## How it is built

The server (HTTP, RTSP, ONVIF, motion detection, recording) is one Rust library,
`crates/core`. The Android app adds a thin Kotlin layer, because Android starts
background services and boot receivers only through Java classes.
The network protocol is described in [docs/protocol.md](docs/protocol.md).

Licence: Apache-2.0
