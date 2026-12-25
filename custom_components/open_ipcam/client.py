"""Talks to one camera, and only to the one whose certificate is known.

Knows nothing of Home Assistant. The protocol is in docs/protocol.md.
"""

from __future__ import annotations

import asyncio
import base64
import contextlib
import hashlib
import hmac
import json
import secrets
import ssl
from typing import Any
from urllib.parse import quote

import aiohttp

ITERATIONS = 600_000
LABEL = b"open-ipcam identity v1\0"
TIMEOUT = aiohttp.ClientTimeout(total=10)
# An old tablet that has just started needs a while to work out its proof.
PROOF_TIMEOUT = aiohttp.ClientTimeout(total=60)
MAX_ANSWER = 64 * 1024
CHUNK = 64 * 1024


class CameraError(Exception):
    """The camera cannot be reached or gives no sensible answer."""


class NotEncrypted(CameraError):
    """Something answers, but does not speak TLS."""


class NoPassword(CameraError):
    """Without a password a camera cannot prove anything."""


class NotProven(CameraError):
    """Wrong user name or password, or not the camera but someone in between."""


class WrongPassword(CameraError):
    """The camera refuses the login."""


class CertificateChanged(CameraError):
    """Not the certificate that was remembered."""


def _tls_context() -> ssl.SSLContext:
    """No authority knows the camera, so its certificate is compared instead."""
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    return context


async def _open(host: str, port: int) -> tuple[asyncio.StreamReader, asyncio.StreamWriter, bytes]:
    """An encrypted connection and the fingerprint of whoever answered."""
    try:
        async with asyncio.timeout(10):
            reader, writer = await asyncio.open_connection(host, port, ssl=_tls_context())
    except (ssl.SSLError, ConnectionResetError) as err:
        raise NotEncrypted(str(err)) from err
    except (OSError, ValueError, TimeoutError) as err:
        raise CameraError(str(err) or "no answer") from err
    certificate = writer.get_extra_info("ssl_object").getpeercert(binary_form=True)
    return reader, writer, hashlib.sha256(certificate).digest()


async def _close(writer: asyncio.StreamWriter) -> None:
    writer.close()
    with contextlib.suppress(OSError, TimeoutError):
        async with asyncio.timeout(2):
            await writer.wait_closed()


async def fetch_fingerprint(host: str, port: int) -> bytes:
    """SHA-256 of the certificate shown at this address; proves nothing yet."""
    _, writer, fingerprint = await _open(host, port)
    await _close(writer)
    return fingerprint


def _expected_proof(login: str, salt: bytes, nonce: bytes, fingerprint: bytes) -> bytes:
    key = hashlib.pbkdf2_hmac("sha256", login.encode(), salt, ITERATIONS)
    return hmac.digest(key, LABEL + nonce + fingerprint, "sha256")


