//! Motion detection on the luma plane.
//!
//! The picture is averaged into a coarse grid and compared with a background
//! that slowly follows the scene. Brightness changes of the whole picture (a
//! lamp, auto exposure) are taken out before comparing.
//!
//! Scale of the `motion` sensor: `10 * sqrt(percent of the picture that changed)`,
//! so 1 % gives 10, 4 % gives 20, 25 % gives 50 and everything gives 100. The
//! `motion_limit` setting (1..100, default 10) is on the same scale: motion is
//! active when `motion >= motion_limit`; lower is more sensitive.
use crate::State;
use std::sync::Arc;

const COLS: usize = 40;
const ROWS: usize = 30;
/// Samples per cell and direction.
const SAMPLES: usize = 4;
const INTERVAL_US: u64 = 200_000;
/// `motion_active` stays on this long after the last motion.
const HOLD_US: u64 = 5_000_000;
/// After a longer pause the old background says nothing about motion.
const STALE_US: u64 = 3_000_000;
/// Pictures used to learn the scene before anything may trigger.
const WARM_UP: u32 = 5;
/// Share of the background replaced per picture: a time constant of about 4 s.
const ADAPT: f32 = 0.05;
/// Luma difference that marks a cell as changed; above sensor noise, which the
/// averaging has already reduced.
const CELL_LIMIT: f32 = 10.0;
/// If more than this share changes from one picture to the next, the lighting did.
const SCENE_CHANGE: f32 = 0.7;
const DEFAULT_LIMIT: i64 = 10;

type Grid = Vec<f32>;

pub struct MotionDetector {
    state: Arc<State>,
    size: (u32, u32),
    background: Grid,
    /// Pictures seen since the last reset.
    seen: u32,
    last_us: Option<u64>,
    active_until: Option<u64>,
    /// The sensors hold something other than "no motion".
    dirty: bool,
}

impl MotionDetector {
    /// Declares `motion_detect` and `motion_limit` settings, keeping values that
    /// the front end has restored already.
    pub fn new(state: Arc<State>) -> Self {
        if state.get("motion_detect").is_none() {
            state.declare_switch("motion_detect", true);
        }
        if state.get("motion_limit").is_none() {
            state.declare("motion_limit", &DEFAULT_LIMIT.to_string(), &[]);
        }
        let mut d = Self {
            state,
            size: (0, 0),
            background: Vec::new(),
            seen: 0,
            last_us: None,
            active_until: None,
            dirty: true,
        };
        d.clear();
        d
    }

    /// Forgets the scene and reports no motion.
    fn clear(&mut self) {
        self.seen = 0;
        self.last_us = None;
        self.active_until = None;
        if std::mem::take(&mut self.dirty) {
            self.publish(0.0, false);
        }
    }

    fn publish(&self, amount: f64, active: bool) {
        self.state.set_sensor("motion", "", amount);
        self.state.set_sensor("motion_active", "", f64::from(u8::from(active)));
    }

    /// Cheap enough for every frame; analyses a few per second and updates the
    /// `motion` and `motion_active` sensors. Does nothing while `motion_detect` is off.
    pub fn feed(&mut self, luma: &[u8], width: u32, height: u32, stride: usize, pts_us: u64) {
        if let Some(last) = self.last_us
            && pts_us >= last
            && pts_us - last < INTERVAL_US
        {
            return;
        }
        if !self.state.is_on("motion_detect") {
            self.clear();
            return;
        }
        match self.last_us {
            Some(last) if pts_us < last => self.clear(), // the source restarted
            Some(last) if pts_us - last > STALE_US => self.seen = 0,
            _ => {}
        }
        if self.size != (width, height) {
            self.size = (width, height);
            self.seen = 0;
        }
        self.last_us = Some(pts_us);
        let Some(grid) = sample(luma, width as usize, height as usize, stride) else { return };
        let amount = self.analyse(grid);

        let limit = self.state.get("motion_limit").and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_LIMIT);
        if amount >= limit.clamp(1, 100) as f64 {
            self.active_until = Some(pts_us.saturating_add(HOLD_US));
        } else if self.active_until.is_some_and(|t| pts_us >= t) {
            self.active_until = None;
        }
        self.publish(amount, self.active_until.is_some());
        self.dirty = true;
    }

    /// Updates the background and returns the amount of motion, 0..=100.
    fn analyse(&mut self, now: Grid) -> f64 {
        if self.seen == 0 {
            self.background = now;
            self.seen = 1;
            return 0.0;
        }
        // Light adds an offset and exposure a gain: undo both with a line fitted
        // through medians, which ignore the moving part, or just the offset
        // where the scene is too flat for that or the moving part too large.
        let bg = &self.background;
        let offset = median(now.iter().zip(bg).map(|(n, b)| n - b).collect());
        let shifted: Grid = bg.iter().map(|b| (b + offset).clamp(0.0, 255.0)).collect();
        let slope = slope(bg, &now);
        let base = median(now.iter().zip(bg).map(|(n, b)| n - b * slope).collect());
        let scaled: Grid = bg.iter().map(|b| (b * slope + base).clamp(0.0, 255.0)).collect();
        let miss = |g: &Grid| -> f32 { g.iter().zip(&now).map(|(a, b)| (a - b).abs().min(CELL_LIMIT)).sum() };
        let expected = if miss(&scaled) < miss(&shifted) { scaled } else { shifted };

        let changed = expected.iter().zip(&now).filter(|(e, n)| (*e - *n).abs() > CELL_LIMIT).count();
        let share = changed as f32 / now.len() as f32;
        let learning = self.seen < WARM_UP;
        self.seen = self.seen.saturating_add(1);
        if learning || share > SCENE_CHANGE {
            self.background = now;
            return 0.0;
        }
        self.background = expected.iter().zip(&now).map(|(e, n)| e + (n - e) * ADAPT).collect();
        (f64::from(share) * 100.0).sqrt() * 10.0
    }
}

