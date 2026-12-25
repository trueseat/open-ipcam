#!/usr/bin/env python3
"""Checks a running camera with the client library that Home Assistant's
"Android IP Webcam" integration uses.

    pip install pydroid-ipcam
    ipwebcam_check.py HOST PORT [USER PASSWORD]

Settings are put back afterwards. Recording is tried only if the camera offers it.
"""

import asyncio
import sys

import aiohttp
from pydroid_ipcam import PyDroidIPCam
from pydroid_ipcam.exceptions import PyDroidIPCamException, Unauthorized


def check(name, ok, detail=""):
    print(f"{'ok  ' if ok else 'FAIL'} {name} {detail}".rstrip())
    if not ok:
        check.failed += 1


check.failed = 0


async def main(host, port, user=None, password=None):
    async with aiohttp.ClientSession() as session:
        cam = PyDroidIPCam(session, host, port, user, password, ssl=False)
        await cam.update()
        settings = cam.current_settings
        check("update", bool(cam.status_data.get("name")), cam.status_data.get("name", ""))
        check("settings", all(isinstance(v, str) for v in cam.status_data["curvals"].values()), str(settings))
        check("choices", isinstance(cam.available_settings, dict))
        for sensor in cam.enabled_sensors:
            value = cam.get_sensor_value(sensor)
            check(f"sensor {sensor}", isinstance(value, (int, float)), f"{value} {cam.get_sensor_unit(sensor)}")

        async def switch(key, action):
            """Turns a switch the other way and back, and looks at the result."""
            before = settings.get(key)
            if not isinstance(before, bool):
                print(f"skip {key} (not offered)")
                return
            for want in (not before, before):
                accepted = await action(want)
                for _ in range(20):
                    await cam.update()
                    if cam.current_settings[key] is want:
                        break
                    await asyncio.sleep(0.1)
                check(f"{key} {want}", accepted and cam.current_settings[key] is want)

        await switch("torch", cam.torch)
        await switch("focus", cam.focus)
        await switch("video_recording", lambda on: cam.record(on, tag="check"))
        for key, action in (
            ("night_vision", cam.set_night_vision),
            ("overlay", cam.set_overlay),
            ("motion_detect", cam.set_motion_detect),
        ):
            await switch(key, action)

        for key, action, value in (("zoom", cam.set_zoom, 150), ("quality", cam.set_quality, 60)):
            if key not in settings:
                print(f"skip {key} (not offered)")
                continue
            for want in (value, int(settings[key])):
                accepted = await action(want)
                await cam.update()
                check(f"{key} {want}", accepted and cam.current_settings[key] == want)

        try:
            accepted = await cam.change_setting("no_such_setting", True)
        except PyDroidIPCamException:
            accepted = False
        check("unknown setting refused", not accepted)

        auth = aiohttp.BasicAuth(user, password) if user and password else None
        async with session.get(cam.image_url, auth=auth) as r:
            data = await r.read()
            check("snapshot", r.status == 200 and data[:2] == b"\xff\xd8", f"{len(data)} bytes")
        async with session.get(cam.mjpeg_url, auth=auth) as r:
            reader = aiohttp.MultipartReader.from_response(r)
            sizes = []
            for _ in range(3):
                part = await reader.next()
                sizes.append(len(await part.read()))
            check("MJPEG", all(sizes), f"{sizes} bytes")
            await cam.update()
            check("viewer counted", cam.status_data["video_connections"] >= 1)
        async with session.get(cam.audio_wav_url, auth=auth) as r:
            if r.status == 404:
                print("skip sound (no microphone)")
            else:
                data = await r.content.readexactly(4096)
                check("sound", data[:4] == b"RIFF" and data[8:12] == b"WAVE")

        if auth:
            try:
                await PyDroidIPCam(session, host, port, user, password + "x", ssl=False).update()
                check("wrong password refused", False)
            except Unauthorized:
                check("wrong password refused", True)
    return check.failed


if __name__ == "__main__":
    if len(sys.argv) not in (3, 5):
        sys.exit(__doc__)
    sys.exit(1 if asyncio.run(main(sys.argv[1], int(sys.argv[2]), *sys.argv[3:])) else 0)
