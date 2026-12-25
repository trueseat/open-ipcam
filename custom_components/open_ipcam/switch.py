"""Settings that are on or off."""

from __future__ import annotations

from typing import Any

from homeassistant.components.switch import SwitchEntity
from homeassistant.const import EntityCategory
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from .coordinator import CameraEntity, Coordinator, OpenIPCamEntry

ICONS = {
    "ffc": "mdi:camera-flip",
    "torch": "mdi:flashlight",
    "night_vision": "mdi:weather-night",
    "motion_detect": "mdi:motion-sensor",
    "focus": "mdi:image-filter-center-focus",
    "video_recording": "mdi:record-rec",
}


async def async_setup_entry(
    hass: HomeAssistant, entry: OpenIPCamEntry, async_add_entities: AddConfigEntryEntitiesCallback
) -> None:
    """Add what the camera has. It may report more once it has opened its lens."""
    coordinator = entry.runtime_data
    known: set[str] = set()

    @callback
    def look() -> None:
        avail = coordinator.data.status.get("avail", {})
        new = {k for k in ICONS if sorted(avail.get(k, [])) == ["off", "on"]} - known
        known.update(new)
        async_add_entities(Setting(coordinator, key) for key in sorted(new))

    look()
    entry.async_on_unload(coordinator.async_add_listener(look))


class Setting(CameraEntity, SwitchEntity):
    """One setting."""

    def __init__(self, coordinator: Coordinator, key: str) -> None:
        """Named in the translations."""
        super().__init__(coordinator, key)
        self._attr_translation_key = key
        self._attr_icon = ICONS[key]
        if key not in ("ffc", "torch"):
            self._attr_entity_category = EntityCategory.CONFIG

    @property
    def is_on(self) -> bool | None:
        """As the camera says."""
        value = self.coordinator.data.status.get("curvals", {}).get(self.key)
        return None if value is None else value == "on"

    async def async_turn_on(self, **kwargs: Any) -> None:
        """Switch on."""
        await self.coordinator.set(self.key, "on")

    async def async_turn_off(self, **kwargs: Any) -> None:
        """Switch off."""
        await self.coordinator.set(self.key, "off")
