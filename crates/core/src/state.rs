//! Settings, sensors and the control interface to the camera hardware.
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Torch(bool),
    Focus(bool),
    /// 100 = no zoom.
    Zoom(u32),
    /// Any other key declared with [`State::declare`].
    Setting {
        key: String,
        value: String,
    },
    RequestKeyframe,
}

/// Implemented by the front end. Must return quickly; may be called from any thread.
pub trait Device: Send + Sync + 'static {
    /// `Err` carries a message for the user. State changes only after `Ok`.
    fn command(&self, cmd: &Command) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sensor {
    pub unit: String,
    pub value: f64,
    pub unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Setting {
    value: String,
    /// Allowed values; empty = a whole number.
    avail: Vec<String>,
}

#[derive(Default)]
pub struct State {
    settings: Mutex<BTreeMap<String, Setting>>,
    sensors: Mutex<BTreeMap<String, Sensor>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    /// A setting exists only if declared; Home Assistant shows a switch for each
    /// known key, so declare only what the hardware has. Booleans use "on"/"off".
    pub fn declare(&self, key: &str, value: &str, avail: &[&str]) {
        lock(&self.settings).insert(
            key.into(),
            Setting { value: value.into(), avail: avail.iter().map(|s| s.to_string()).collect() },
        );
    }
    pub fn declare_switch(&self, key: &str, on: bool) {
        self.declare(key, if on { "on" } else { "off" }, &["on", "off"]);
    }
    pub fn get(&self, key: &str) -> Option<String> {
        lock(&self.settings).get(key).map(|s| s.value.clone())
    }
    pub fn is_on(&self, key: &str) -> bool {
        self.get(key).as_deref() == Some("on")
    }
    /// Checks that the key is declared and the value allowed.
    pub fn check(&self, key: &str, value: &str) -> Result<(), String> {
        let g = lock(&self.settings);
        let s = g.get(key).ok_or_else(|| format!("unknown setting {key}"))?;
        let ok = if s.avail.is_empty() {
            value.parse::<i64>().is_ok()
        } else {
            s.avail.iter().any(|a| a == value)
        };
        if ok { Ok(()) } else { Err(format!("value not allowed for {key}")) }
    }
    pub fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.check(key, value)?;
        if let Some(s) = lock(&self.settings).get_mut(key) {
            s.value = value.into();
        }
        Ok(())
    }
    pub fn values(&self) -> BTreeMap<String, String> {
        lock(&self.settings).iter().map(|(k, s)| (k.clone(), s.value.clone())).collect()
    }
    pub fn avail(&self) -> BTreeMap<String, Vec<String>> {
        lock(&self.settings)
            .iter()
            .filter(|(_, s)| !s.avail.is_empty())
            .map(|(k, s)| (k.clone(), s.avail.clone()))
            .collect()
    }
    /// Names Home Assistant knows: battery_level, battery_temp, battery_voltage,
    /// light, motion, motion_active, pressure, proximity, sound.
    pub fn set_sensor(&self, name: &str, unit: &str, value: f64) {
        let unix_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        lock(&self.sensors).insert(name.into(), Sensor { unit: unit.into(), value, unix_ms });
    }
    pub fn sensors(&self) -> BTreeMap<String, Sensor> {
        lock(&self.sensors).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_checked() {
        let s = State::default();
        s.declare_switch("torch", false);
        s.declare("quality", "80", &[]);
        assert!(s.set("torch", "on").is_ok() && s.is_on("torch"));
        assert!(s.set("torch", "maybe").is_err());
        assert!(s.set("quality", "x").is_err());
        assert!(s.set("nope", "on").is_err());
    }
}
