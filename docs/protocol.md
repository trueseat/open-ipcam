# Network protocol

One TCP port (default 8080) carries plain HTTP/1.1 and RTSP/1.0. The paths match
what Home Assistant's *Android IP Webcam* integration (`pydroid-ipcam`) requests.

With a user name and password set, every HTTP path and RTSP method except
`OPTIONS` needs them (HTTP Basic; RTSP Digest or Basic).

| Path | Result |
|---|---|
| `/` | Web control page |
| `/video` | MJPEG, `multipart/x-mixed-replace` |
| `/shot.jpg`, `/photo.jpg` | One fresh JPEG |
| `/audio.wav`, `/audio.aac` | Endless audio; 404 without a microphone |
| `/status.json?show_avail=1` | `{"name","video_connections","audio_connections","video_size":"1280x720","curvals":{"torch":"off",...},"avail":{"torch":["on","off"],...}}`; all `curvals` are strings |
| `/sensors.json` | `{"battery_level":{"unit":"%","data":[[unix_ms,[87.0]]]},...}`; the client reads `data[-1][-1][0]` |
| `/settings/{key}?set={value}` | Changes a setting |
| `/settings/ptz?zoom={n}` | Zoom, 100 = none |
| `/enabletorch`, `/disabletorch`, `/focus`, `/nofocus` | Camera controls |
| `/startvideo?force=1&tag=x`, `/stopvideo?force=1` | Recording |
| `/recordings.json`, `/recordings/{name}` | List; download (Range supported) |
| `POST /recordings/{name}/delete` | Delete |
| `rtsp://host:port/{jpeg,h264}_{none,aac,pcm,ulaw,alaw,opus}.sdp` | RTSP; a missing codec is replaced (H.264 by JPEG, AAC and Opus by what the camera has) |

Commands answer `200` with the body `Ok`; a rejected command answers `4xx` with
the reason (never containing "Ok").

ONVIF is served at `POST /onvif/device_service` (and sibling services) on the same
port, with WS-Discovery on UDP 3702.

Without a password, HTTP and ONVIF requests must name the camera by IP address,
single-label name or local name (`.local`, `.lan`, `.home`, `.home.arpa`,
`.internal`, `.localdomain`, `.localhost`, `.fritz.box`) in `Host`, or by a name in
`allowed_hosts`; anything else gets `403`. This stops DNS rebinding.

`max_clients` connections are served at once. With a password, one address (IPv6:
one /64) may have about half as many that have not logged in, a refused HTTP request
closes its connection, and when there is no room the oldest connection that has not
logged in is closed. Without a password, one address gets about half of all
connections. Clients without a place get `503`.

The zoom setting is called `zoom`. Ten wrong passwords from one address, over any
of the three protocols, pause logins from that address for five seconds. So do 30
from one IPv6 /64, except for addresses that have logged in during the last day.
