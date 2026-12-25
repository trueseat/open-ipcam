//! Fragmented MP4 (ISO/IEC 14496-12, -14 and -15): H.264 plus optional AAC-LC.
//!
//! Every fragment is complete in itself, so a file cut off by a crash or a full
//! disk plays up to the last whole fragment. [`finish`] cuts off the rest, then
//! adds the duration and a seek table.
use crate::audio::aac_config;
use crate::media::{AacFrame, AudioFormat, H264Frame, H264Params};
use bytes::Bytes;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

const VIDEO_RATE: u64 = 90_000;
const MOVIE_RATE: u32 = 1000;
const AAC_SAMPLES: u64 = 1024;
const FRAGMENT_US: u64 = 1_000_000;
const FRAGMENT_BYTES: usize = 4 << 20;
/// How long the header may wait for the first AAC frame.
const AUDIO_WAIT_US: u64 = 3_000_000;
/// Audio may be this far off the video clock before it is corrected.
const AUDIO_SLACK_MS: u64 = 100;
const SYNC: u32 = 0x0200_0000;
const NON_SYNC: u32 = 0x0101_0000;

struct Sample {
    /// In the track's own time scale, from the start of the file.
    time: u64,
    size: u32,
    flags: u32,
    data: Vec<Bytes>,
}

pub struct Mp4 {
    params: H264Params,
    /// The audio track; decided when the header is written.
    audio: Option<AudioFormat>,
    start_us: u64,
    video: Vec<Sample>,
    sound: Vec<Sample>,
    /// Where the next AAC frame belongs if the sound has no gaps.
    sound_end: Option<u64>,
    buffered: usize,
    header_done: bool,
    sequence: u32,
    last_step: u64,
    pub written: u64,
}

impl Mp4 {
    pub fn new(params: H264Params, audio: Option<AudioFormat>, start_us: u64) -> io::Result<Self> {
        let fits = |n: usize| u16::try_from(n).is_ok();
        if params.sps.len() < 4 || !fits(params.sps.len()) || params.pps.is_empty() || !fits(params.pps.len())
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "unusable H.264 parameter sets"));
        }
        Ok(Self {
            params,
            audio: audio.filter(|&f| aac_config(f).is_some()),
            start_us,
            video: Vec::new(),
            sound: Vec::new(),
            sound_end: None,
            buffered: 0,
            header_done: false,
            sequence: 0,
            last_step: VIDEO_RATE / 25,
            written: 0,
        })
    }

    pub fn params(&self) -> &H264Params {
        &self.params
    }

    pub fn video(&mut self, f: &H264Frame, out: &mut impl Write) -> io::Result<()> {
        // Parameter sets live in the header; delimiters are not allowed to matter.
        let nals = f.nals.iter().filter(|n| n.first().is_some_and(|b| !matches!(b & 31, 7..=9)));
        let mut data = Vec::new();
        let mut size = 0usize;
        for n in nals {
            data.push(Bytes::copy_from_slice(&(n.len() as u32).to_be_bytes()));
            data.push(n.clone());
            size += n.len() + 4;
        }
        if size == 0 || size > 64 << 20 {
            return Ok(());
        }
        let elapsed = f.pts_us.saturating_sub(self.start_us);
        let mut time = elapsed * (VIDEO_RATE / 10_000) / 100;
        if let Some(prev) = self.video.last() {
            time = time.max(prev.time + 1);
            self.last_step = time - prev.time;
            let first_us = self.video[0].time * 100 / (VIDEO_RATE / 10_000);
            let span = elapsed.saturating_sub(first_us);
            let waiting =
                !self.header_done && self.audio.is_some() && self.sound.is_empty() && elapsed < AUDIO_WAIT_US;
            if self.buffered + size > FRAGMENT_BYTES || (span >= FRAGMENT_US && !waiting) {
                self.flush(time, out)?;
            }
        }
        self.buffered += size;
        self.video.push(Sample {
            time,
            size: size as u32,
            flags: if f.keyframe { SYNC } else { NON_SYNC },
            data,
        });
        Ok(())
    }

    pub fn audio(&mut self, f: &AacFrame) {
        let Some(format) = self.audio else { return };
        let Some(us) = f.pts_us.checked_sub(self.start_us) else { return };
        if f.data.is_empty() || f.data.len() > 1 << 16 {
            return;
        }
        let rate = u64::from(format.sample_rate);
        let slack = rate * AUDIO_SLACK_MS / 1000;
        let want = us / 1000 * rate / 1000;
        let time = match self.sound_end {
            Some(end) if want + slack < end => return, // the microphone's clock is ahead
            Some(end) if want <= end + slack => end,
            _ => want,
        };
        self.sound_end = Some(time + AAC_SAMPLES);
        self.buffered += f.data.len();
        self.sound.push(Sample { time, size: f.data.len() as u32, flags: SYNC, data: vec![f.data.clone()] });
    }

    /// Writes what is buffered; `end` is the time of the next picture.
    fn flush(&mut self, end: u64, out: &mut impl Write) -> io::Result<()> {
        if self.video.is_empty() {
            return Ok(());
        }
        let mut buf = Vec::with_capacity(self.buffered + 4096);
        if !self.header_done {
            if self.sound.is_empty() {
                self.audio = None;
            }
            header(&mut buf, &self.params, self.audio);
            self.header_done = true;
        }
        self.sequence += 1;
        let (video, sound) = (std::mem::take(&mut self.video), std::mem::take(&mut self.sound));
        fragment(&mut buf, self.sequence, &video, end, &sound);
        self.buffered = 0;
        out.write_all(&buf)?;
        self.written += buf.len() as u64;
        Ok(())
    }

    pub fn close(&mut self, out: &mut impl Write) -> io::Result<()> {
        let end = self.video.last().map_or(0, |s| s.time + self.last_step.min(VIDEO_RATE));
        self.flush(end, out)
    }
}

