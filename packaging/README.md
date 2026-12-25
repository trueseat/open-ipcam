# Packaging

| File | For |
|---|---|
| `systemd/open-ipcam.service` | Linux PCs; see [docs/pc.md](../docs/pc.md) |
| `openwrt/open-ipcam.init` | OpenWrt routers; see [docs/router.md](../docs/router.md) |
| `build-router.sh` | Static binaries for routers |

Both services write a configuration with a random password on their first start
if there is none.

The systemd unit runs under a temporary user without privileges that can open
video devices and write to `/var/lib/open-ipcam`, and nothing else. On OpenWrt the
program runs as root, because the camera device belongs to root there.
