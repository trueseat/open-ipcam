"""The picture."""

from __future__ import annotations

from aiohttp import ClientError, ClientTimeout, web

from homeassistant.components.camera import Camera, CameraEntityFeature
from homeassistant.components.stream import CONF_RTSP_TRANSPORT
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers.aiohttp_client import async_aiohttp_proxy_web
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from .client import CameraError
from .coordinator import CameraEntity, Coordinator, OpenIPCamEntry


async def async_setup_entry(
    hass: HomeAssistant, entry: OpenIPCamEntry, async_add_entities: AddConfigEntryEntitiesCallback
) -> None:
    """Add the camera."""
    async_add_entities([OpenIPCamera(entry.runtime_data)])


class OpenIPCamera(CameraEntity, Camera):
    """H.264 where the camera has it, MJPEG and single pictures always."""

    _attr_name = None

    def __init__(self, coordinator: Coordinator) -> None:
        """Set up both base classes."""
        CameraEntity.__init__(self, coordinator, "camera")
        Camera.__init__(self)
        # The relay carries TCP only.
        self.stream_options[CONF_RTSP_TRANSPORT] = "tcp"
        self._look()

    def _look(self) -> None:
        h264 = self.coordinator.data.status.get("h264", True)
        self._attr_supported_features = CameraEntityFeature.STREAM if h264 else CameraEntityFeature(0)

    @callback
    def _handle_coordinator_update(self) -> None:
        self._look()
        super()._handle_coordinator_update()

    async def stream_source(self) -> str | None:
        """For Home Assistant's own player."""
        return self.coordinator.relay.url("h264_aac.sdp")

    async def async_camera_image(self, width: int | None = None, height: int | None = None) -> bytes | None:
        """One picture."""
        try:
            return await self.coordinator.client.picture()
        except CameraError:
            return None

    async def handle_async_mjpeg_stream(self, request: web.Request) -> web.StreamResponse | None:
        """Pass the camera's own MJPEG on."""
        timeout = ClientTimeout(total=None, connect=10, sock_read=30)
        try:
            return await async_aiohttp_proxy_web(
                self.hass, request, self.coordinator.client.get("/video", timeout=timeout)
            )
        except ClientError as err:
            raise web.HTTPBadGateway from err
