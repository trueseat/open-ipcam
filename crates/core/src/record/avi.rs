//! AVI with Motion JPEG and optional PCM sound, for sources without H.264.
//! Common desktop players open it without extra codecs.
//!
//! AVI has a fixed frame rate, but cameras do not: the rate is measured on the
//! first pictures, then gaps are filled with empty chunks ("repeat the last
//! picture") and surplus pictures are dropped, which keeps the timing right.
use super::mp4::append_optional;
use crate::media::{AudioFormat, JpegFrame, PcmChunk};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

const MEASURE_US: u64 = 1_000_000;
const MEASURE_BYTES: usize = 16 << 20;
const MAX_FPS: u64 = 60;
const AUDIO_SLACK_US: u64 = 200_000;

// Offsets of the fields that `finish` fills in.
const TOTAL_FRAMES: u64 = 48;
const VIDEO_LENGTH: u64 = 140;
const AUDIO_LENGTH: u64 = 264;

pub struct Avi {
    size: (u32, u32),
    audio: Option<AudioFormat>,
    start_us: u64,
    /// Held back until the frame rate is known.
    pictures: Vec<Arc<JpegFrame>>,
    sound: Vec<Arc<PcmChunk>>,
    held: usize,
    /// Zero until the header is written.
    fps: u64,
    /// Frame slots and sound bytes written.
    slots: u64,
    sound_bytes: u64,
    pub written: u64,
}

