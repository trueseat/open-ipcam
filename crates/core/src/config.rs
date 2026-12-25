//! Start-up configuration, shared by all front ends.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub name: String,
    /// Address to listen on; HTTP and RTSP share this one port.
    pub bind: String,
    pub port: u16,
    /// Empty user and password together disable authentication.
    pub username: String,
    pub password: String,
    /// Without a password, HTTP is served only under IP addresses and local names,
    /// because a web site could point its own name at the camera. Names listed here
    /// are accepted as well.
    pub allowed_hosts: Vec<String>,
    /// Where recordings go; `None` disables recording.
    pub recordings_dir: Option<PathBuf>,
    /// Oldest recordings are deleted above this total size; 0 = no limit.
    pub recordings_max_mb: u32,
    /// Record automatically while motion is active.
    pub record_on_motion: bool,
    pub max_clients: usize,
    /// ONVIF services under `/onvif/` on the same port, and discovery on UDP 3702.
    pub onvif: bool,
    /// Stable device identity (a UUID); front ends generate it once and keep it.
    pub device_id: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: "open-ipcam".into(),
            bind: "0.0.0.0".into(),
            port: 8080,
            username: String::new(),
            password: String::new(),
            allowed_hosts: Vec::new(),
            recordings_dir: None,
            recordings_max_mb: 2048,
            record_on_motion: false,
            max_clients: 32,
            onvif: true,
            device_id: String::new(),
        }
    }
}

impl Config {
    pub fn auth_enabled(&self) -> bool {
        !(self.username.is_empty() && self.password.is_empty())
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.auth_enabled() && (self.username.is_empty() || self.password.is_empty()) {
            return Err("set both a username and a password, or neither".into());
        }
        if self.username.contains(':') {
            return Err("the username must not contain ':'".into());
        }
        let is_name = |h: &String| {
            !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        };
        if let Some(bad) = self.allowed_hosts.iter().find(|h| !is_name(h)) {
            return Err(format!("allowed_hosts needs plain host names, without port or path: {bad:?}"));
        }
        if self.max_clients == 0 {
            return Err("max_clients must be at least 1".into());
        }
        Ok(())
    }
}
