# On a router

A USB webcam on an OpenWrt router becomes a network camera. The program is one static
file without dependencies.

## What it can and cannot do

Router builds leave out the H.264 encoder: it is too much work for a router's CPU.

| | Webcam with MJPEG | Webcam that also has its own H.264 |
|---|---|---|
| Web page, snapshots, MJPEG video | yes | yes |
| RTSP | as JPEG | as H.264 and JPEG |
| Home Assistant: *MJPEG IP Camera*, *Android IP Webcam* | yes | yes |
| Home Assistant: *ONVIF* | snapshots; **live video is expected to fail** | yes |

So for an ordinary webcam use the MJPEG or Android IP Webcam integration, not ONVIF.
Few webcams have their own H.264; `open-ipcam list-cameras` shows whether yours does.
Some of them deliver only one format at a time: snapshots and MJPEG then pause while
somebody watches H.264.

- **Use a webcam that delivers MJPEG**, as nearly all do. Its pictures are passed on
  unchanged, so the CPU has little to do. Encoding raw pictures (YUYV) here works,
  but only for small pictures on a slow router.
- **Motion detection** needs decoded pictures. With an MJPEG webcam it is missing
  unless you build with `FEATURES=decode`, about 260 to 300 KB more. Rotation is
  missing in the same way.
- There is no sound.

## Requirements

- OpenWrt 22.03 or later on 32-bit routers: older kernels lack the time format that the
  program uses.
- About 2 MB of free flash, or a USB stick. The table shows sizes of a build without
  extra features.

| Target | Routers | Size | Tried |
|---|---|---|---|
| `aarch64-unknown-linux-musl` | 64-bit ARM: Filogic, newer IPQ, Raspberry Pi | 1.6 MB | emulated CPU |
| `armv7-unknown-linux-musleabihf` | 32-bit ARM with FPU: IPQ40xx, mvebu | 1.6 MB | emulated OpenWrt 24.10 |
| `x86_64-unknown-linux-musl` | PCs as routers | 1.7 MB | OpenWrt 24.10 in a virtual machine; virtual cameras |
| `mipsel-unknown-linux-musl` | MT7621, MT7628 | 2.0 MB | emulated OpenWrt 24.10 |
| `mips-unknown-linux-musl` | ath79 | 2.0 MB | emulated CPU |

"Emulated" means that the test picture was served; no real router or USB webcam has
been tried. MIPS is a tier 3 target of Rust, built with a
nightly compiler and without guarantees. 32-bit ARM without an FPU is not covered.

Memory measured: about 3 MB on the emulated routers with a 640x480 test picture. On
x86-64, 2 MB idle and 11 MB with three viewers of a 1280x720 MJPEG camera.

## Build

On a PC with Rust:

    pip install ziglang cargo-zigbuild
    packaging/build-router.sh aarch64-unknown-linux-musl
    FEATURES=decode packaging/build-router.sh aarch64-unknown-linux-musl   # with motion

For MIPS also: `rustup toolchain install nightly -c rust-src`. The result is in
`target/dist/`.

## Install

On the router, with `opkg` or, from OpenWrt 25.12, `apk`:

    opkg update && opkg install kmod-video-uvc      # apk add kmod-video-uvc

From the PC (`-O` because OpenWrt has no SFTP server):

    scp -O target/dist/open-ipcam-aarch64-unknown-linux-musl root@192.168.1.1:/usr/bin/open-ipcam
    scp -O packaging/openwrt/open-ipcam.init root@192.168.1.1:/etc/init.d/open-ipcam

On the router:

    chmod +x /usr/bin/open-ipcam /etc/init.d/open-ipcam
    open-ipcam init                  # shows the password
    open-ipcam list-cameras
    open-ipcam check
    /etc/init.d/open-ipcam enable
    /etc/init.d/open-ipcam start

The web page is at `http://192.168.1.1:8080/`. Messages: `logread -e open-ipcam`.
Settings: `/etc/open-ipcam/config.toml`, then `/etc/init.d/open-ipcam restart`.

To keep everything over a firmware upgrade, add these lines to `/etc/sysupgrade.conf`:

    /etc/open-ipcam/
    /etc/init.d/open-ipcam
    /usr/bin/open-ipcam

The default firewall lets only the local network reach the camera. Do not open the port
to the internet: the connection is not encrypted. Use a VPN.

Put recordings on a USB disk, never on the router's own flash, which wears out:
`recordings_dir = "/mnt/sda1/camera"`.
