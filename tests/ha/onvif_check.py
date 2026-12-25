#!/usr/bin/env python3
"""Repeats against a running camera what Home Assistant's ONVIF integration does,
with the libraries that it pins.

    pip install onvif-zeep-async==4.3.0 onvif_parsers==3.5.0 WSDiscovery==2.1.2
    onvif_check.py HOST PORT [USER PASSWORD]

Motion on and off is tested if the camera has the setting `test_motion`
(`cargo run --example onvif_camera`), the picture if ffprobe is installed.
"""

import asyncio
import datetime as dt
import os
import shutil
import sys
from urllib.parse import urlparse

import aiohttp
import onvif
import onvif_parsers
from onvif import ONVIFCamera
from onvif.util import is_auth_error
from wsdiscovery.discovery import ThreadedWSDiscovery
from wsdiscovery.qname import QName
from wsdiscovery.scope import Scope
from yarl import URL
from zeep.exceptions import Fault

failed = 0


def check(name, ok, detail=""):
    global failed
    failed += not ok
    print(f"{'ok  ' if ok else 'FAIL'} {name} {detail}".rstrip())


def camera(host, port, user, password):
    wsdl = os.path.join(os.path.dirname(onvif.__file__), "wsdl")
    return ONVIFCamera(host, port, user, password, wsdl, no_cache=True)


def discover():
    d = ThreadedWSDiscovery(ttl=4, relates_to=True)
    try:
        d.start()
        found = d.searchServices(
            types=[QName("http://www.onvif.org/ver10/network/wsdl", "NetworkVideoTransmitter", "dp0")],
            scopes=[Scope("onvif://www.onvif.org/Profile/Streaming")],
            timeout=4,
        )
        return [(urlparse(s.getXAddrs()[0]), [x.getValue() for x in s.getScopes()]) for s in found]
    finally:
        d.stop()


async def wrong_password(host, port, user):
    cam = camera(host, port, user, "wrong-password")
    try:
        await cam.update_xaddrs()
        await (await cam.create_devicemgmt_service()).GetNetworkInterfaces()
        check("wrong password", False, "was accepted")
    except Fault as e:
        check("wrong password", is_auth_error(e), e.message)
    finally:
        await cam.close()


async def set_motion(host, port, auth, on):
    async with aiohttp.ClientSession(headers=auth) as s:
        url = f"http://{host}:{port}/settings/test_motion?set={'on' if on else 'off'}"
        async with s.get(url) as r:
            return r.status == 200


async def motion_events(service, mac, seconds):
    """One PullMessages, parsed like Home Assistant does it."""
    r = await service.PullMessages({"MessageLimit": 100, "Timeout": dt.timedelta(seconds=seconds)})
    out = []
    for msg in r.NotificationMessage or []:
        topic = msg.Topic._value_1.rstrip("/.")
        for e in await onvif_parsers.parse(topic, mac, msg):
            out.append((e.platform, e.device_class, e.value, msg.Message._value_1.PropertyOperation))
    return out


async def ffprobe(uri):
    p = await asyncio.create_subprocess_exec(
        "ffprobe", "-v", "error", "-rtsp_transport", "tcp", "-select_streams", "v",
        "-show_entries", "stream=codec_name,width,height", "-of", "csv=p=0", uri,
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.STDOUT,
    )  # fmt: skip
    try:
        return (await asyncio.wait_for(p.communicate(), 20))[0].decode().strip()
    except TimeoutError:
        p.kill()
        return "timeout"


