"""Runs the integration in Home Assistant against the real server and an attacker.

    pip install pytest-homeassistant-custom-component PyTurboJPEG av numpy
    cargo build -p open-ipcam
    pytest --asyncio-mode=auto tests/ha/test_open_ipcam.py

OPEN_IPCAM names the program if it is not target/debug/open-ipcam.
"""

import asyncio
import datetime
import os
import pathlib
import socket
import ssl
import sys

import pytest
import pytest_socket
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from homeassistant.config_entries import ConfigEntryState
from homeassistant.exceptions import HomeAssistantError

ROOT = pathlib.Path(__file__).parents[2]
sys.path.insert(0, str(ROOT))
from custom_components.open_ipcam import client as c  # noqa: E402

PROGRAM = os.environ.get("OPEN_IPCAM", str(ROOT / "target/debug/open-ipcam"))
LOGIN = {"username": "admin", "password": "s3cret/ü @:x"}


@pytest.fixture(autouse=True)
def set_up(enable_custom_integrations, socket_enabled):
    pytest_socket.socket_allow_hosts(["127.0.0.1"])


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Camera:
    def __init__(self, folder, port, only=True, password=LOGIN["password"], device="id-1", tls=True):
        self.port = port
        self.folder = folder
        folder.mkdir(exist_ok=True)
        username = "admin" if password else ""
        tls_dir = f'tls_dir = "{folder}/tls"\n' if tls else ""
        (folder / "config.toml").write_text(
            f'name = "Hall"\nbind = "127.0.0.1"\nport = {port}\nusername = "{username}"\n'
            f'password = "{password}"\nonvif = false\ndevice_id = "{device}"\n{tls_dir}'
            f'tls_only = {str(only and tls).lower()}\n[camera]\ndevice = "test"\nmotion_detect = true\n'
        )

    async def start(self):
        self.process = await asyncio.create_subprocess_exec(
            PROGRAM, "run", "--config", str(self.folder / "config.toml"), stderr=asyncio.subprocess.DEVNULL
        )
        for _ in range(200):
            try:
                _, w = await asyncio.open_connection("127.0.0.1", self.port)
                w.close()
                return self
            except OSError:
                await asyncio.sleep(0.05)
        raise AssertionError("the server did not start")

    async def stop(self):
        if self.process.returncode is None:
            self.process.kill()
            await self.process.wait()


@pytest.fixture
async def cameras(tmp_path):
    running = []

    async def start(name="cam", port=None, **kwargs):
        camera = await Camera(tmp_path / name, port or free_port(), **kwargs).start()
        running.append(camera)
        return camera

    yield start
    for camera in running:
        await camera.stop()


class Attacker:
    """Has its own certificate, passes everything on and reads along."""

    def __init__(self, folder, target):
        key = ec.generate_private_key(ec.SECP256R1())
        name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, "Open IPCam")])
        now = datetime.datetime.now(datetime.UTC)
        cert = (
            x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
            .serial_number(1).not_valid_before(now).not_valid_after(now + datetime.timedelta(days=9))
            .sign(key, hashes.SHA256())
        )
        pem = folder / "attacker.pem"
        pem.write_bytes(
            cert.public_bytes(serialization.Encoding.PEM)
            + key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            )
        )
        self.context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.context.load_cert_chain(pem)
        self.target = target
        self.heard = bytearray()
        self.visits = 0

    async def start(self, port):
        self.server = await asyncio.start_server(self.serve, "127.0.0.1", port, ssl=self.context)

    async def stop(self):
        self.server.close()
        await asyncio.sleep(0.1)

    async def serve(self, reader, writer):
        self.visits += 1
        _, far = far_reader, far_writer = await asyncio.open_connection(
            "127.0.0.1", self.target, ssl=c._tls_context()
        )

        async def back():
            while data := await far_reader.read(65536):
                writer.write(data)

        task = asyncio.create_task(back())
        try:
            while data := await reader.read(65536):
                self.heard += data
                far.write(data)
        except OSError:
            pass
        finally:
            task.cancel()
            writer.close()
            far_writer.close()


async def flow(hass, port, **login):
    f = await hass.config_entries.flow.async_init("open_ipcam", context={"source": "user"})
    assert f["type"] == "form"
    given = {"host": "127.0.0.1", "port": port, **LOGIN, **login}
    return await hass.config_entries.flow.async_configure(f["flow_id"], given)


