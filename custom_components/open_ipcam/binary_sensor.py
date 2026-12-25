"""Motion."""

from __future__ import annotations

from homeassistant.components.binary_sensor import BinarySensorDeviceClass, BinarySensorEntity
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from .coordinator import CameraEntity, OpenIPCamEntry


async def async_setup_entry(
    hass: HomeAssistant, entry: OpenIPCamEntry, async_add_entities: AddConfigEntryEntitiesCallback
) -> None:
    """Add the sensor."""
    async_add_entities([Motion(entry.runtime_data, "motion_active")])


class Motion(CameraEntity, BinarySensorEntity):
    """On while something moves; unavailable while motion detection is off."""

    _attr_device_class = BinarySensorDeviceClass.MOTION

    @property
    def available(self) -> bool:
        """Off would wrongly say that nothing moves."""
        d = self.coordinator.data
        detecting = d.status.get("curvals", {}).get("motion_detect") == "on"
        return super().available and detecting and self.key in d.sensors

    @property
    def is_on(self) -> bool:
        """Whether something moves."""
        return self.coordinator.data.sensors[self.key][0] == 1.0
