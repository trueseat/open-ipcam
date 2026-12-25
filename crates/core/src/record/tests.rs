//! Recordings of real H.264 and AAC, checked with ffprobe and ffmpeg. Tests that
//! need these tools pass without doing anything where they are not installed.
use super::*;
use crate::video::{jpeg_size, split_annexb};
use bytes::Bytes;
use std::path::Path;
use std::process::{Command, Stdio};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ipcam-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(tool: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = match Command::new(tool).args(args).stdin(Stdio::null()).output() {
        Ok(out) => out,
        Err(_) => {
            eprintln!("skipped: {tool} is not installed");
            return None;
        }
    };
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{tool} {args:?}: {err}");
    // PCM in AVI does not say which speaker one channel is for; that is normal.
    let complaints = err.lines().filter(|l| !l.trim().is_empty() && !l.contains("Guessed Channel Layout"));
    assert_eq!(complaints.count(), 0, "{tool} {args:?} complained: {err}");
    Some(out.stdout)
}

const FORMAT: AudioFormat = AudioFormat { sample_rate: 44100, channels: 1 };
const FPS: u64 = 25;

fn h264(size: &str, seconds: u64) -> Option<(H264Params, Vec<H264Frame>)> {
    let src = format!("testsrc2=size={size}:rate={FPS}:duration={seconds}");
    let mut args = vec!["-v", "error", "-f", "lavfi", "-i", &src, "-pix_fmt", "yuv420p", "-c:v", "libx264"];
    args.extend(["-bf", "0", "-g", "25", "-x264-params", "slices=1:aud=1", "-f", "h264", "-"]);
    let data = run("ffmpeg", &args)?;
    let (w, h) = size.split_once('x').unwrap();
    let mut p = H264Params {
        sps: Bytes::new(),
        pps: Bytes::new(),
        width: w.parse().unwrap(),
        height: h.parse().unwrap(),
    };
    let mut frames = Vec::new();
    for n in split_annexb(&data) {
        match n[0] & 31 {
            7 => p.sps = Bytes::copy_from_slice(n),
            8 => p.pps = Bytes::copy_from_slice(n),
            t @ (1 | 5) => {
                let pts_us = frames.len() as u64 * 1_000_000 / FPS;
                frames.push(H264Frame { nals: vec![Bytes::copy_from_slice(n)], keyframe: t == 5, pts_us });
            }
            _ => {}
        }
    }
    assert_eq!(frames.len() as u64, FPS * seconds);
    Some((p, frames))
}

fn aac(seconds: u64) -> Option<Vec<AacFrame>> {
    let src = format!("sine=frequency=440:sample_rate=44100:duration={seconds}");
    let data = run("ffmpeg", &["-v", "error", "-f", "lavfi", "-i", &src, "-c:a", "aac", "-f", "adts", "-"])?;
    let (mut frames, mut at) = (Vec::new(), 0);
    while at + 7 <= data.len() {
        let len = usize::from(data[at + 3] & 3) << 11
            | usize::from(data[at + 4]) << 3
            | usize::from(data[at + 5]) >> 5;
        let pts_us = frames.len() as u64 * 1024 * 1_000_000 / 44100;
        frames.push(AacFrame { data: Bytes::copy_from_slice(&data[at + 7..at + len]), pts_us });
        at += len;
    }
    Some(frames)
}

fn jpegs(count: u64, fps: u64) -> Option<Vec<JpegFrame>> {
    let src = format!("testsrc2=size=320x240:rate={fps}");
    let n = count.to_string();
    let args = ["-v", "error", "-f", "lavfi", "-i", &src, "-frames:v", &n, "-pix_fmt", "yuvj420p"];
    let data = run("ffmpeg", &[&args[..], &["-c:v", "mjpeg", "-f", "mjpeg", "-"]].concat())?;
    let mut starts: Vec<usize> =
        data.windows(3).enumerate().filter(|(_, w)| w == &[0xff, 0xd8, 0xff]).map(|(i, _)| i).collect();
    assert_eq!(starts.len() as u64, count);
    starts.push(data.len());
    let frame = |(i, s): (usize, &[usize])| {
        let data = Bytes::copy_from_slice(&data[s[0]..s[1]]);
        assert_eq!(jpeg_size(&data), Some((320, 240)));
        JpegFrame { data, width: 320, height: 240, pts_us: i as u64 * 1_000_000 / fps }
    };
    Some(starts.windows(2).enumerate().map(frame).collect())
}