/// Appends a box whose size is filled in after `body` has run.
fn put(out: &mut Vec<u8>, kind: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let at = out.len();
    out.extend([0; 4]);
    out.extend(kind);
    body(out);
    let size = (out.len() - at) as u32;
    out[at..at + 4].copy_from_slice(&size.to_be_bytes());
}

fn words(out: &mut Vec<u8>, list: &[u32]) {
    for w in list {
        out.extend(w.to_be_bytes());
    }
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

fn header(out: &mut Vec<u8>, p: &H264Params, audio: Option<AudioFormat>) {
    put(out, b"ftyp", |b| b.extend(b"iso5\0\0\x02\0iso5iso6avc1mp41"));
    put(out, b"moov", |b| {
        put(b, b"mvhd", |b| {
            words(b, &[0, 0, 0, MOVIE_RATE, 0, 0x10000, 0x0100_0000, 0, 0]);
            words(b, &MATRIX);
            words(b, &[0, 0, 0, 0, 0, 0, 3]);
        });
        track(b, 1, VIDEO_RATE as u32, Some((p.width, p.height)), |b| avc1(b, p));
        if let Some(f) = audio {
            track(b, 2, f.sample_rate, None, |b| mp4a(b, f));
        }
        put(b, b"mvex", |b| {
            put(b, b"mehd", |b| words(b, &[0, 0]));
            for id in 1..=if audio.is_some() { 2 } else { 1 } {
                put(b, b"trex", |b| words(b, &[0, id, 1, 0, 0, 0]));
            }
        });
    });
}

fn track(out: &mut Vec<u8>, id: u32, rate: u32, video: Option<(u32, u32)>, entry: impl FnOnce(&mut Vec<u8>)) {
    let (w, h) = video.unwrap_or_default();
    put(out, b"trak", |b| {
        put(b, b"tkhd", |b| {
            // Enabled, in movie; sound at full volume.
            words(b, &[3, 0, 0, id, 0, 0, 0, 0, 0, if video.is_some() { 0 } else { 0x0100_0000 }]);
            words(b, &MATRIX);
            words(b, &[w << 16, h << 16]);
        });
        put(b, b"mdia", |b| {
            // Language "und".
            put(b, b"mdhd", |b| words(b, &[0, 0, 0, rate, 0, 0x55c4_0000]));
            put(b, b"hdlr", |b| {
                words(b, &[0, 0]);
                b.extend(if video.is_some() { b"vide" } else { b"soun" });
                words(b, &[0, 0, 0]);
                b.extend(b"open-ipcam\0");
            });
            put(b, b"minf", |b| {
                if video.is_some() {
                    put(b, b"vmhd", |b| words(b, &[1, 0, 0]));
                } else {
                    put(b, b"smhd", |b| words(b, &[0, 0]));
                }
                put(b, b"dinf", |b| {
                    put(b, b"dref", |b| {
                        words(b, &[0, 1]);
                        put(b, b"url ", |b| words(b, &[1]));
                    });
                });
                put(b, b"stbl", |b| {
                    put(b, b"stsd", |b| {
                        words(b, &[0, 1]);
                        entry(b);
                    });
                    put(b, b"stts", |b| words(b, &[0, 0]));
                    put(b, b"stsc", |b| words(b, &[0, 0]));
                    put(b, b"stsz", |b| words(b, &[0, 0, 0]));
                    put(b, b"stco", |b| words(b, &[0, 0]));
                });
            });
        });
    });
}

fn avc1(out: &mut Vec<u8>, p: &H264Params) {
    put(out, b"avc1", |b| {
        words(b, &[0, 1, 0, 0, 0, 0, (p.width << 16) | (p.height & 0xffff), 0x48_0000, 0x48_0000, 0]);
        b.extend([0, 1]);
        b.extend([0; 32]);
        b.extend([0, 24, 0xff, 0xff]);
        put(b, b"avcC", |b| {
            b.extend([1, p.sps[1], p.sps[2], p.sps[3], 0xff, 0xe1]);
            b.extend((p.sps.len() as u16).to_be_bytes());
            b.extend(&p.sps);
            b.push(1);
            b.extend((p.pps.len() as u16).to_be_bytes());
            b.extend(&p.pps);
            if p.sps[1] == 100 {
                // High profile also states 4:2:0 with 8 bits and no SPS extension.
                b.extend([0xfd, 0xf8, 0xf8, 0]);
            }
        });
    });
}

fn mp4a(out: &mut Vec<u8>, f: AudioFormat) {
    put(out, b"mp4a", |b| {
        words(b, &[0, 1, 0, 0, (u32::from(f.channels) << 16) | 16, 0]);
        // A 16.16 number that cannot hold more than 65535 Hz; the config counts.
        words(b, &[u32::from(u16::try_from(f.sample_rate).unwrap_or(0)) << 16]);
        put(b, b"esds", |b| {
            words(b, &[0]);
            b.extend([3, 25, 0, 2, 0]);
            b.extend([4, 17, 0x40, 0x15, 0, 0, 0]);
            words(b, &[0, 0]);
            b.extend([5, 2]);
            b.extend(aac_config(f).unwrap_or_default());
            b.extend([6, 1, 2]);
        });
    });
}

fn fragment(out: &mut Vec<u8>, sequence: u32, video: &[Sample], end: u64, sound: &[Sample]) {
    let sum = |s: &[Sample]| s.iter().map(|s| s.size).sum::<u32>();
    let runs = [(1, video, end), (2, sound, sound.last().map_or(0, |s| s.time + AAC_SAMPLES))];
    let runs = runs.iter().filter(|r| !r.1.is_empty());
    let head = 8 + 16 + runs.clone().map(|r| 8 + 16 + 20 + 20 + 12 * r.1.len()).sum::<usize>();
    let mut offset = head as u32 + 8;
    // `finish` relies on this layout.
    put(out, b"moof", |b| {
        put(b, b"mfhd", |b| words(b, &[0, sequence]));
        for &(id, samples, end) in runs.clone() {
            put(b, b"traf", |b| {
                put(b, b"tfhd", |b| words(b, &[0x02_0000, id])); // offsets from the moof
                put(b, b"tfdt", |b| {
                    words(b, &[0x0100_0000]);
                    b.extend(samples[0].time.to_be_bytes());
                });
                put(b, b"trun", |b| {
                    words(b, &[0x701, samples.len() as u32, offset]);
                    let next = samples[1..].iter().map(|s| s.time).chain([end]);
                    for (s, next) in samples.iter().zip(next) {
                        words(b, &[next.saturating_sub(s.time) as u32, s.size, s.flags]);
                    }
                });
            });
            offset += sum(samples);
        }
    });
    words(out, &[sum(video) + sum(sound) + 8]);
    out.extend(b"mdat");
    for part in video.iter().chain(sound).flat_map(|s| &s.data) {
        out.extend(part);
    }
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Start, end and whether it starts with a keyframe, for a moof payload.
fn video_run(moof: &[u8]) -> Option<(u64, u64, bool)> {
    let is = |at: usize, kind: &[u8]| moof.get(at..at + 4) == Some(kind);
    if !(is(20, b"traf") && is(44, b"tfdt") && is(64, b"trun") && be32(moof, 36)? == 1) {
        return None;
    }
    let start = u64::from(be32(moof, 52)?) << 32 | u64::from(be32(moof, 56)?);
    let count = be32(moof, 72)? as usize;
    let samples = moof.get(80..80 + count.checked_mul(12)?)?;
    let length: u64 = samples.chunks(12).filter_map(|s| be32(s, 0)).map(u64::from).sum();
    Some((start, start.checked_add(length)?, be32(samples, 8)? == SYNC))
}

/// Cuts the file after its last whole fragment and adds duration and seek
/// table. Works on a crashed file as well as on a cleanly closed one.
/// `false` means that there is no complete fragment.
pub fn finish(f: &mut File) -> io::Result<bool> {
    let len = f.metadata()?.len();
    let mut at = 0u64;
    let mut good_end = 0u64;
    let mut mehd = None;
    let mut pending = None;
    let mut seek_points: Vec<(u64, u64)> = Vec::new();
    let mut end_time = 0;
    while at + 8 <= len {
        let mut h = [0; 8];
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut h)?;
        let size = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        if size < 8 || at + size > len {
            break;
        }
        match &h[4..] {
            b"ftyp" => {}
            kind @ (b"moov" | b"moof") => {
                let mut body = vec![0; (size - 8) as usize];
                f.read_exact(&mut body)?;
                if kind == b"moov" {
                    // The payload starts after size, type and version.
                    let p = body.windows(4).rposition(|w| w == b"mehd");
                    mehd = p.map(|p| at + 8 + p as u64 + 8);
                } else {
                    pending = video_run(&body).map(|r| (r, at));
                }
            }
            b"mdat" => {
                let Some(((start, end, sync), moof)) = pending.take() else { break };
                if sync {
                    seek_points.push((start, moof));
                }
                end_time = end;
                good_end = at + size;
            }
            _ => break,
        }
        at += size;
    }
    let Some(mehd) = mehd.filter(|_| good_end > 0) else { return Ok(false) };
    f.set_len(good_end)?;

    f.seek(SeekFrom::Start(mehd))?;
    let ms = u32::try_from(end_time * u64::from(MOVIE_RATE) / VIDEO_RATE).unwrap_or(u32::MAX);
    f.write_all(&ms.to_be_bytes())?;

    let mut index = Vec::new();
    put(&mut index, b"mfra", |b| {
        put(b, b"tfra", |b| {
            words(b, &[0x0100_0000, 1, 0, seek_points.len() as u32]);
            for (time, moof) in &seek_points {
                b.extend(time.to_be_bytes());
                b.extend(moof.to_be_bytes());
                b.extend([1, 1, 1]);
            }
        });
        let size = b.len() as u32 + 16;
        put(b, b"mfro", |b| words(b, &[0, size]));
    });
    append_optional(f, good_end, &index)?;
    Ok(true)
}

/// Adds an index, or leaves it out if the disk has no room for it.
pub fn append_optional(f: &mut File, end: u64, index: &[u8]) -> io::Result<()> {
    f.seek(SeekFrom::Start(end))?;
    if let Err(e) = f.write_all(index) {
        tracing::warn!("recording saved without an index: {e}");
        f.set_len(end)?;
    }
    Ok(())
}