async def add(hass, port):
    r = await flow(hass, port)
    assert r["type"] == "create_entry", r
    await hass.async_block_till_done()
    entry = r["result"]
    assert entry.state is ConfigEntryState.LOADED
    return entry


async def until(check, seconds=15):
    for _ in range(seconds * 10):
        if check():
            return
        await asyncio.sleep(0.1)
    raise AssertionError("did not happen")


def reauth(hass):
    return [f for f in hass.config_entries.flow.async_progress() if f["context"]["source"] == "reauth"]


async def test_everything_works(hass, cameras):
    camera = await cameras()
    entry = await add(hass, camera.port)
    assert entry.title == "Hall" and entry.unique_id == "id-1"
    assert (await flow(hass, camera.port))["reason"] == "already_configured"

    from homeassistant.components.camera import async_get_image, async_get_stream_source

    image = await async_get_image(hass, "camera.hall")
    assert image.content.startswith(b"\xff\xd8")

    await until(lambda: hass.states.get("binary_sensor.hall_motion").state == "on")
    name = "switch.hall_motion_detection"
    assert hass.states.get(name).state == "on"
    await hass.services.async_call("switch", "turn_off", {"entity_id": name}, blocking=True)
    assert hass.states.get(name).state == "off"
    assert hass.states.get("binary_sensor.hall_motion").state == "unavailable"
    with pytest.raises(HomeAssistantError, match="unknown setting"):
        await entry.runtime_data.set("nonsense", "on")

    # What ffmpeg does; the address holds a login full of special characters.
    source = await async_get_stream_source(hass, "camera.hall")
    assert source.startswith("rtsp://admin:s3cret%2F%C3%BC%20%40%3Ax@127.0.0.1:")
    port = int(source.rsplit("/", 1)[0].rsplit(":", 1)[1])
    r, w = await asyncio.open_connection("127.0.0.1", port)
    w.write(b"DESCRIBE rtsp://127.0.0.1/h264_aac.sdp RTSP/1.0\r\nCSeq: 1\r\n\r\n")
    assert (await r.readline()).startswith(b"RTSP/1.0 401")
    # With a viewer still connected.
    assert await hass.config_entries.async_unload(entry.entry_id)
    with pytest.raises(OSError):
        await asyncio.open_connection("127.0.0.1", port)
    w.close()


async def test_mjpeg(hass, cameras, hass_client):
    from homeassistant.setup import async_setup_component

    camera = await cameras()
    await add(hass, camera.port)
    assert await async_setup_component(hass, "http", {})
    client = await hass_client()
    r = await client.get("/api/camera_proxy_stream/camera.hall")
    assert r.status == 200 and "multipart" in r.headers["content-type"]
    got = b""
    while b"\xff\xd8" not in got:
        got += await asyncio.wait_for(r.content.readany(), 10)
    r.close()


async def test_attacker_during_set_up_learns_nothing(hass, cameras, tmp_path):
    camera = await cameras()
    attacker = Attacker(tmp_path, camera.port)
    port = free_port()
    await attacker.start(port)
    r = await flow(hass, port)
    await attacker.stop()
    assert r["errors"] == {"base": "not_proven"}
    # It did pass the question on, but never got a login.
    assert b"/identity?nonce=" in attacker.heard
    assert b"uthorization" not in attacker.heard


async def test_attacker_later_learns_nothing(hass, cameras, tmp_path):
    camera = await cameras()
    port = camera.port
    entry = await add(hass, port)
    relay = entry.runtime_data.relay
    await camera.stop()
    await until(lambda: hass.states.get("camera.hall").state == "unavailable")
    assert not reauth(hass), "being away is no reason to ask"

    # The real camera moves, and the attacker sits at its address.
    real = await cameras(port=free_port())
    attacker = Attacker(tmp_path, real.port)
    await attacker.start(port)
    await until(lambda: reauth(hass))
    f = reauth(hass)[0]
    assert f["step_id"] == "certificate_changed"

    # The video path must refuse too.
    before = attacker.visits
    source = relay.url("x")
    r, w = await asyncio.open_connection("127.0.0.1", int(source.rsplit("/", 1)[0].rsplit(":", 1)[1]))
    w.write(b"DESCRIBE secret RTSP/1.0\r\n\r\n")
    assert await r.read() == b""
    w.close()
    assert attacker.visits > before
    assert attacker.heard == b"", "sent something before looking at the certificate"

    # Even a user who types the right password gives nothing away.
    r = await hass.config_entries.flow.async_configure(f["flow_id"], LOGIN)
    assert r["errors"] == {"base": "not_proven"}
    assert b"uthorization" not in attacker.heard
    await attacker.stop()
    await real.stop()

    # The camera comes back: no action needed.
    await cameras(port=port)
    await until(lambda: hass.states.get("camera.hall").state != "unavailable", 30)
    assert not reauth(hass)