impl Avi {
    pub fn new(first: &JpegFrame, audio: Option<AudioFormat>) -> Self {
        Self {
            size: (first.width, first.height),
            audio: audio.filter(|f| f.channels > 0 && f.sample_rate > 0),
            start_us: first.pts_us,
            pictures: Vec::new(),
            sound: Vec::new(),
            held: 0,
            fps: 0,
            slots: 0,
            sound_bytes: 0,
            written: 0,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn video(&mut self, f: &Arc<JpegFrame>, out: &mut impl Write) -> io::Result<()> {
        if self.fps > 0 {
            return self.picture(f, out);
        }
        self.held += f.data.len();
        self.pictures.push(f.clone());
        if f.pts_us.saturating_sub(self.start_us) >= MEASURE_US || self.held > MEASURE_BYTES {
            self.begin(out)?;
        }
        Ok(())
    }

    pub fn audio(&mut self, c: &Arc<PcmChunk>, out: &mut impl Write) -> io::Result<()> {
        if self.audio.is_none() || c.pts_us < self.start_us {
            return Ok(());
        }
        if self.fps > 0 {
            return self.pcm(c, out);
        }
        self.held += c.data.len();
        self.sound.push(c.clone());
        Ok(())
    }

    /// How much sound is missing before this chunk, in microseconds.
    pub fn sound_pause(&self, c: &PcmChunk) -> u64 {
        match self.audio {
            Some(f) if self.fps > 0 => {
                c.pts_us.saturating_sub(self.start_us).saturating_sub(self.sound_us(f))
            }
            _ => 0,
        }
    }

    /// Length of the sound written so far.
    fn sound_us(&self, f: AudioFormat) -> u64 {
        self.sound_bytes / (u64::from(f.channels) * 2) * 1_000_000 / u64::from(f.sample_rate)
    }

    fn begin(&mut self, out: &mut impl Write) -> io::Result<()> {
        let Some(last) = self.pictures.last() else { return Ok(()) };
        let span = last.pts_us.saturating_sub(self.start_us);
        let steps = self.pictures.len() as u64 - 1;
        self.fps = if steps == 0 || span == 0 {
            5
        } else {
            ((steps * 1_000_000 + span / 2) / span).clamp(1, MAX_FPS)
        };
        if self.sound.is_empty() {
            self.audio = None;
        }
        let h = header(self.size, self.fps as u32, self.audio);
        out.write_all(&h)?;
        self.written += h.len() as u64;
        for f in std::mem::take(&mut self.pictures) {
            self.picture(&f, out)?;
        }
        for c in std::mem::take(&mut self.sound) {
            self.pcm(&c, out)?;
        }
        Ok(())
    }

    fn picture(&mut self, f: &JpegFrame, out: &mut impl Write) -> io::Result<()> {
        let us = f.pts_us.saturating_sub(self.start_us);
        let slot = (us * self.fps + 500_000) / 1_000_000;
        // One slot early is jitter, more is a faster camera.
        if slot + 1 < self.slots {
            return Ok(());
        }
        while self.slots < slot {
            self.chunk(b"00dc", &[], out)?;
            self.slots += 1;
        }
        self.chunk(b"00dc", &f.data, out)?;
        self.slots += 1;
        Ok(())
    }

    fn pcm(&mut self, c: &PcmChunk, out: &mut impl Write) -> io::Result<()> {
        let Some(f) = self.audio else { return Ok(()) };
        let block = u64::from(f.channels) * 2;
        let rate = u64::from(f.sample_rate);
        let us = c.pts_us.saturating_sub(self.start_us);
        let have = self.sound_us(f);
        if have > us + AUDIO_SLACK_US {
            return Ok(());
        }
        if us > have + AUDIO_SLACK_US {
            let mut missing = (us - have) * rate / 1_000_000 * block;
            let silence = vec![0; 16 * 1024 / block as usize * block as usize];
            while missing > 0 && !silence.is_empty() {
                let n = missing.min(silence.len() as u64);
                self.chunk(b"01wb", &silence[..n as usize], out)?;
                self.sound_bytes += n;
                missing -= n;
            }
        }
        let whole = c.data.len() / block as usize * block as usize;
        if whole > 0 {
            self.chunk(b"01wb", &c.data[..whole], out)?;
            self.sound_bytes += whole as u64;
        }
        Ok(())
    }

    fn chunk(&mut self, id: &[u8; 4], data: &[u8], out: &mut impl Write) -> io::Result<()> {
        let len = u32::try_from(data.len()).map_err(|_| io::ErrorKind::InvalidData)?;
        let mut buf = Vec::with_capacity(data.len() + 9);
        buf.extend(id);
        buf.extend(len.to_le_bytes());
        buf.extend(data);
        if len % 2 == 1 {
            buf.push(0);
        }
        self.written += buf.len() as u64;
        out.write_all(&buf)
    }

    pub fn close(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.fps == 0 { self.begin(out) } else { Ok(()) }
    }
}

fn words(out: &mut Vec<u8>, list: &[u32]) {
    for w in list {
        out.extend(w.to_le_bytes());
    }
}

fn header((w, h): (u32, u32), fps: u32, audio: Option<AudioFormat>) -> Vec<u8> {
    let mut b = Vec::with_capacity(324);
    let hdrl = 4 + 64 + 124 + if audio.is_some() { 100 } else { 0 };
    b.extend(b"RIFF\0\0\0\0AVI LIST");
    words(&mut b, &[hdrl]);
    b.extend(b"hdrlavih");
    let streams = if audio.is_some() { 2 } else { 1 };
    // Flags: has an index, interleaved.
    words(&mut b, &[56, 1_000_000 / fps, 0, 0, 0x110, 0, 0, streams, 0, w, h, 0, 0, 0, 0]);
    b.extend(b"LIST");
    words(&mut b, &[116]);
    b.extend(b"strlstrh");
    words(&mut b, &[56]);
    b.extend(b"vidsMJPG");
    words(&mut b, &[0, 0, 0, 1, fps, 0, 0, 0, u32::MAX, 0, 0]);
    b.extend((w as u16).to_le_bytes());
    b.extend((h as u16).to_le_bytes());
    b.extend(b"strf");
    words(&mut b, &[40, 40, w, h, 1 | 24 << 16]);
    b.extend(b"MJPG");
    words(&mut b, &[w.saturating_mul(h).saturating_mul(3), 0, 0, 0, 0]);
    if let Some(f) = audio {
        let block = u32::from(f.channels) * 2;
        let bytes = f.sample_rate.saturating_mul(block);
        b.extend(b"LIST");
        words(&mut b, &[92]);
        b.extend(b"strlstrh");
        words(&mut b, &[56]);
        b.extend(b"auds");
        words(&mut b, &[0, 0, 0, 0, block, bytes, 0, 0, 0, u32::MAX, block, 0, 0]);
        b.extend(b"strf");
        words(&mut b, &[16, 1 | u32::from(f.channels) << 16, f.sample_rate, bytes, block | 16 << 16]);
    }
    b.extend(b"LIST\0\0\0\0movi");
    b
}

/// Cuts the file after its last whole chunk, writes the index and fills in the
/// sizes. `false` means that there is no picture.
pub fn finish(f: &mut File) -> io::Result<bool> {
    let len = f.metadata()?.len();
    let mut start = [0; 24];
    f.seek(SeekFrom::Start(0))?;
    if len < 24 || f.read_exact(&mut start).is_err() || &start[8..12] != b"AVI " {
        return Ok(false);
    }
    let movi = 20 + u64::from(u32::from_le_bytes([start[16], start[17], start[18], start[19]]));
    let has_audio = movi > 212;
    let mut at = movi + 12;
    let (mut slots, mut pictures, mut sound_bytes) = (0u32, 0u32, 0u32);
    let mut entries = Vec::new();
    while at + 8 <= len {
        let mut h = [0; 8];
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut h)?;
        let size = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
        let next = at + 8 + u64::from(size) + u64::from(size % 2);
        if next > len {
            break;
        }
        let keyframe = match &h[..4] {
            b"00dc" => {
                slots += 1;
                pictures += u32::from(size > 0);
                size > 0
            }
            b"01wb" => {
                sound_bytes = sound_bytes.saturating_add(size);
                true
            }
            _ => break,
        };
        entries.extend(&h[..4]);
        words(&mut entries, &[if keyframe { 0x10 } else { 0 }, (at - movi - 8) as u32, size]);
        at = next;
    }
    if pictures == 0 {
        return Ok(false);
    }
    f.set_len(at)?;
    let mut index = b"idx1".to_vec();
    words(&mut index, &[entries.len() as u32]);
    index.extend(entries);
    append_optional(f, at, &index)?;

    let total = f.metadata()?.len();
    let mut patch = |at: u64, value: u32| -> io::Result<()> {
        f.seek(SeekFrom::Start(at))?;
        f.write_all(&value.to_le_bytes())
    };
    patch(4, (total - 8) as u32)?;
    patch(TOTAL_FRAMES, slots)?;
    patch(VIDEO_LENGTH, slots)?;
    patch(movi + 4, (at - movi - 8) as u32)?;
    if has_audio {
        let mut block = [0; 2];
        f.seek(SeekFrom::Start(308))?;
        f.read_exact(&mut block)?;
        f.seek(SeekFrom::Start(AUDIO_LENGTH))?;
        f.write_all(&(sound_bytes / u32::from(u16::from_le_bytes(block)).max(1)).to_le_bytes())?;
    }
    Ok(true)
}
