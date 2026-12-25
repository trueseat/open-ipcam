# Open IPCam in Home Assistant

The **Open IPCam** integration talks to the camera over an encrypted connection and
makes sure that it is the right camera. It needs Open IPCam 0.2.0 or later with a
password, and Home Assistant 2026.1 or later (tested with 2026.10).

## Install

1. Install [HACS](https://hacs.xyz/docs/use/), if you do not have it yet.
2. In HACS, open the menu with the three dots → *Custom repositories*. Enter
   `https://github.com/trueseat/open-ipcam`, choose the type *Integration*, and add it.
3. Search for *Open IPCam* in HACS, download it, and restart Home Assistant.
4. *Settings → Devices & services → Add integration → Open IPCam*. Enter the host, port,
   user name and password that the app shows.
5. When it works, switch on *Encrypted connections only* in the app (*Change settings →
   More options*), or set `tls_only = true` on a PC. Before that, the camera still
   answers unencrypted requests from others. ONVIF and *Android IP Webcam* stop then.

Without HACS, copy `custom_components/open_ipcam` into the `custom_components` folder of
your Home Assistant configuration and restart.

You get the camera (H.264, MJPEG, single pictures), motion, battery and switches such as
front camera, torch and night vision. Sensors for light, motion level and sound level
exist but are disabled, since they change all the time.

## How it is protected

The camera makes its own certificate on the first start. No authority vouches for it, so
the camera proves with the password that the certificate is its own, **before**
Home Assistant sends the password. Home Assistant remembers the certificate and
refuses any other. Someone between the two sees only encrypted data, and with a
certificate of their own they get nothing: no login, and no picture into Home Assistant.

When the certificate changes, Home Assistant stops talking to the camera and asks. That
is expected after reinstalling the app or deleting its data. If you did neither, be
careful. If the old certificate comes back, the camera goes on working by itself.

Limits:

- Anyone in your network can ask the camera for its proof and try passwords against it
  on their own computer, about as slowly as with a good password store. The password that
  the app makes up withstands that; a short one or a word does not.
- Someone in your network can still block the connection.
- Your browser does not know the certificate and warns. Compare the fingerprint it shows
  with the one in the app (or in the log on a PC).

## Good to know

- Home Assistant's video player cannot check such a certificate. The integration
  therefore passes the video on through a port that is open only inside the computer
  running Home Assistant. A separate go2rtc or Frigate on another computer cannot use it.
- If the camera gets another address: *Reconfigure* in the menu of the integration.