/// Decodes everything, failing on any complaint, and returns what ffprobe says
/// about each stream: codec, frames, start and end in seconds.
fn probe(path: &Path) -> Vec<(String, u64, f64, f64)> {
    let p = path.to_str().unwrap();
    run("ffmpeg", &["-v", "warning", "-xerror", "-i", p, "-fps_mode", "passthrough", "-f", "null", "-"]);
    let args =
        ["-v", "error", "-show_entries", "stream=codec_name:packet=stream_index,pts_time,duration_time"];
    let json = run("ffprobe", &[&args[..], &["-of", "json", p]].concat()).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&json).unwrap();
    let packets = v["packets"].as_array().unwrap();
    let num = |p: &serde_json::Value, k: &str| p[k].as_str().map_or(0.0, |s| s.parse::<f64>().unwrap());
    let streams = v["streams"].as_array().unwrap();
    (0..streams.len())
        .map(|i| {
            let own: Vec<_> = packets.iter().filter(|p| p["stream_index"] == i).collect();
            let last = own.last().unwrap();
            let end = num(last, "pts_time") + num(last, "duration_time");
            (
                streams[i]["codec_name"].as_str().unwrap().into(),
                own.len() as u64,
                num(own[0], "pts_time"),
                end,
            )
        })
        .collect()
}

fn duration(path: &Path) -> f64 {
    let args = ["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", path.to_str().unwrap()];
    String::from_utf8(run("ffprobe", &args).unwrap()).unwrap().trim().parse().unwrap()
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.12
}

/// Video and audio messages in time order.
fn mix(p: &H264Params, video: Vec<H264Frame>, audio: Vec<AacFrame>) -> Vec<Msg> {
    let format = (!audio.is_empty()).then_some(FORMAT);
    let v = video.into_iter().map(|f| {
        let params = f.keyframe.then(|| p.clone());
        (f.pts_us, Msg::H264(Arc::new(f), params, format))
    });
    let mut all: Vec<_> = v.chain(audio.into_iter().map(|a| (a.pts_us, Msg::Aac(Arc::new(a))))).collect();
    all.sort_by_key(|m| m.0);
    all.into_iter().map(|m| m.1).collect()
}

fn write(dir: &Path, max: u64, msgs: impl IntoIterator<Item = Msg>) -> io::Result<()> {
    let mut w = Writer::new(dir.into(), max, None);
    let result = msgs.into_iter().try_for_each(|m| w.handle(m));
    result.and(w.close())
}

/// Leaves the unfinished file behind, as a killed process would.
fn crash(dir: &Path, msgs: Vec<Msg>) -> PathBuf {
    let mut w = Writer::new(dir.into(), u64::MAX, None);
    msgs.into_iter().for_each(|m| w.handle(m).unwrap());
    drop(w);
    assert!(files::list(dir).is_empty());
    files::leftovers(dir).pop().unwrap()
}

fn only(dir: &Path) -> PathBuf {
    let all = files::list(dir);
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(files::leftovers(dir).is_empty());
    dir.join(&all[0].name)
}

#[test]
fn mp4_with_and_without_sound() {
    let (Some((p, video)), Some(audio)) = (h264("320x240", 5), aac(5)) else { return };
    let d = TempDir::new("mp4");
    write(&d.0, u64::MAX, mix(&p, video.clone(), audio)).unwrap();
    let file = only(&d.0);
    let s = probe(&file);
    assert_eq!((s[0].0.as_str(), s[0].1, s[1].0.as_str()), ("h264", 125, "aac"));
    assert!(s[1].1 > 210);
    assert!(near(s[0].2, 0.0) && near(s[0].3, 5.0) && near(s[1].3, 5.0), "{s:?}");
    assert!(near(duration(&file), 5.0));
    // Seeking lands on the wanted picture.
    let args = ["-v", "error", "-ss", "3", "-i", file.to_str().unwrap(), "-frames:v", "1"];
    let raw = run("ffmpeg", &[&args[..], &["-f", "rawvideo", "-pix_fmt", "gray", "-"]].concat()).unwrap();
    assert_eq!(raw.len(), 320 * 240);

    // An announced microphone that stays silent must not leave an empty track.
    let d = TempDir::new("mp4-mute");
    let mute = mix(&p, video, Vec::new()).into_iter().map(|m| match m {
        Msg::H264(f, p, _) => Msg::H264(f, p, Some(FORMAT)),
        m => m,
    });
    write(&d.0, u64::MAX, mute).unwrap();
    let s = probe(&only(&d.0));
    assert_eq!((s.len(), s[0].1), (1, 125));
}

