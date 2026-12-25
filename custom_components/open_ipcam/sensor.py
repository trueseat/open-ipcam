"""Battery and surroundings."""

from __future__ import annotations

from homeassistant.components.sensor import (
    SensorDeviceClass,
    SensorEntity,
    SensorEntityDescription,
    SensorStateClass,
)
from homeassistant.const import EntityCategory
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from .coordinator import CameraEntity, Coordinator, OpenIPCamEntry

DIAGNOSTIC = EntityCategory.DIAGNOSTIC
MEASURED = SensorStateClass.MEASUREMENT
SENSORS = [
    SensorEntityDescription(
        key="battery_level", device_class=SensorDeviceClass.BATTERY, entity_category=DIAGNOSTIC
    ),
    SensorEntityDescription(
        key="battery_temp",
        translation_key="battery_temp",
        device_class=SensorDeviceClass.TEMPERATURE,
        entity_category=DIAGNOSTIC,
    ),
    SensorEntityDescription(
        key="battery_voltage",
        translation_key="battery_voltage",
        device_class=SensorDeviceClass.VOLTAGE,
        entity_category=DIAGNOSTIC,
        entity_registry_enabled_default=False,
    ),
    # Changing all the time, these would fill the database.
    SensorEntityDescription(key="light", translation_key="light", entity_registry_enabled_default=False),
    SensorEntityDescription(key="motion", translation_key="motion", entity_registry_enabled_default=False),
    SensorEntityDescription(key="sound", translation_key="sound", entity_registry_enabled_default=False),
]


async def async_setup_entry(
    hass: HomeAssistant, entry: OpenIPCamEntry, async_add_entities: AddConfigEntryEntitiesCallback
) -> None:
    """Add each sensor as soon as the camera reports it."""
    coordinator = entry.runtime_data
    known: set[str] = set()

    @callback
    def look() -> None:
        new = [s for s in SENSORS if s.key in coordinator.data.sensors and s.key not in known]
        known.update(s.key for s in new)
        async_add_entities(Measured(coordinator, s) for s in new)

    look()
    entry.async_on_unload(coordinator.async_add_listener(look))


class Measured(CameraEntity, SensorEntity):
    """One value."""

    _attr_state_class = MEASURED

    def __init__(self, coordinator: Coordinator, description: SensorEntityDescription) -> None:
        """The camera names the unit."""
        super().__init__(coordinator, description.key)
        self.entity_description = description
        self._attr_native_unit_of_measurement = coordinator.data.sensors[self.key][1] or None

    @property
    def native_value(self) -> float | None:
        """As last reported."""
        return self.coordinator.data.sensors.get(self.key, (None,))[0]
