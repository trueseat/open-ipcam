# On a PC

`open-ipcam` turns a computer with a webcam into a network camera. Linux is tested
with virtual cameras. The Windows program builds, and the macOS code compiles in a
check, but neither has been run with a camera yet.

## Build

You need Rust and a C compiler.

    cargo build --release -p open-ipcam

| Feature | Default | Gives |
|---|---|---|
| `cisco-h264` | on | H.264 with Cisco's library, a separate download (see below) |
| `source-h264` | off | H.264 encoder compiled in from [OpenH264](https://github.com/cisco/openh264) source. Needs a C++ compiler, on x86 preferably also `nasm` |
| `decode` | on | JPEG decoder: motion detection, rotation and H.264 with webcams that deliver JPEG |
| `audio` | off | Microphone, uncompressed. Linux also needs `libasound2-dev` |

Do not pass on programs built with `source-h264` without looking into H.264 patents:
Cisco's licence covers only the library that Cisco itself provides.

## Start

    open-ipcam init            # writes the configuration, shows the password
    open-ipcam get-codec       # optional: H.264, see below
    open-ipcam list-cameras
    open-ipcam check           # configuration, port and one real picture
    open-ipcam

Then open `http://ADDRESS:8080/`. Without a camera, try `open-ipcam --camera test`.

The configuration is explained by its own comments. It is in

- Linux: `~/.config/open-ipcam/config.toml`, for root `/etc/open-ipcam/config.toml`
- macOS: `~/Library/Application Support/open-ipcam/config.toml`
- Windows: `%APPDATA%\open-ipcam\config.toml`

With several cameras on Linux, use a name from `/dev/v4l/by-id/`, which stays the same.
Run one `open-ipcam` per camera, each with its own configuration and port.

Allow TCP 8080 and UDP 3702 (discovery) in the firewall. macOS asks for camera
permission for the terminal or program that starts `open-ipcam`.

## H.264

The program contains no H.264 encoder. Without one it sends MJPEG, unless the webcam
delivers H.264 itself. ONVIF live video in Home Assistant needs H.264.

    open-ipcam get-codec

shows Cisco's licence, asks, and then downloads **OpenH264 Video Codec provided by
Cisco Systems, Inc.** from `ciscobinary.openh264.org`. Nothing is downloaded without
this command. `--yes` accepts the licence without the question.

- Systems: Linux (glibc) x86_64 and arm64, Windows x86_64, macOS arm64 and x86_64.
- Off and on: `h264 = false` or `h264 = true` in the `[camera]` section, then restart.
- `open-ipcam check` shows whether it is ready.
- The file must be exactly the one that this version of `open-ipcam` knows by its
  SHA-256. That is checked after the download and each time before it is loaded.

| System | Folder |
|---|---|
| Linux | `~/.local/share/open-ipcam`; root and the service: `/var/lib/open-ipcam` |
| macOS | `~/Library/Application Support/open-ipcam` |
| Windows | `%LOCALAPPDATA%\open-ipcam` |

Cisco pays the MPEG LA patent fees for its library under these conditions, quoted from
the [licence](https://www.openh264.org/BINARY_LICENSE.txt):

> - The Cisco-provided binary is separately downloaded to an end user's device, and not
>   integrated into or combined with third party software prior to being downloaded to
>   the end user's device;
> - The end user must have the ability to control (e.g., to enable, disable, or
>   re-enable) the use of the Cisco-provided binary;
> - Third party software, in the location where end users can control the use of the
>   Cisco-provided binary, must display the following text: "OpenH264 Video Codec
>   provided by Cisco Systems, Inc."
> - Any third-party software that makes use of the Cisco-provided binary must reproduce
>   all of the above text, as well as this last condition, in the EULA and/or in another
>   location where licensing information is to be presented to the end user.

The patent licence is for personal use and other uses without remuneration; read the
[whole text](../crates/cli/src/codec/BINARY_LICENSE.txt), which `get-codec` also shows,
before using it in a business. So do not bundle the library with `open-ipcam` or offer
it from your own server.

## As a Linux service

    sudo install -m755 target/release/open-ipcam /usr/local/bin/
    sudo install -m644 packaging/systemd/open-ipcam.service /etc/systemd/system/
    sudo systemctl daemon-reload
    sudo systemctl enable --now open-ipcam
    sudo grep -E 'username|password' /var/lib/open-ipcam/config.toml
    sudo open-ipcam get-codec && sudo systemctl restart open-ipcam    # optional: H.264

After changing that file: `sudo systemctl restart open-ipcam`. Recordings must stay
below `/var/lib/open-ipcam`, unless you add a `ReadWritePaths=` line to the unit.

## Home Assistant

Add the **ONVIF** integration. It finds the camera by itself on the same network;
otherwise enter address, port 8080, user and password.

## What the camera does when

- Pictures are captured only while somebody watches, a recording runs or motion
  detection is on. Motion detection is on at first and keeps the camera, and its
  light, on all the time; set `motion_detect = false` to change that.
- JPEG pictures from the webcam are passed on unchanged. Only cameras that deliver
  raw pictures, and rotation, need encoding here; the `quality` setting exists only
  then.
- H.264 comes from the camera if it has a second video device for it. Otherwise it is
  encoded here, only while watched. `h264 = "software"` forces that, for instance if
  the camera sends keyframes so rarely that streams start slowly.
- Zoom and autofocus appear if the camera has them (Linux only).
- When the camera is unplugged, the server stays up and tries again at least every
  10 seconds.

## Encryption

A configuration made by 0.2.0 or later has `tls_dir` set, so the camera also answers
encrypted connections. For an older one, add a line such as
`tls_dir = "/var/lib/open-ipcam/tls"` above `[camera]`. The log shows the fingerprint of the
certificate at each start. See [home-assistant.md](home-assistant.md) for the integration
that checks it, and for `tls_only`.
