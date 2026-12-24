//! Motion detection on the luma plane.
use crate::State;
use std::sync::Arc;

pub struct MotionDetector {}

impl MotionDetector {
    /// Declares `motion_detect` and `motion_limit` settings.
    pub fn new(_state: Arc<State>) -> Self {
        todo!()
    }
    /// Cheap enough for every frame; analyses a few per second and updates the
    /// `motion` and `motion_active` sensors. Does nothing while `motion_detect` is off.
    pub fn feed(&mut self, _luma: &[u8], _width: u32, _height: u32, _stride: usize, _pts_us: u64) {
        todo!()
    }
}
