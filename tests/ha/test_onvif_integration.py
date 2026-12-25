"""Runs Home Assistant itself with its stock ONVIF integration against a camera.

    pip install pytest-homeassistant-custom-component ha-ffmpeg PyTurboJPEG av numpy \
        onvif-zeep-async onvif_parsers WSDiscovery
    cargo run --example onvif_camera -- ADDRESS 8080 user password   # until its input closes
    CAMERA=ADDRESS,8080,user,password pytest --asyncio-mode=auto tests/ha/test_onvif_integration.py

ADDRESS is the IPv4 address of this machine, as discovery ignores loopback.
"""

import asyncio
import os
import threading

import aiohttp
import pytest
import pytest_socket
from homeassistant.components import camera
from homeassistant.config_entries import ConfigEntryState
from homeassistant.setup import async_setup_component

HOST, PORT, USER, PASSWORD = os.environ.get("CAMERA", "127.0.0.1,8080,,").split(",")


@pytest.fixture(autouse=True)
def camera_is_reachable(socket_enabled):
    pytest_socket.socket_allow_hosts(["127.0.0.1", HOST])


@pytest.fixture
def expected_lingering_tasks():
    return True


@pytest.fixture
def expected_lingering_timers():
    return True


async def set_motion(on):
    auth = {"Authorization": aiohttp.encode_basic_auth(USER, PASSWORD)} if USER else None
    async with aiohttp.ClientSession(headers=auth) as s:
        async with s.get(f"http://{HOST}:{PORT}/settings/test_motion?set={'on' if on else 'off'}") as r:
            assert r.status == 200


async def wait_for(what, seconds=15):
    for _ in range(seconds * 10):
        if value := what():
            return value
        await asyncio.sleep(0.1)
    pytest.fail("timeout")


def stop_discovery_threads():
    """WSDiscovery forgets one where IPv6 is missing, which the plugin objects to."""
    left = [t for t in threading.enumerate() if type(t).__module__.startswith("wsdiscovery")]
    for t in left:
        t.schedule_stop()
    return not left


async def start_flow(hass):
    # With an address Home Assistant also offers a webhook, which the camera declines.
    hass.config.internal_url = "http://192.168.0.2:8123"
    r = await hass.config_entries.flow.async_init("onvif", context={"source": "user"})
    return await hass.config_entries.flow.async_configure(r["flow_id"], {"auto": True})


async def test_added_by_discovery(hass):
    await set_motion(False)
    assert await async_setup_component(hass, "homeassistant", {})
    r = await start_flow(hass)
    assert r["step_id"] == "device", "the camera was not discovered"
    r = await hass.config_entries.flow.async_configure(r["flow_id"], {"host": HOST})
    assert r["step_id"] == "configure"
    login = {"host": HOST, "port": int(PORT), "username": USER, "password": PASSWORD}
    if USER:
        r = await hass.config_entries.flow.async_configure(r["flow_id"], login | {"password": "wrong"})
        assert r["errors"] == {"password": "auth_failed"}
    r = await hass.config_entries.flow.async_configure(r["flow_id"], login)
    assert r["type"] == "create_entry", r
    entry = r["result"]
    await wait_for(lambda: entry.state is ConfigEntryState.LOADED)
    assert len(entry.unique_id) == 17
    print(r["title"], entry.data.get("snapshot_auth"))

    cam = (await wait_for(lambda: hass.states.async_entity_ids("camera")))[0]
    image = await camera.async_get_image(hass, cam, timeout=20)
    assert image.content[:2] == b"\xff\xd8"
    source = await camera.async_get_stream_source(hass, cam)
    assert source.endswith(f"{HOST}:{PORT}/h264_aac.sdp")

    # What the dashboard does for live video: RTSP in, HLS segments out.
    assert await async_setup_component(hass, "stream", {})
    entity = hass.data["camera"].get_entity(cam)
    stream = await entity.async_create_stream()
    hls = stream.add_provider("hls")
    await stream.start()
    assert await asyncio.wait_for(hls.recv(), 20)
    segment = await wait_for(hls.get_segments, 20)
    print("live video:", stream.get_diagnostics() if hasattr(stream, "get_diagnostics") else segment)
    await stream.stop()

    def motion(state):
        return lambda: [
            s.entity_id
            for s in hass.states.async_all("binary_sensor")
            if s.attributes.get("device_class") == "motion" and s.state == state
        ]

    assert len(await wait_for(motion("off"))) == 1
    for _ in range(2):
        await set_motion(True)
        print("on:", await wait_for(motion("on")))
        await set_motion(False)
        await wait_for(motion("off"))

    assert await hass.config_entries.async_unload(entry.entry_id)
    await wait_for(stop_discovery_threads, 5)