impl Drop for MotionDetector {
    fn drop(&mut self) {
        self.clear();
    }
}

fn median(mut v: Vec<f32>) -> f32 {
    let mid = v.len() / 2;
    *v.select_nth_unstable_by(mid, f32::total_cmp).1
}

/// Slope of the line from the darkest to the brightest third of the background.
fn slope(bg: &[f32], now: &[f32]) -> f32 {
    let mut order: Vec<usize> = (0..bg.len()).collect();
    order.sort_unstable_by(|&a, &b| bg[a].total_cmp(&bg[b]));
    let third = order.len().div_ceil(3);
    let mid = |of: &[f32], cells: &[usize]| median(cells.iter().map(|&i| of[i]).collect());
    let (dark, bright) = (&order[..third], &order[order.len() - third..]);
    let span = mid(bg, bright) - mid(bg, dark);
    if span < 8.0 { 1.0 } else { ((mid(now, bright) - mid(now, dark)) / span).clamp(0.05, 20.0) }
}

/// Averages the picture into cells. `None` if the buffer does not match its size.
fn sample(luma: &[u8], w: usize, h: usize, stride: usize) -> Option<Grid> {
    let need = h.checked_sub(1)?.checked_mul(stride)?.checked_add(w)?;
    if w == 0 || stride < w || luma.len() < need {
        return None;
    }
    // Small pictures get fewer cells rather than repeated ones.
    let (cols, rows) = (COLS.min(w), ROWS.min(h));
    let (nx, ny) = (cols * SAMPLES, rows * SAMPLES);
    let pos = |i: usize, n: usize, len: usize| ((i as u64 * 2 + 1) * len as u64 / (n as u64 * 2)) as usize;
    let xs: Vec<usize> = (0..nx).map(|i| pos(i, nx, w)).collect();
    let mut sums = vec![0u32; cols * rows];
    for j in 0..ny {
        let line = &luma[pos(j, ny, h) * stride..][..w];
        for (cell, xs) in sums[j / SAMPLES * cols..].iter_mut().zip(xs.chunks_exact(SAMPLES)) {
            *cell += xs.iter().map(|&x| u32::from(line[x])).sum::<u32>();
        }
    }
    Some(sums.into_iter().map(|s| s as f32 / (SAMPLES * SAMPLES) as f32).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    const W: usize = 320;
    const H: usize = 240;

    struct Rig {
        state: Arc<State>,
        det: MotionDetector,
        pts: u64,
        seed: u32,
    }

    impl Rig {
        fn new() -> Self {
            let state = Arc::new(State::default());
            let mut r = Self { det: MotionDetector::new(state.clone()), state, pts: 0, seed: 7 };
            for _ in 0..20 {
                r.show(1.0, 0.0, None);
            }
            r
        }
        /// Feeds 200 ms later a noisy textured scene, lit as told, with an
        /// optional square of the given position and size.
        fn show(&mut self, gain: f32, offset: f32, square: Option<(usize, usize, usize)>) {
            self.pts += 200_000;
            let (stride, mut img) = (W + 8, vec![0u8; (W + 8) * H - 8]);
            for y in 0..H {
                for x in 0..W {
                    self.seed = self.seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    let noise = (self.seed >> 28) as f32 - 7.5;
                    let mut v =
                        40.0 + (x * 100 / W) as f32 + if (x / 32 + y / 32) % 2 == 0 { 30.0 } else { 0.0 };
                    if let Some((sx, sy, s)) = square
                        && (sx..sx + s).contains(&x)
                        && (sy..sy + s).contains(&y)
                    {
                        v = 230.0;
                    }
                    img[y * stride + x] = (v * gain + offset + noise).clamp(0.0, 255.0) as u8;
                }
            }
            self.det.feed(&img, W as u32, H as u32, stride, self.pts);
        }
        fn amount(&self) -> f64 {
            self.state.sensors()["motion"].value
        }
        fn active(&self) -> bool {
            self.state.sensors()["motion_active"].value == 1.0
        }
    }

    #[test]
    fn still_scene_is_quiet_and_motion_holds_five_seconds() {
        let mut r = Rig::new();
        assert_eq!((r.amount(), r.active()), (0.0, false));
        r.show(1.0, 0.0, Some((100, 100, 40)));
        // 40x40 of 320x240 is 2 % of the picture.
        assert!((12.0..18.0).contains(&r.amount()), "{}", r.amount());
        assert!(r.active());
        for i in 1..=24 {
            r.show(1.0, 0.0, None);
            assert!(r.active(), "after {i} pictures");
        }
        for _ in 0..3 {
            r.show(1.0, 0.0, None);
        }
        assert!(!r.active());
    }

    #[test]
    fn limit_is_honoured() {
        let mut r = Rig::new();
        r.state.set("motion_limit", "40").unwrap();
        r.show(1.0, 0.0, Some((100, 100, 40)));
        assert!(r.amount() > 0.0 && !r.active());
        r.state.set("motion_limit", "-5").unwrap();
        for _ in 0..30 {
            r.show(1.0, 0.0, None);
        }
        assert!(!r.active(), "a senseless limit must not mean always active");
    }

    #[test]
    fn lighting_does_not_trigger_but_motion_in_new_light_does() {
        let mut r = Rig::new();
        for (gain, offset) in [(1.4, 0.0), (0.5, 0.0), (1.0, 60.0), (1.0, 0.0), (0.2, 0.0), (1.0, 0.0)] {
            r.show(gain, offset, None);
            assert!(!r.active(), "gain {gain} offset {offset}: {}", r.amount());
        }
        for i in 0..20 {
            r.show(1.0 + i as f32 * 0.03, 0.0, None);
            assert!(!r.active(), "exposure ramp");
        }
        r.show(1.4, 0.0, Some((50, 50, 50)));
        assert!(r.active());
    }

    #[test]
    fn left_object_becomes_background() {
        let mut r = Rig::new();
        for _ in 0..150 {
            r.show(1.0, 0.0, Some((100, 100, 40)));
        }
        assert_eq!((r.amount(), r.active()), (0.0, false));
    }

    #[test]
    fn restarts_do_not_trigger() {
        let mut r = Rig::new();
        r.det.feed(&vec![200; 640 * 480], 640, 480, 640, r.pts + 200_000);
        assert!(!r.active(), "resolution");
        let mut r = Rig::new();
        r.pts += 60_000_000;
        r.show(1.0, 0.0, Some((0, 0, 100)));
        assert!(!r.active(), "pause");
        let mut r = Rig::new();
        r.show(1.0, 0.0, Some((0, 0, 100)));
        assert!(r.active());
        r.pts = 0;
        r.show(1.0, 0.0, Some((0, 0, 100)));
        assert!(!r.active(), "clock restart");
    }

    #[test]
    fn switching_off_clears_the_sensors() {
        let mut r = Rig::new();
        r.show(1.0, 0.0, Some((0, 0, 100)));
        assert!(r.active());
        r.state.set("motion_detect", "off").unwrap();
        r.show(1.0, 0.0, Some((100, 0, 100)));
        assert_eq!((r.amount(), r.active()), (0.0, false));
        r.state.set("motion_detect", "on").unwrap();
        r.show(1.0, 0.0, None);
        assert!(!r.active());
    }

    #[test]
    fn keeps_restored_settings_and_survives_bad_input() {
        let state = Arc::new(State::default());
        state.declare_switch("motion_detect", true);
        state.declare("motion_limit", "33", &[]);
        let mut d = MotionDetector::new(state.clone());
        assert_eq!(state.get("motion_limit").unwrap(), "33");
        let sizes =
            [(0, 0, 0), (10, 10, 5), (10, 0, 10), (u32::MAX, u32::MAX, usize::MAX), (3, 2, 3), (1, 1, 1)];
        for (i, (w, h, s)) in sizes.into_iter().enumerate() {
            d.feed(&[9; 6], w, h, s, i as u64 * 1_000_000);
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_motion() {
        let mut d = MotionDetector::new(Arc::new(State::default()));
        let img = vec![90; 1280 * 720];
        let t = std::time::Instant::now();
        for i in 0..1000 {
            d.feed(&img, 1280, 720, 1280, i * 200_000);
        }
        println!("{:.3} ms per analysed picture", t.elapsed().as_secs_f64());
    }
}