class Client:
    """Requests to one camera."""

    def __init__(
        self,
        session: aiohttp.ClientSession,
        host: str,
        port: int,
        username: str,
        password: str,
        fingerprint: bytes,
    ) -> None:
        """Every connection is checked against `fingerprint` before anything is sent."""
        self._session = session
        self.host = host
        self.port = port
        self._username = username
        self._password = password
        self.fingerprint = fingerprint
        # One object, since the connection pool tells them apart by identity.
        self._pin = aiohttp.Fingerprint(fingerprint)
        name = f"[{host}]" if ":" in host else host
        self._base = f"https://{name}:{port}"
        login = base64.b64encode(f"{username}:{password}".encode()).decode()
        self._auth = {"Authorization": f"Basic {login}"}

    def get(self, path: str, *, login: bool = True, **kwargs: Any) -> Any:
        """A request, for `async with`."""
        return self._session.get(
            self._base + path,
            ssl=self._pin,
            headers=self._auth if login else None,
            allow_redirects=False,
            **kwargs,
        )

    async def _read(self, path: str, *, login: bool = True, limit: int = MAX_ANSWER) -> tuple[int, bytes]:
        try:
            async with self.get(path, login=login, timeout=TIMEOUT if login else PROOF_TIMEOUT) as r:
                if login and r.status == 401:
                    raise WrongPassword
                body = bytearray()
                async for part in r.content.iter_any():
                    body += part
                    if len(body) > limit:
                        raise CameraError("the answer is too long")
                return r.status, bytes(body)
        except aiohttp.ServerFingerprintMismatch as err:
            raise CertificateChanged from err
        except (aiohttp.ClientError, TimeoutError) as err:
            raise CameraError(str(err) or "no answer") from err

    async def _json(self, path: str, *, login: bool = True) -> dict[str, Any]:
        status, body = await self._read(path, login=login)
        if status != 200:
            raise CameraError(f"{path.partition('?')[0]}: status {status}")
        try:
            value = json.loads(body)
        except ValueError as err:
            raise CameraError("not JSON") from err
        if not isinstance(value, dict):
            raise CameraError("unexpected JSON")
        return value

    async def verify(self) -> None:
        """Let the camera prove that this certificate is its own.

        The answer depends on the password and the certificate. Someone in between can
        pass the question on, but the camera answers for its certificate, not theirs.
        The password itself is not sent.
        """
        nonce = secrets.token_bytes(32)
        path = f"/identity?nonce={nonce.hex()}"
        status, _ = answer = await self._read(path, login=False)
        if status == 404:
            raise NoPassword
        if status != 200:
            raise CameraError(f"/identity: status {status}")
        try:
            data = json.loads(answer[1])
            salt, proof = bytes.fromhex(data["salt"]), bytes.fromhex(data["proof"])
            rounds = data["iterations"]
        except (ValueError, KeyError, TypeError) as err:
            raise CameraError("bad identity") from err
        # A false camera must not make guessing the password cheaper.
        if rounds != ITERATIONS or len(salt) != 16:
            raise NotProven
        login = f"{self._username}:{self._password}"
        expected = await asyncio.to_thread(_expected_proof, login, salt, nonce, self.fingerprint)
        if not hmac.compare_digest(expected, proof):
            raise NotProven

    async def status(self) -> dict[str, Any]:
        """Name, settings and what they may be set to."""
        return await self._json("/status.json?show_avail=1")

    async def sensors(self) -> dict[str, tuple[float, str]]:
        """Value and unit by name."""
        found = {}
        for name, sensor in (await self._json("/sensors.json")).items():
            with contextlib.suppress(KeyError, IndexError, TypeError, ValueError):
                found[name] = (float(sensor["data"][-1][-1][0]), str(sensor["unit"]))
        return found

    async def set(self, key: str, value: str) -> None:
        """Change a setting."""
        status, body = await self._read(f"/settings/{quote(key)}?set={quote(value)}")
        if status != 200:
            raise CameraError(body.decode(errors="replace")[:200])

    async def picture(self) -> bytes:
        """One JPEG."""
        status, body = await self._read("/shot.jpg", limit=32 * 1024 * 1024)
        if status != 200:
            raise CameraError(f"no picture: status {status}")
        return body


class Relay:
    """Lets ffmpeg, which cannot check a certificate like this, reach the video.

    Listens on this computer only and passes the bytes through a checked connection.
    The camera still asks for the login.
    """

    def __init__(self, client: Client) -> None:
        """Nothing runs before `start`."""
        self._client = client
        self._server: asyncio.Server | None = None
        self._tasks: set[asyncio.Task[None]] = set()

    async def start(self) -> None:
        """Listen on a free port."""
        self._server = await asyncio.start_server(self._accept, "127.0.0.1", 0)

    async def stop(self) -> None:
        """Close the port and everything that runs through it."""
        if self._server:
            self._server.close()
        for task in self._tasks:
            task.cancel()
        await asyncio.gather(*self._tasks, return_exceptions=True)

    def url(self, stream: str) -> str:
        """Address for ffmpeg; the port differs after each start."""
        assert self._server
        port = self._server.sockets[0].getsockname()[1]
        c = self._client
        login = f"{quote(c._username, safe='')}:{quote(c._password, safe='')}"
        return f"rtsp://{login}@127.0.0.1:{port}/{stream}"

    def _accept(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        task = asyncio.create_task(self._serve(reader, writer))
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)

    async def _serve(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        far = None
        try:
            far_reader, far, fingerprint = await _open(self._client.host, self._client.port)
            # Before the first byte: what follows contains the login.
            if fingerprint != self._client.fingerprint:
                return
            pipes = {
                asyncio.create_task(_pipe(reader, far)),
                asyncio.create_task(_pipe(far_reader, writer)),
            }
            try:
                await asyncio.wait(pipes, return_when=asyncio.FIRST_COMPLETED)
            finally:
                for pipe in pipes:
                    pipe.cancel()
                await asyncio.gather(*pipes, return_exceptions=True)
        except CameraError:
            pass  # ffmpeg sees a closed connection and tries again
        finally:
            writer.close()
            if far:
                far.close()


async def _pipe(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
    with contextlib.suppress(OSError):
        while data := await reader.read(CHUNK):
            writer.write(data)
            await writer.drain()
