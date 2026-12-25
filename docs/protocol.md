# Network protocol

One TCP port (default 8080) carries plain HTTP/1.1 and RTSP/1.0. The paths match
what Home Assistant's *Android IP Webcam* integration (`pydroid-ipcam`) requests.

With a user name and password set, every HTTP path and RTSP method except
`OPTIONS` needs them (HTTP Basic; RTSP Digest or Basic).

| Path | Result |
|---|---|
| `/identity?nonce={64 hex digits}` | Encrypted connections only, no login: proof that the certificate is the camera's, see below |
| `/` | Web control page |
| `/video` | MJPEG, `multipart/x-mixed-replace` |
| `/shot.jpg`, `/photo.jpg` | One fresh JPEG |
| `/audio.wav`, `/audio.aac` | Endless audio; 404 without a microphone |
| `/status.json?show_avail=1` | `{"name","device_id","h264":true,"video_connections","audio_connections","video_size":"1280x720","curvals":{"torch":"off",...},"avail":{"torch":["on","off"],...}}`; all `curvals` are strings |
| `/sensors.json` | `{"battery_level":{"unit":"%","data":[[unix_ms,[87.0]]]},...}`; the client reads `data[-1][-1][0]` |
| `/settings/{key}?set={value}` | Changes a setting |
| `/settings/ptz?zoom={n}` | Zoom, 100 = none |
| `/enabletorch`, `/disabletorch`, `/focus`, `/nofocus` | Camera controls |
| `/startvideo?force=1&tag=x`, `/stopvideo?force=1` | Recording |
| `/recordings.json`, `/recordings/{name}` | List; download (Range supported) |
| `POST /recordings/{name}/delete` | Delete |
| `rtsp://host:port/{jpeg,h264}_{none,aac,pcm,ulaw,alaw,opus}.sdp` | RTSP; a missing codec is replaced (H.264 by JPEG, AAC and Opus by what the camera has) |

## Encryption

If `tls_dir` is set, the same port also answers TLS 1.2 and 1.3, recognised by the first
byte, with the same HTTP and RTSP inside. RTSP then carries media only interleaved; a
request for UDP gets `461`. With `tls_only`, an unencrypted HTTP request gets `403`, an
unencrypted RTSP connection is closed, and ONVIF and its discovery are off.

The certificate is self-signed, made on the first start and kept. `/identity` answers
`{"salt","iterations":600000,"proof"}` in hexadecimal, or `404` without a password:

    key   = PBKDF2-HMAC-SHA256(user + ":" + password, salt, 600000 rounds, 32 bytes)
    proof = HMAC-SHA256(key, "open-ipcam identity v1\0" + nonce + SHA-256(certificate DER))

The client uses a fresh random nonce, takes the certificate from its own connection,
insists on 600000 rounds and a salt of 16 bytes, and sends the password only if the proof
is right. Then it remembers the certificate and refuses any other.

## Commands and limits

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