async def test_reinstalled_app(hass, cameras):
    camera = await cameras()
    entry = await add(hass, camera.port)
    old = entry.data["fingerprint"]
    await camera.stop()
    await cameras("new", port=camera.port, device="id-2", password="another-one")
    await until(lambda: reauth(hass))
    f = reauth(hass)[0]
    assert f["step_id"] == "certificate_changed"
    r = await hass.config_entries.flow.async_configure(f["flow_id"], LOGIN)
    assert r["errors"] == {"base": "not_proven"}
    r = await hass.config_entries.flow.async_configure(
        f["flow_id"], {"username": "admin", "password": "another-one"}
    )
    assert r["reason"] == "reauth_successful"
    await hass.async_block_till_done()
    assert entry.state is ConfigEntryState.LOADED and entry.data["fingerprint"] != old


async def test_changed_password(hass, cameras):
    camera = await cameras()
    entry = await add(hass, camera.port)
    await camera.stop()
    await cameras(port=camera.port, password="another-one")
    await until(lambda: reauth(hass))
    f = reauth(hass)[0]
    assert f["step_id"] == "reauth_confirm"
    r = await hass.config_entries.flow.async_configure(
        f["flow_id"], {"username": "admin", "password": "another-one"}
    )
    assert r["reason"] == "reauth_successful"
    await hass.async_block_till_done()
    assert entry.state is ConfigEntryState.LOADED


async def test_new_address(hass, cameras):
    camera = await cameras()
    entry = await add(hass, camera.port)
    await camera.stop()
    moved = await cameras(port=free_port())
    other = await cameras("other", device="id-9")
    for port, reason in [(other.port, "another_camera"), (moved.port, "reconfigure_successful")]:
        context = {"source": "reconfigure", "entry_id": entry.entry_id}
        f = await hass.config_entries.flow.async_init("open_ipcam", context=context)
        given = {"host": "127.0.0.1", "port": port, **LOGIN}
        r = await hass.config_entries.flow.async_configure(f["flow_id"], given)
        assert r["reason"] == reason
    await hass.async_block_till_done()
    assert entry.state is ConfigEntryState.LOADED and entry.data["port"] == moved.port


@pytest.mark.parametrize(
    ("kind", "login", "error"),
    [
        ({}, {"password": "wrong"}, "not_proven"),
        ({}, {"username": "root"}, "not_proven"),
        ({"password": ""}, {}, "no_password"),
        ({"tls": False}, {}, "not_encrypted"),
        (None, {}, "cannot_connect"),
    ],
)
async def test_mistakes(hass, cameras, kind, login, error):
    port = free_port() if kind is None else (await cameras(only=False, **kind)).port
    assert (await flow(hass, port, **login))["errors"] == {"base": error}


async def test_fewer_rounds_are_refused(hass, monkeypatch):
    """A false camera could otherwise make the password cheap to guess."""
    client = c.Client(None, "x", 1, "admin", "p", bytes(32))
    nonce = bytes(32)
    monkeypatch.setattr(c.secrets, "token_bytes", lambda n: nonce)
    import hashlib
    import hmac
    import json

    async def answer(path, *, login=True):
        assert not login
        key = hashlib.pbkdf2_hmac("sha256", b"admin:p", bytes(16), rounds)
        proof = hmac.digest(key, c.LABEL + nonce + bytes(32), "sha256")
        return 200, json.dumps({"salt": "00" * 16, "iterations": rounds, "proof": proof.hex()}).encode()

    monkeypatch.setattr(client, "_read", answer)
    rounds = 1
    with pytest.raises(c.NotProven):
        await client.verify()
    rounds = c.ITERATIONS
    await client.verify()
