"""Asks the camera for news every few seconds."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import timedelta
import logging
from typing import Any

from homeassistant.config_entries import SOURCE_REAUTH, ConfigEntry
from homeassistant.core import HomeAssistant, callback
from homeassistant.exceptions import ConfigEntryAuthFailed, HomeAssistantError
from homeassistant.helpers.device_registry import DeviceInfo
from homeassistant.helpers.update_coordinator import (
    CoordinatorEntity,
    DataUpdateCoordinator,
    UpdateFailed,
)

from .client import CameraError, CertificateChanged, Client, Relay, WrongPassword
from .const import DOMAIN

_LOGGER = logging.getLogger(__name__)

# Motion shows for five seconds, so this misses none.
INTERVAL = timedelta(seconds=2)

type OpenIPCamEntry = ConfigEntry[Coordinator]


@dataclass
class Data:
    """What the camera said last."""

    status: dict[str, Any]
    sensors: dict[str, tuple[float, str]]


class Coordinator(DataUpdateCoordinator[Data]):
    """Keeps the state of one camera."""

    config_entry: OpenIPCamEntry

    def __init__(self, hass: HomeAssistant, entry: OpenIPCamEntry, client: Client, relay: Relay) -> None:
        """The relay is for the camera entity."""
        super().__init__(
            hass, _LOGGER, config_entry=entry, name=entry.title, update_interval=INTERVAL
        )
        self.client = client
        self.relay = relay
        self._reported = False

    async def _async_update_data(self) -> Data:
        try:
            data = Data(await self.client.status(), await self.client.sensors())
        except CertificateChanged as err:
            # Not ConfigEntryAuthFailed, which would end the questions: nothing is sent
            # before the check, and the real camera may come back.
            if not self._reported:
                self._reported = True
                self.config_entry.async_start_reauth(self.hass)
            raise UpdateFailed("The camera shows another certificate than before") from err
        except WrongPassword as err:
            raise ConfigEntryAuthFailed("The camera refuses the login") from err
        except CameraError as err:
            raise UpdateFailed(str(err)) from err
        if self._reported:
            self._withdraw()
        return data

    @callback
    def _withdraw(self) -> None:
        """The right certificate is back, so nobody needs to decide anything."""
        self._reported = False
        for flow in list(self.config_entry.async_get_active_flows(self.hass, {SOURCE_REAUTH})):
            self.hass.config_entries.flow.async_abort(flow["flow_id"])

    async def set(self, key: str, value: str) -> None:
        """Change a setting and show the result."""
        try:
            await self.client.set(key, value)
        except CameraError as err:
            raise HomeAssistantError(str(err) or type(err).__name__) from err
        await self.async_refresh()


class CameraEntity(CoordinatorEntity[Coordinator]):
    """Common to all entities."""

    _attr_has_entity_name = True

    def __init__(self, coordinator: Coordinator, key: str) -> None:
        """All belong to one device."""
        super().__init__(coordinator)
        entry = coordinator.config_entry
        self.key = key
        self._attr_unique_id = f"{entry.unique_id}-{key}"
        self._attr_device_info = DeviceInfo(
            identifiers={(DOMAIN, str(entry.unique_id))}, name=entry.title, manufacturer="Open IPCam"
        )
