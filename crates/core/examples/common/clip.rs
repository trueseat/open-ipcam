//! Encodes a test clip with ffmpeg and plays it into a hub in real time.
use ipcam_core::media::*;
use ipcam_core::{Hub, audio, video};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

const FPS: u64 = 25;
const AUDIO: AudioFormat = AudioFormat { sample_rate: 48_000, channels: 2 };

pub struct Clip {
    params: H264Params,
    h264: Vec<(Vec<bytes::Bytes>, bool)>,
    jpeg: Vec<bytes::Bytes>,
    aac: Vec<bytes::Bytes>,
    pcm: Vec<u8>,
}

pub fn have_ffmpeg() -> bool {
    ["ffmpeg", "ffprobe"].iter().all(|p| {
        let s = Command::new(p).arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status();
        s.is_ok_and(|s| s.success())
    })
}

/// Four seconds of test pattern and tone, in every format the hub carries.
pub fn make(dir: &Path) -> Clip {
    std::fs::create_dir_all(dir).unwrap();
    let run = |args: &str, file: &str| {
        let path = dir.join(file);
        let out = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .args(args.split(' '))
            .arg(&path)
            .output()
            .unwrap();
        assert!(out.status.success(), "ffmpeg: {}", String::from_utf8_lossy(&out.stderr));
        std::fs::read(path).unwrap()
    };
    let picture = format!("testsrc2=s=640x480:r={FPS}:d=4");
    let tone = "sine=f=440:r=48000:d=4";
    let annexb = run(
        &format!(
            "{picture} -c:v libx264 -preset veryfast -bf 0 -g 25 -pix_fmt yuv420p -x264-params slices=2 -f h264"
        ),
        "v.h264",
    );
    let mjpeg =
        run(&format!("{picture} -c:v mjpeg -q:v 5 -huffman default -pix_fmt yuvj420p -f mjpeg"), "v.mjpeg");
    let adts = run(&format!("{tone} -ac 2 -c:a aac -b:a 96k -f adts"), "a.aac");
    let pcm = run(&format!("{tone} -ac 2 -f s16le"), "a.pcm");

    let (mut sps, mut pps, mut h264) = (None, None, Vec::<(Vec<bytes::Bytes>, bool)>::new());
    for nal in video::split_annexb(&annexb) {
        let owned = bytes::Bytes::copy_from_slice(nal);
        match nal[0] & 0x1f {
            7 => sps = Some(owned),
            8 => pps = Some(owned),
            kind @ (1 | 5) => {
                // A slice whose first macroblock is 0 opens a new picture.
                if nal[1] & 0x80 != 0 {
                    h264.push((vec![], kind == 5));
                }
                h264.last_mut().unwrap().0.push(owned);
            }
            _ => {}
        }
    }
    let params = H264Params { sps: sps.unwrap(), pps: pps.unwrap(), width: 640, height: 480 };

    let mut aac = Vec::new();
    let mut rest = &adts[..];
    while rest.len() > 7 {
        let len = ((rest[3] & 3) as usize) << 11 | (rest[4] as usize) << 3 | (rest[5] >> 5) as usize;
        aac.push(bytes::Bytes::copy_from_slice(&rest[7..len]));
        rest = &rest[len..];
    }
    assert!(audio::aac_config(AUDIO).is_some());

    let starts: Vec<_> = (mjpeg.windows(3).enumerate())
        .filter(|(_, w)| *w == [0xff, 0xd8, 0xff])
        .map(|(i, _)| i)
        .chain([mjpeg.len()])
        .collect();
    let jpeg = starts.windows(2).map(|w| bytes::Bytes::copy_from_slice(&mjpeg[w[0]..w[1]])).collect();
    Clip { params, h264, jpeg, aac, pcm }
}

/// Which encoders the imitated front end has.
#[derive(Clone, Copy)]
pub struct Has {
    pub h264: bool,
    pub aac: bool,
    pub microphone: bool,
}

/// Loops the clip forever.
pub async fn play(clip: Clip, hub: Arc<Hub>, has: Has) {
    hub.set_audio_format(has.microphone.then_some(AUDIO));
    if has.h264 {
        hub.set_h264_params(clip.params.clone());
    }
    let start = Instant::now();
    let at = |us| start + Duration::from_micros(us);
    let video = async {
        for i in 0u64.. {
            let pts_us = i * 1_000_000 / FPS;
            sleep_until(at(pts_us)).await;
            let data = clip.jpeg[i as usize % clip.jpeg.len()].clone();
            hub.push_jpeg(JpegFrame { data, width: 640, height: 480, pts_us });
            if has.h264 {
                let (nals, keyframe) = clip.h264[i as usize % clip.h264.len()].clone();
                hub.push_h264(H264Frame { nals, keyframe, pts_us });
            }
        }
    };
    let aac = async {
        for i in 0u64.. {
            let pts_us = i * 1024 * 1_000_000 / 48_000;
            sleep_until(at(pts_us)).await;
            if has.aac && has.microphone {
                hub.push_aac(AacFrame { data: clip.aac[i as usize % clip.aac.len()].clone(), pts_us });
            }
        }
    };
    let pcm = async {
        // 10 ms, as a sound card would deliver.
        let chunks: Vec<_> = clip.pcm.chunks_exact(480 * 4).map(bytes::Bytes::copy_from_slice).collect();
        for i in 0u64.. {
            let pts_us = i * 10_000;
            sleep_until(at(pts_us)).await;
            if has.microphone {
                hub.push_pcm(PcmChunk { data: chunks[i as usize % chunks.len()].clone(), pts_us });
            }
        }
    };
    tokio::join!(video, aac, pcm);
}
