//! The configuration file: the core settings at the top level plus `[camera]`.
use ipcam_core::Config;
use serde::Deserialize;
use std::{
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PixelFormat {
    Auto,
    Mjpeg,
    Yuyv,
    Nv12,
}

/// Written as true (`Auto`), false (`Off`) or a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Switch")]
pub enum H264Mode {
    /// The camera's own encoder on a separate video node, else software, else
    /// the camera's encoder on the same node.
    Auto,
    Camera,
    Software,
    Off,
}

#[derive(Deserialize)]
#[serde(untagged, expecting = "h264 must be true, false, \"camera\" or \"software\"")]
enum Switch {
    On(bool),
    Named(String),
}

impl TryFrom<Switch> for H264Mode {
    type Error = &'static str;
    fn try_from(s: Switch) -> Result<Self, Self::Error> {
        Ok(match s {
            Switch::On(true) => Self::Auto,
            Switch::On(false) => Self::Off,
            Switch::Named(n) => match n.as_str() {
                "auto" => Self::Auto,
                "camera" => Self::Camera,
                "software" => Self::Software,
                "off" => Self::Off,
                _ => return Err("h264 must be true, false, \"camera\" or \"software\""),
            },
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CameraConfig {
    /// `auto`, `test`, a device path (Linux) or an index (Windows, macOS).
    pub device: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// JPEG quality where this program does the encoding.
    pub quality: u8,
    /// Clockwise degrees.
    pub rotation: u32,
    pub format: PixelFormat,
    pub h264: H264Mode,
    /// H.264 bit rate; 0 picks one from the picture size.
    pub bitrate_kbps: u32,
    pub audio: bool,
    /// Start with motion detection on, which keeps the camera running.
    pub motion_detect: bool,
}

impl Default for CameraConfig {
    fn default() -> Self {
        Self {
            device: "auto".into(),
            width: 1280,
            height: 720,
            fps: 15,
            quality: 80,
            rotation: 0,
            format: PixelFormat::Auto,
            h264: H264Mode::Auto,
            bitrate_kbps: 0,
            audio: true,
            motion_detect: true,
        }
    }
}

impl CameraConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(16..=7680).contains(&self.width) || !(16..=4320).contains(&self.height) {
            return Err("camera width and height must be between 16x16 and 7680x4320".into());
        }
        if !(1..=120).contains(&self.fps) {
            return Err("camera fps must be 1 to 120".into());
        }
        if !(1..=100).contains(&self.quality) {
            return Err("camera quality must be 1 to 100".into());
        }
        if !matches!(self.rotation, 0 | 90 | 180 | 270) {
            return Err("camera rotation must be 0, 90, 180 or 270".into());
        }
        if self.bitrate_kbps > 100_000 {
            return Err("camera bitrate_kbps must be at most 100000".into());
        }
        if self.h264 == H264Mode::Software && !cfg!(feature = "h264") {
            return Err("this build has no software H.264 encoder; set h264 to true or false".into());
        }
        if self.h264 == H264Mode::Camera && self.rotation != 0 {
            return Err("the camera's own H.264 stream cannot be rotated".into());
        }
        if self.rotation != 0 && self.format == PixelFormat::Mjpeg && !cfg!(feature = "decode") {
            return Err("this build cannot rotate MJPEG; set format to \"yuyv\"".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub server: Config,
    pub camera: CameraConfig,
}

impl Settings {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
        let camera = match table.remove("camera") {
            Some(v) => v.try_into().map_err(|e| format!("[camera]: {}", e.message()))?,
            None => CameraConfig::default(),
        };
        let server = table.try_into().map_err(|e| e.message().to_string())?;
        Ok(Self { server, camera })
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn validate(&self) -> Result<(), String> {
        self.server.validate()?;
        self.camera.validate()
    }

    /// Fresh settings with a random password and identity.
    pub fn generate() -> Result<Self, String> {
        let mut s = Self::default();
        s.server.username = "admin".into();
        s.server.password = random_password()?;
        s.server.device_id = random_uuid()?;
        if cfg!(feature = "tls") {
            s.server.tls_dir = data_dir().map(|d| d.join("tls"));
        }
        Ok(s)
    }

    pub fn to_file(&self) -> String {
        let q = |s: &str| toml::Value::String(s.into()).to_string();
        let (s, c) = (&self.server, &self.camera);
        let format = match c.format {
            PixelFormat::Auto => "auto",
            PixelFormat::Mjpeg => "mjpeg",
            PixelFormat::Yuyv => "yuyv",
            PixelFormat::Nv12 => "nv12",
        };
        let h264 = match c.h264 {
            H264Mode::Auto => "true",
            H264Mode::Camera => "\"camera\"",
            H264Mode::Software => "\"software\"",
            H264Mode::Off => "false",
        };
        let recordings = match &s.recordings_dir {
            Some(d) => format!("recordings_dir = {}", q(&d.to_string_lossy())),
            None => "#recordings_dir = \"/var/lib/open-ipcam/recordings\"".into(),
        };
        let tls = match &s.tls_dir {
            Some(d) => format!("tls_dir = {}", q(&d.to_string_lossy())),
            None => "#tls_dir = \"/var/lib/open-ipcam/tls\"".into(),
        };
        format!(
            r#"# open-ipcam configuration. Check it with: open-ipcam check
name = {name}

# HTTP, RTSP and ONVIF share this address and port.
bind = {bind}
port = {port}
max_clients = {max_clients}

# Leave both empty to let anyone on the network watch.
username = {username}
password = {password}
# Without a password, browsers and Home Assistant must use the IP address or a local
# name. List any other host name here, such as allowed_hosts = ["cam.example.com"].

# ONVIF services and discovery (UDP 3702), used by Home Assistant.
onvif = {onvif}
# Identity of this camera; keep it, or Home Assistant sees a new one.
device_id = {device_id}

# Encryption: the directory for the camera's certificate, which it makes itself.
# The Open IPCam integration of Home Assistant checks it with the password.
{tls}
# true refuses everything unencrypted, including ONVIF.
tls_only = {tls_only}

# Without a directory, recording is off.
{recordings}
recordings_max_mb = {max_mb}
record_on_motion = {on_motion}

[camera]
# "auto", "test" (a moving test picture), a path such as "/dev/video0",
# or an index on Windows and macOS. See: open-ipcam list-cameras
device = {device}
width = {width}
height = {height}
fps = {fps}
# JPEG quality, 1 to 100. A camera that delivers JPEG itself decides on its own.
quality = {quality}
# Clockwise: 0, 90, 180 or 270.
rotation = {rotation}
# What to ask the camera for: "auto", "mjpeg", "yuyv" or "nv12".
format = "{format}"
# H.264 video: true, false, or only from "camera" (its own encoder) or "software".
# The software encoder is a separate download, `open-ipcam get-codec`:
# OpenH264 Video Codec provided by Cisco Systems, Inc.
h264 = {h264}
# H.264 bit rate; 0 = choose from the picture size.
bitrate_kbps = {bitrate}
# Microphone; needs a build with the "audio" feature.
audio = {audio}
# Motion detection at start. While it is on, the camera runs all the time.
motion_detect = {motion}
"#,
            name = q(&s.name),
            bind = q(&s.bind),
            port = s.port,
            max_clients = s.max_clients,
            username = q(&s.username),
            password = q(&s.password),
            onvif = s.onvif,
            tls_only = s.tls_only,
            device_id = q(&s.device_id),
            max_mb = s.recordings_max_mb,
            on_motion = s.record_on_motion,
            device = q(&c.device),
            width = c.width,
            height = c.height,
            fps = c.fps,
            quality = c.quality,
            rotation = c.rotation,
            bitrate = c.bitrate_kbps,
            audio = c.audio,
            motion = c.motion_detect,
        )
    }

    /// Writes a new file readable by its owner only; never overwrites.
    pub fn create(&self, path: &Path) -> Result<(), String> {
        let err = |e: std::io::Error| format!("{}: {e}", path.display());
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(err)?;
        }
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(path).map_err(err)?;
        f.write_all(self.to_file().as_bytes()).and_then(|()| f.sync_all()).map_err(err)
    }
}

pub fn default_path() -> PathBuf {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(windows) {
        env("APPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library/Application Support"))
    } else if is_root() {
        Some("/etc".into())
    } else {
        env("XDG_CONFIG_HOME").or_else(|| env("HOME").map(|h| h.join(".config")))
    };
    base.unwrap_or_default().join("open-ipcam").join("config.toml")
}

/// Where downloaded files belong: always an absolute path that only this user,
/// or root for a service, writes to.
#[cfg_attr(any(feature = "source-h264", not(feature = "cisco-h264")), allow(dead_code))]
pub fn data_dir() -> Option<PathBuf> {
    // From systemd's StateDirectory=; the same place that root uses by hand.
    let state = std::env::var_os("STATE_DIRECTORY")
        .and_then(|v| std::env::split_paths(&v).next())
        .filter(|p| cfg!(target_os = "linux") && p.is_absolute());
    if state.is_some() {
        return state;
    }
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = if cfg!(windows) {
        env("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library/Application Support"))
    } else if is_root() {
        Some("/var/lib".into())
    } else {
        env("XDG_DATA_HOME").or_else(|| env("HOME").map(|h| h.join(".local/share")))
    };
    base.map(|b| b.join("open-ipcam"))
}

pub fn is_root() -> bool {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and cannot fail.
    return unsafe { libc::geteuid() } == 0;
    #[cfg(not(unix))]
    false
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut b = [0; N];
    getrandom::fill(&mut b).map_err(|e| format!("no random numbers from the system: {e}"))?;
    Ok(b)
}

/// 16 characters from a 32-letter alphabet without look-alikes: 80 bits.
fn random_password() -> Result<String, String> {
    const LETTERS: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    Ok(random::<16>()?.iter().map(|b| char::from(LETTERS[usize::from(b & 31)])).collect())
}

pub fn random_uuid() -> Result<String, String> {
    let mut b = random::<16>()?;
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_file_round_trips() {
        let mut s = Settings::generate().unwrap();
        s.server.name = "back \"door\" \\ cam".into();
        s.server.recordings_dir = Some("/tmp/x y".into());
        s.camera.device = "/dev/video2".into();
        s.camera.rotation = 90;
        let r = Settings::parse(&s.to_file()).unwrap();
        r.validate().unwrap();
        assert_eq!(serde_eq(&r.server), serde_eq(&s.server));
        assert_eq!(format!("{:?}", r.camera), format!("{:?}", s.camera));
        assert_eq!(r.server.device_id.len(), 36);
        assert_eq!(r.server.password.len(), 16);
    }

    fn serde_eq(c: &Config) -> String {
        format!("{c:?}")
    }

    #[test]
    fn mistakes_are_reported() {
        assert!(Settings::parse("prot = 1").unwrap_err().contains("prot"));
        assert!(Settings::parse("[camera]\nwdith = 1").unwrap_err().contains("wdith"));
        assert!(Settings::parse("[camera]\nrotation = 45").unwrap().validate().is_err());
        assert!(Settings::parse("").unwrap().validate().is_ok());
        assert!(Settings::parse("[camera]\nh264 = 3").unwrap_err().contains("h264 must be"));
        assert!(Settings::parse("[camera]\nh264 = \"x\"").unwrap_err().contains("h264 must be"));
    }

    #[test]
    fn h264_is_a_switch_or_a_name() {
        let h264 = |v: &str| Settings::parse(&format!("[camera]\nh264 = {v}")).unwrap().camera.h264;
        assert_eq!(h264("true"), H264Mode::Auto);
        assert_eq!(h264("false"), H264Mode::Off);
        assert_eq!(h264("\"camera\""), H264Mode::Camera);
        assert_eq!(h264("\"off\""), H264Mode::Off);
    }

    #[cfg(unix)]
    #[test]
    fn created_once_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(random_uuid().unwrap());
        let path = dir.join("sub/config.toml");
        let s = Settings::generate().unwrap();
        s.create(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(s.create(&path).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
