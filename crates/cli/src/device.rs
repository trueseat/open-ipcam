//! Camera controls offered to clients.
use crate::{
    settings::CameraConfig,
    source::{self, Control},
};
use ipcam_core::{Command, Device, State};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU8, Ordering::Relaxed},
};

/// Shared by the control interface and the capture threads.
pub struct Controls {
    camera: CameraConfig,
    pub quality: AtomicU8,
    /// Taken by the thread that owns the H.264 stream.
    pub keyframe: AtomicBool,
    available: Mutex<Vec<Control>>,
}

impl Controls {
    pub fn new(camera: CameraConfig) -> Self {
        Self { quality: camera.quality.into(), keyframe: false.into(), available: Mutex::default(), camera }
    }

    fn has(&self, c: Control) -> bool {
        self.available.lock().unwrap_or_else(|e| e.into_inner()).contains(&c)
    }

    /// Called whenever the camera opens: declares what it can do the first
    /// time, and restores the chosen values after it was unplugged.
    pub fn camera_opened(&self, state: &State, encodes_jpeg: bool) {
        if encodes_jpeg && state.get("quality").is_none() {
            state.declare("quality", &self.quality.load(Relaxed).to_string(), &[]);
        }
        for (control, current) in source::controls(&self.camera) {
            let key = key(control);
            if let Some(value) = state.get(key) {
                let value = value.parse().unwrap_or(i32::from(value == "on"));
                if value != current
                    && let Err(e) = source::set_control(&self.camera, control, value)
                {
                    tracing::warn!("cannot restore {key}: {e}");
                }
                continue;
            }
            match control {
                Control::Zoom => state.declare(key, &current.to_string(), &[]),
                Control::Autofocus => state.declare_switch(key, current != 0),
            }
            self.available.lock().unwrap_or_else(|e| e.into_inner()).push(control);
        }
    }

    fn set(&self, control: Control, value: i32) -> Result<(), String> {
        if !self.has(control) {
            return Err(format!("this camera has no {} control", key(control)));
        }
        source::set_control(&self.camera, control, value).map_err(|e| e.to_string())
    }
}

fn key(c: Control) -> &'static str {
    match c {
        Control::Zoom => "zoom",
        Control::Autofocus => "focus",
    }
}

impl Device for Controls {
    fn command(&self, cmd: &Command) -> Result<(), String> {
        match cmd {
            Command::RequestKeyframe => self.keyframe.store(true, Relaxed),
            Command::Zoom(z) => {
                self.set(Control::Zoom, i32::try_from(*z).map_err(|_| "zoom is too large")?)?
            }
            Command::Focus(on) => self.set(Control::Autofocus, (*on).into())?,
            Command::Torch(_) => return Err("this camera has no torch".into()),
            Command::Setting { key, value } => match key.as_str() {
                "quality" => match value.parse() {
                    Ok(q @ 1..=100) => self.quality.store(q, Relaxed),
                    _ => return Err("quality must be 1 to 100".into()),
                },
                // Handled by the core; nothing to do in the camera.
                "motion_detect" | "motion_limit" => {}
                _ => return Err(format!("this camera has no setting {key}")),
            },
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_controls_are_accepted() {
        let c = Controls::new(CameraConfig { device: "test".into(), ..Default::default() });
        let state = State::default();
        c.camera_opened(&state, true);
        assert_eq!(state.values().into_keys().collect::<Vec<_>>(), ["quality"]);
        let set =
            |key: &str, value: &str| c.command(&Command::Setting { key: key.into(), value: value.into() });
        assert!(set("quality", "50").is_ok());
        assert_eq!(c.quality.load(Relaxed), 50);
        assert!(set("quality", "0").is_err() && set("night_vision", "on").is_err());
        assert!(c.command(&Command::Torch(true)).is_err());
        assert!(c.command(&Command::Zoom(200)).is_err());
        assert!(c.command(&Command::RequestKeyframe).is_ok() && c.keyframe.load(Relaxed));
    }
}