async def main(host, port, user="", password=""):
    port = int(port)
    auth = {"Authorization": aiohttp.encode_basic_auth(user, password)} if user else None
    if user:
        await wrong_password(host, port, user)

    cam = camera(host, port, user, password)
    await cam.update_xaddrs()
    check("services", len(cam.xaddrs) == 3, str(sorted(cam.xaddrs)))
    check("same address", all(f"//{host}:{port}/" in x for x in cam.xaddrs.values()))
    caps = await cam.get_capabilities()
    check("pull points", caps["Events"]["WSPullPointSupport"] is True)

    dev = await cam.create_devicemgmt_service()
    t = await dev.GetSystemDateAndTime()
    d, c = t.UTCDateTime.Date, t.UTCDateTime.Time
    cam_time = dt.datetime(d.Year, d.Month, d.Day, c.Hour, c.Minute, c.Second, tzinfo=dt.UTC)
    skew = (cam_time - dt.datetime.now(dt.UTC)).total_seconds()
    check("clock", abs(skew) < 5 and t.DateTimeType == "NTP", f"{skew:+.1f} s")
    info = await dev.GetDeviceInformation()
    check("device", bool(info.Manufacturer and info.Model and info.SerialNumber), f"{info.Manufacturer} {info.Model}")
    macs = [i.Info.HwAddress for i in await dev.GetNetworkInterfaces() if i.Enabled]
    check("MAC", len(macs) == 1 and len(macs[0]) == 17, str(macs))
    mac = macs[0]
    try:
        await dev.SystemReboot()
        check("unsupported call", False)
    except Fault as e:
        check("unsupported call", not is_auth_error(e) and "ActionNotSupported" in str(e.subcodes[0].text), e.message)

    media = await cam.create_media_service()
    check("snapshot support", (await media.GetServiceCapabilities()).SnapshotUri is True)
    for absent in ("ptz", "imaging"):
        try:
            cam.get_definition(absent)
            check(f"no {absent}", False)
        except onvif.ONVIFError:
            check(f"no {absent}", True)
    profiles = await media.GetProfiles()
    h264 = [p for p in profiles if p.VideoEncoderConfiguration and p.VideoEncoderConfiguration.Encoding == "H264"]
    check("H.264 profile", len(h264) == 1)
    size = h264[0].VideoEncoderConfiguration.Resolution
    req = media.create_type("GetStreamUri")
    req.ProfileToken = h264[0].token
    req.StreamSetup = {"Stream": "RTP-Unicast", "Transport": {"Protocol": "RTSP"}}
    uri = URL((await media.GetStreamUri(req)).Uri)
    check("stream address", (uri.host, uri.port) == (host, port), str(uri))
    if user:
        uri = uri.with_user(user).with_password(password)
    if shutil.which("ffprobe"):
        got = await ffprobe(str(uri))
        check("video", got.startswith(f"h264,{size.Width},{size.Height}"), got)
    # Home Assistant tries Digest and then Basic, and remembers what worked.
    image = None
    for basic in (False, True):
        try:
            image = image or await cam.get_snapshot(h264[0].token, basic, timeout=10)
        except onvif.ONVIFError as e:
            print(f"     snapshot with {'Basic' if basic else 'Digest'}: {type(e).__name__}")
    check("snapshot", bool(image) and image[:2] == b"\xff\xd8", f"{len(image or b'')} bytes")

    lost = []
    manager = await cam.create_pullpoint_manager(dt.timedelta(minutes=10), lambda: lost.append(1))
    await manager.set_synchronization_point()
    service = manager.get_service()
    events = await motion_events(service, mac, 5)
    check("initial motion state", [e[:2] + e[3:] for e in events] == [("binary_sensor", "motion", "Initialized")], str(events))
    if await set_motion(host, port, auth, False):
        await asyncio.sleep(0.5)
        while await motion_events(service, mac, 0):
            pass
        for on in (True, False):
            pull = asyncio.create_task(motion_events(service, mac, 20))
            await asyncio.sleep(1)
            check("pull waits", not pull.done())
            start = asyncio.get_running_loop().time()
            await set_motion(host, port, auth, on)
            events = await pull
            took = asyncio.get_running_loop().time() - start
            check(f"motion {on}", [e[2] for e in events] == [on] and took < 1, f"after {took:.2f} s")
    else:
        print("skip motion changes: no test_motion setting")
    start = asyncio.get_running_loop().time()
    check("quiet pull", not await motion_events(service, mac, 2) and asyncio.get_running_loop().time() - start > 1.8)
    renewed = await manager._subscription.Renew(cam.get_next_termination_time(dt.timedelta(minutes=10)))
    left = (renewed.TerminationTime - renewed.CurrentTime).total_seconds()
    check("renew", left == 600 and not lost)
    await manager.shutdown()
    try:
        await motion_events(service, mac, 1)
        check("unsubscribe", False)
    except Fault as e:
        check("unsubscribe", not is_auth_error(e), e.message)
    await cam.close()

    found = [s for u, s in await asyncio.to_thread(discover) if (u.hostname, u.port) == (host, port)]
    check("discovery", len(found) == 1, str(found))
    if found:
        check("discovered MAC", f"onvif://www.onvif.org/MAC/{mac}" in found[0])


if __name__ == "__main__":
    if len(sys.argv) not in (3, 5):
        sys.exit(__doc__)
    asyncio.run(main(*sys.argv[1:]))
    sys.exit(bool(failed))
