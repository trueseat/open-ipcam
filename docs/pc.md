# On a PC

`open-ipcam` turns a computer with a webcam into a network camera. Linux is tested
with virtual cameras. The Windows program builds, and the macOS code compiles in a
check, but neither has been run with a camera yet.

## Build

You need Rust, a C++ compiler, and on x86 preferably `nasm`, which makes the H.264
encoder faster.

    cargo build --release -p open-ipcam

| Feature | Default | Gives |
|---|---|---|
| `h264` | on | Software H.264 encoder ([OpenH264](https://github.com/cisco/openh264), BSD, built from source) |
| `decode` | on | JPEG decoder: motion detection, rotation and H.264 with webcams that deliver JPEG |
| `audio` | off | Microphone, uncompressed. Linux also needs `libasound2-dev` |

Whoever distributes programs that contain an H.264 encoder may need a patent licence
in some countries; Cisco's covers only the binaries that Cisco itself provides.

## Start

    open-ipcam init            # writes the configuration, shows the password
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

## As a Linux service

    sudo install -m755 target/release/open-ipcam /usr/local/bin/
    sudo install -m644 packaging/systemd/open-ipcam.service /etc/systemd/system/
    sudo systemctl daemon-reload
    sudo systemctl enable --now open-ipcam
    sudo grep -E 'username|password' /var/lib/open-ipcam/config.toml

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
