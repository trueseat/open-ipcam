//! Recording to disk.
use crate::{Config, Hub, State};
use std::{path::PathBuf, sync::Arc};

#[derive(Debug, Clone, serde::Serialize)]
pub struct Recording {
    pub name: String,
    pub bytes: u64,
    pub modified_unix: u64,
}

pub struct Recorder {}

impl Recorder {
    /// Must be called inside a tokio runtime. Declares `video_recording` when enabled.
    pub fn new(_config: &Config, _hub: Arc<Hub>, _state: Arc<State>) -> Arc<Self> {
        todo!()
    }
    /// Starting twice is not an error.
    pub fn start(&self, _tag: Option<&str>) -> Result<(), String> {
        todo!()
    }
    /// Finishes the file. Stopping when idle is not an error.
    pub fn stop(&self) -> Result<(), String> {
        todo!()
    }
    pub fn is_recording(&self) -> bool {
        todo!()
    }
    pub fn list(&self) -> Vec<Recording> {
        todo!()
    }
    /// Path of a finished recording; `None` for unknown or unsafe names.
    pub fn path(&self, _name: &str) -> Option<PathBuf> {
        todo!()
    }
    pub fn delete(&self, _name: &str) -> Result<(), String> {
        todo!()
    }
}