#[test]
fn mp4_keeps_uneven_timing_and_late_sound() {
    let (Some((p, mut video)), Some(mut audio)) = (h264("320x240", 6), aac(6)) else { return };
    // The clock does not start at zero, a second of pictures is slow, and the
    // microphone comes late, pauses and drifts.
    for (i, f) in video.iter_mut().enumerate() {
        f.pts_us += 7_000_000 + if i > 50 { 2_000_000 } else { 0 };
    }
    for a in &mut audio {
        a.pts_us = a.pts_us * 1001 / 1000 + 8_500_000;
    }
    audio.drain(60..100);
    let d = TempDir::new("mp4-uneven");
    write(&d.0, u64::MAX, mix(&p, video, audio)).unwrap();
    let s = probe(&only(&d.0));
    assert_eq!(s[0].1, 150);
    assert!(near(s[0].2, 0.0) && near(s[0].3, 8.0), "{s:?}");
    assert!(near(s[1].2, 1.5) && near(s[1].3, 7.5), "{s:?}");
}

#[test]
fn starts_on_a_keyframe_and_skips_after_loss() {
    let Some((p, video)) = h264("320x240", 4) else { return };
    let d = TempDir::new("keyframe");
    let mut msgs = mix(&p, video[10..].to_vec(), Vec::new());
    // 90 frames from number 10; lose some after 40, so 50..75 cannot be decoded.
    msgs[40] = Msg::Gap;
    write(&d.0, u64::MAX, msgs).unwrap();
    let s = probe(&only(&d.0));
    assert_eq!(s[0].1, 25 + 25, "{s:?}");
    assert!(near(s[0].3, 3.0));
}

#[test]
fn new_size_starts_a_new_file() {
    let (Some((p1, v1)), Some((p2, mut v2))) = (h264("320x240", 2), h264("640x360", 2)) else { return };
    v2.iter_mut().for_each(|f| f.pts_us += 2_000_000);
    let d = TempDir::new("split");
    let mut msgs = mix(&p1, v1.clone(), Vec::new());
    msgs.extend(mix(&p2, v2, Vec::new()));
    // The source restarts and its clock begins again.
    msgs.extend(mix(&p1, v1, Vec::new()));
    write(&d.0, u64::MAX, msgs).unwrap();
    let all = files::list(&d.0);
    assert_eq!(all.len(), 3);
    for r in all {
        assert_eq!(probe(&d.0.join(r.name))[0].1, 50);
    }
}

#[test]
fn long_recordings_split_and_the_oldest_go() {
    let Some((p, video)) = h264("320x240", 1) else { return };
    let d = TempDir::new("long");
    let foreign = d.0.join("holiday.mp4");
    std::fs::write(&foreign, vec![0; 3 << 20]).unwrap();
    // 21 minutes at one picture a second.
    let msgs = (0..21 * 60).map(|i| {
        let f = H264Frame { pts_us: i * 1_000_000, ..video[0].clone() };
        Msg::H264(Arc::new(f), Some(p.clone()), None)
    });
    write(&d.0, u64::MAX, msgs).unwrap();
    let all = files::list(&d.0);
    assert_eq!(all.len(), 3);
    assert!(all.iter().any(|r| near(duration(&d.0.join(&r.name)), 600.0)));

    // With a small limit files get shorter and old ones are deleted meanwhile.
    let max = 1 << 20;
    let big = H264Frame { nals: vec![Bytes::from(vec![0x65; 50_000])], ..video[0].clone() };
    for i in 0..200 {
        let f = H264Frame { pts_us: i * 1_000_000, ..big.clone() };
        write(&d.0, max, [Msg::H264(Arc::new(f), Some(p.clone()), None)]).unwrap();
    }
    let total: u64 = files::list(&d.0).iter().map(|r| r.bytes).sum();
    assert!(total <= max && total > max / 2, "{total}");
    let msgs = (0..200).map(|i| {
        let f = H264Frame { pts_us: i * 1_000_000, ..big.clone() };
        Msg::H264(Arc::new(f), Some(p.clone()), None)
    });
    write(&d.0, max, msgs).unwrap();
    let all = files::list(&d.0);
    assert!(all.len() > 2 && all.iter().map(|r| r.bytes).sum::<u64>() <= max, "{all:?}");
    assert!(foreign.exists(), "files of others are never deleted");
}

