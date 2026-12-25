//! A moving picture that needs no camera.
use super::{Frame, Info, Source};
use crate::{image::I420, settings::CameraConfig};
use std::{
    io,
    time::{Duration, Instant},
};

/// Colour bars as full-range Y, U, V.
const BARS: [[u8; 3]; 8] = [
    [235, 128, 128],
    [210, 16, 146],
    [170, 166, 16],
    [145, 54, 34],
    [106, 202, 222],
    [81, 90, 240],
    [41, 240, 110],
    [16, 128, 128],
];

pub struct TestSource {
    info: Info,
    background: I420,
    picture: I420,
    start: Instant,
    due: Instant,
}

impl TestSource {
    pub fn new(cfg: &CameraConfig) -> Self {
        let mut background = I420::default();
        let (y, u, v) = background.reset(cfg.width as usize, cfg.height as usize);
        let w = cfg.width as usize & !1;
        for (plane, shift, c) in [(y, 0, 0), (u, 1, 1), (v, 1, 2)] {
            let w = w >> shift;
            for (i, p) in plane.iter_mut().enumerate() {
                *p = BARS[i % w * 8 / w][c];
            }
        }
        let info = Info {
            name: "Test picture".into(),
            format: "I420",
            width: background.width as u32,
            height: background.height as u32,
            fps: cfg.fps as f32,
            jpeg: false,
        };
        let now = Instant::now();
        Self { info, picture: background.clone(), background, start: now, due: now }
    }
}

impl Source for TestSource {
    fn info(&self) -> &Info {
        &self.info
    }
    fn next(&mut self) -> io::Result<Frame<'_>> {
        let step = Duration::from_secs_f32(1.0 / self.info.fps);
        let now = Instant::now();
        self.due = (self.due + step).max(now.checked_sub(step).unwrap_or(now));
        std::thread::sleep(self.due.saturating_duration_since(now));

        self.picture.data.copy_from_slice(&self.background.data);
        let (w, h) = (self.picture.width, self.picture.height);
        let side = (w.min(h) / 4).max(2);
        // One crossing every four seconds, bouncing.
        let phase = self.start.elapsed().as_secs_f32() % 8.0 / 4.0;
        let x = ((w - side) as f32 * if phase > 1.0 { 2.0 - phase } else { phase }) as usize;
        let y = (h - side) / 2;
        for row in self.picture.data[..w * h].chunks_exact_mut(w).skip(y).take(side) {
            row[x..x + side].iter_mut().for_each(|p| *p = 255 - *p);
        }
        Ok(Frame::I420(&self.picture))
    }
}
