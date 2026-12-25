"""Open IPCam: an Android device, PC or router as an encrypted camera."""

from __future__ import annotations

from homeassistant.const import CONF_HOST, CONF_PASSWORD, CONF_PORT, CONF_USERNAME
from homeassistant.core import HomeAssistant
from homeassistant.helpers.aiohttp_client import async_get_clientsession

from .client import Client, Relay
from .const import CONF_FINGERPRINT, PLATFORMS
from .coordinator import Coordinator, OpenIPCamEntry


async def async_setup_entry(hass: HomeAssistant, entry: OpenIPCamEntry) -> bool:
    """Connect to the camera."""
    d = entry.data
    client = Client(
        async_get_clientsession(hass),
        d[CONF_HOST],
        d[CONF_PORT],
        d[CONF_USERNAME],
        d[CONF_PASSWORD],
        bytes.fromhex(d[CONF_FINGERPRINT]),
    )
    relay = Relay(client)
    coordinator = Coordinator(hass, entry, client, relay)
    await coordinator.async_config_entry_first_refresh()
    await relay.start()
    entry.async_on_unload(relay.stop)
    entry.runtime_data = coordinator
    await hass.config_entries.async_forward_entry_setups(entry, PLATFORMS)
    return True


async def async_unload_entry(hass: HomeAssistant, entry: OpenIPCamEntry) -> bool:
    """Disconnect."""
    return await hass.config_entries.async_unload_platforms(entry, PLATFORMS)