#[test]
fn crashed_files_are_recovered() {
    let (Some((p, video)), Some(audio), Some(pics)) = (h264("320x240", 5), aac(5), jpegs(40, 10)) else {
        return;
    };
    let d = TempDir::new("crash-mp4");
    let part = crash(&d.0, mix(&p, video, audio));
    let whole = std::fs::read(&part).unwrap();
    // Cut at many places, including inside the header.
    for cut in (0..16).map(|i| whole.len() * i / 16).chain([10, 300, whole.len()]) {
        std::fs::write(&part, &whole[..cut]).unwrap();
        files::recover(part.clone());
        assert!(files::leftovers(&d.0).is_empty(), "cut at {cut}");
        for r in files::list(&d.0) {
            let s = probe(&d.0.join(&r.name));
            assert!(s[0].1 >= 25);
            std::fs::remove_file(d.0.join(&r.name)).unwrap();
        }
    }
    std::fs::write(&part, &whole).unwrap();
    files::recover(part);
    assert!(probe(&only(&d.0))[0].1 >= 100);

    let d = TempDir::new("crash-avi");
    let part = crash(&d.0, pics.into_iter().map(|f| Msg::Jpeg(Arc::new(f), None)).collect());
    let whole = std::fs::read(&part).unwrap();
    std::fs::write(&part, &whole[..whole.len() - 99]).unwrap();
    files::recover(part.clone());
    let file = only(&d.0);
    assert_eq!(probe(&file)[0].1, 39);
    std::fs::remove_file(file).unwrap();
    for cut in [0, 5, 23, 24, 100, 220, 400] {
        std::fs::write(&part, &whole[..cut]).unwrap();
        files::recover(part.clone());
        assert!(files::list(&d.0).is_empty() && files::leftovers(&d.0).is_empty());
    }
}

#[test]
fn avi_with_sound_and_uneven_pictures() {
    let Some(mut pics) = jpegs(60, 10) else { return };
    // Two seconds without pictures; sound with a one second hole.
    pics.iter_mut().skip(30).for_each(|f| f.pts_us += 2_000_000);
    let mut msgs: Vec<_> =
        pics.into_iter().map(|f| (f.pts_us, Msg::Jpeg(Arc::new(f), Some(FORMAT)))).collect();
    for i in (0..80).filter(|i| !(40..50).contains(i)) {
        let pts_us = i * 100_000;
        msgs.push((pts_us, Msg::Pcm(Arc::new(PcmChunk { data: vec![1; 8820].into(), pts_us }))));
    }
    msgs.sort_by_key(|m| m.0);
    let d = TempDir::new("avi");
    write(&d.0, u64::MAX, msgs.into_iter().map(|m| m.1)).unwrap();
    let file = only(&d.0);
    assert_eq!(file.extension().unwrap(), "avi");
    let s = probe(&file);
    assert_eq!((s[0].0.as_str(), s[1].0.as_str()), ("mjpeg", "pcm_s16le"));
    assert!(near(s[0].3, 8.0) && near(s[1].3, 8.0), "{s:?}");
    assert!(near(duration(&file), 8.0));
}

#[test]
fn full_disk_keeps_what_was_written() {
    let Some((p, video)) = h264("640x360", 5) else { return };
    let d = TempDir::new("full");
    let dir = d.0.to_str().unwrap();
    let mounted = Command::new("mount").args(["-t", "tmpfs", "-o", "size=400k", "tmpfs", dir]).output();
    if !mounted.is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: cannot mount a small file system");
        return;
    }
    let result = std::panic::catch_unwind(|| {
        let e = write(&d.0, u64::MAX, mix(&p, video, Vec::new())).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::StorageFull);
        assert!(probe(&only(&d.0))[0].1 >= 25);
    });
    Command::new("umount").arg(dir).status().unwrap();
    result.unwrap();
}

struct Rig {
    hub: Arc<Hub>,
    state: Arc<State>,
    rec: Arc<Recorder>,
    dir: TempDir,
}

