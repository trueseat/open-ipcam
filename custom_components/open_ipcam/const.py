"""Constants of the Open IPCam integration."""

from homeassistant.const import Platform

DOMAIN = "open_ipcam"
CONF_FINGERPRINT = "fingerprint"
PLATFORMS = [Platform.BINARY_SENSOR, Platform.CAMERA, Platform.SENSOR, Platform.SWITCH]