fn rig(name: &str, on_motion: bool) -> Rig {
    let (hub, state, dir) = (Arc::new(Hub::new()), Arc::new(State::default()), TempDir::new(name));
    let config =
        Config { recordings_dir: Some(dir.0.clone()), record_on_motion: on_motion, ..Config::default() };
    let rec = Recorder::new(&config, hub.clone(), state.clone());
    Rig { hub, state, rec, dir }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..1500 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out: {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn records_from_the_hub_only_while_asked() {
    let Some((p, video)) = h264("320x240", 3) else { return };
    let r = rig("hub", false);
    assert_eq!(r.state.get(SWITCH).as_deref(), Some("off"));
    assert_eq!(*r.hub.demand().borrow(), crate::Demand::default());
    r.hub.set_h264_params(p);
    r.rec.start(Some("front/door")).unwrap();
    r.rec.start(None).unwrap();
    assert!(r.rec.is_recording() && r.state.is_on(SWITCH));
    until("demand", || r.hub.demand().borrow().h264 == 1).await;
    for f in video {
        r.hub.push_h264(f);
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    until("queue", || !files::leftovers(&r.dir.0).is_empty()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    r.rec.stop().unwrap();
    r.rec.stop().unwrap();
    assert!(!r.rec.is_recording() && !r.state.is_on(SWITCH));
    until("file", || r.rec.list().len() == 1).await;
    assert_eq!(*r.hub.demand().borrow(), crate::Demand::default());
    let name = r.rec.list()[0].name.clone();
    assert!(name.ends_with("Z_front_door.mp4"), "{name}");
    assert_eq!(probe(&r.rec.path(&name).unwrap())[0].1, 75);
    for bad in ["", "..", "../x.mp4", "/etc/passwd", "ipcam_20260101T000000Z.mp4"] {
        assert!(r.rec.path(bad).is_none() && r.rec.delete(bad).is_err());
    }
    r.rec.delete(&name).unwrap();
    assert!(r.rec.list().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn falls_back_to_motion_jpeg() {
    let Some(pics) = jpegs(20, 10) else { return };
    let r = rig("fallback", false);
    r.rec.start(None).unwrap();
    until("fallback", || r.hub.demand().borrow().jpeg == 1).await;
    assert_eq!(r.hub.demand().borrow().h264, 0);
    for f in pics {
        r.hub.push_jpeg(f);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    r.rec.stop().unwrap();
    until("file", || r.rec.list().len() == 1).await;
    let name = r.rec.list()[0].name.clone();
    assert_eq!(probe(&r.rec.path(&name).unwrap())[0].0, "mjpeg");
    // The next recording does not wait again.
    r.rec.start(None).unwrap();
    let t = Instant::now();
    until("jpeg", || r.hub.demand().borrow().jpeg == 1).await;
    assert!(t.elapsed() < Duration::from_secs(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn motion_starts_and_stops_but_yields_to_the_user() {
    let r = rig("motion", true);
    let motion = |on: bool| r.state.set_sensor("motion_active", "", f64::from(u8::from(on)));
    let settle = || tokio::time::sleep(MOTION_POLL * 3);
    motion(true);
    until("start", || r.rec.is_recording()).await;
    motion(false);
    until("stop", || !r.rec.is_recording()).await;

    // A manual start during motion outlasts it.
    motion(true);
    until("start", || r.rec.is_recording()).await;
    r.rec.start(None).unwrap();
    motion(false);
    settle().await;
    assert!(r.rec.is_recording());
    // Motion during a manual recording does not end it either.
    motion(true);
    settle().await;
    motion(false);
    settle().await;
    assert!(r.rec.is_recording());

    // A manual stop lasts until the next motion.
    motion(true);
    settle().await;
    r.rec.stop().unwrap();
    settle().await;
    assert!(!r.rec.is_recording());
    motion(false);
    settle().await;
    motion(true);
    until("start", || r.rec.is_recording()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unusable_directory_turns_the_switch_off() {
    let Some((p, video)) = h264("320x240", 1) else { return };
    let r = rig("unusable", false);
    std::fs::remove_dir_all(&r.dir.0).unwrap();
    std::fs::write(&r.dir.0, "a file").unwrap();
    r.hub.set_h264_params(p);
    r.rec.start(None).unwrap();
    until("demand", || r.hub.demand().borrow().h264 == 1).await;
    video.into_iter().for_each(|f| r.hub.push_h264(f));
    until("failure", || !r.rec.is_recording()).await;
    assert!(!r.state.is_on(SWITCH));
    std::fs::remove_file(&r.dir.0).unwrap();
}

#[tokio::test]
async fn disabled_without_a_directory() {
    let state = Arc::new(State::default());
    let rec = Recorder::new(&Config::default(), Arc::new(Hub::new()), state.clone());
    assert!(rec.start(None).is_err() && rec.stop().is_ok() && rec.list().is_empty());
    assert!(!rec.is_recording() && state.get(SWITCH).is_none());
}
