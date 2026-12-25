//! What a stream name offers: hub subscriptions and their SDP description.
use super::{g711, jpeg};
use crate::audio::aac_config;
use crate::hub::{Hub, Subscription};
use crate::media::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, timeout, timeout_at};

/// Together below 5 s after a request, when Home Assistant's read times out.
const H264_WAIT: Duration = Duration::from_millis(3500);
const JPEG_WAIT: Duration = Duration::from_millis(1200);
const AAC_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioCodec {
    Aac,
    L16,
    Ulaw,
    Alaw,
}

pub enum Video {
    H264(Subscription<Arc<H264Frame>>),
    Jpeg(Subscription<Arc<JpegFrame>>),
}

pub enum Audio {
    Aac(Subscription<Arc<AacFrame>>),
    L16(Subscription<Arc<PcmChunk>>),
    G711 {
        sub: Subscription<Arc<PcmChunk>>,
        encode: fn(i16) -> u8,
        resampler: g711::Resampler,
        carry: Vec<u8>,
    },
}

/// An owned unit taken from either kind of subscription.
pub enum Unit {
    H264(Arc<H264Frame>),
    Jpeg(Arc<JpegFrame>),
    Aac(Arc<AacFrame>),
    Pcm(Arc<PcmChunk>),
}

impl Video {
    pub async fn recv(&mut self) -> Result<Unit, RecvError> {
        match self {
            Video::H264(s) => s.recv().await.map(Unit::H264),
            Video::Jpeg(s) => s.recv().await.map(Unit::Jpeg),
        }
    }
    /// Payload type and clock rate.
    pub fn payload(&self) -> (u8, u32) {
        (if matches!(self, Video::H264(_)) { 96 } else { 26 }, 90_000)
    }
    /// Forgets everything received so far.
    pub fn rewind(&mut self) {
        match self {
            Video::H264(s) => s.rx = s.rx.resubscribe(),
            Video::Jpeg(s) => s.rx = s.rx.resubscribe(),
        }
    }
}

impl Audio {
    pub async fn recv(&mut self) -> Result<Unit, RecvError> {
        match self {
            Audio::Aac(s) => s.recv().await.map(Unit::Aac),
            Audio::L16(s) | Audio::G711 { sub: s, .. } => s.recv().await.map(Unit::Pcm),
        }
    }
    pub fn payload(&self, f: AudioFormat) -> (u8, u32) {
        match self {
            Audio::Aac(_) => (97, f.sample_rate),
            Audio::L16(_) => (98, f.sample_rate),
            Audio::G711 { encode, .. } => (if encode(0) == g711::ulaw(0) { 0 } else { 8 }, g711::RATE),
        }
    }
    pub fn rewind(&mut self) {
        match self {
            Audio::Aac(s) => s.rx = s.rx.resubscribe(),
            Audio::L16(s) => s.rx = s.rx.resubscribe(),
            Audio::G711 { sub, carry, .. } => {
                sub.rx = sub.rx.resubscribe();
                carry.clear();
            }
        }
    }
}

/// An opened stream. Holding it keeps the encoders running.
pub struct Media {
    pub stream: String,
    pub video: Option<Video>,
    pub audio: Option<(Audio, AudioFormat)>,
    /// Media sections of the session description.
    pub sdp: String,
}

/// Splits `h264_aac` and the like; `None` for unknown names.
fn parse_name(stream: &str) -> Option<(bool, Option<AudioCodec>)> {
    // A bare rtsp://host:port/ gets what most clients want.
    let stream = if stream.is_empty() { "h264_aac" } else { stream };
    let (video, audio) = stream.split_once('_').unwrap_or((stream, "none"));
    let h264 = match video {
        "h264" => true,
        "jpeg" => false,
        _ => return None,
    };
    let audio = match audio {
        "none" => None,
        // Opus is not produced; AAC is better than refusing.
        "aac" | "opus" => Some(AudioCodec::Aac),
        "pcm" => Some(AudioCodec::L16),
        "ulaw" => Some(AudioCodec::Ulaw),
        "alaw" => Some(AudioCodec::Alaw),
        _ => return None,
    };
    Some((h264, audio))
}

fn usable(p: &Option<H264Params>) -> bool {
    let fits = |b: &[u8], min| (min..=1024).contains(&b.len());
    p.as_ref().is_some_and(|p| fits(&p.sps, 4) && fits(&p.pps, 1))
}

impl Media {
    /// Subscribes and waits for the encoders to come up. `Err` is an RTSP status.
    pub async fn open(hub: &Hub, stream: &str) -> Result<Self, u16> {
        let (h264, audio) = parse_name(stream).ok_or(404u16)?;
        let (video, audio) = tokio::join!(open_video(hub, h264), open_audio(hub, audio));
        let (video, mut sdp) = video?;
        let audio = audio.map(|(audio, format, text)| {
            sdp.push_str(&text);
            (audio, format)
        });
        Ok(Self { stream: stream.into(), video: Some(video), audio, sdp })
    }
}

async fn open_video(hub: &Hub, h264: bool) -> Result<(Video, String), u16> {
    if h264 && hub.has_h264() {
        let sub = hub.subscribe_h264();
        let mut params = hub.h264_params();
        if let Ok(Ok(p)) = timeout(H264_WAIT, params.wait_for(usable)).await
            && let Some(p) = p.as_ref()
        {
            let sdp = format!(
                "m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n\
                 a=fmtp:96 packetization-mode=1;profile-level-id={};sprop-parameter-sets={},{}\r\n\
                 a=control:trackID=0\r\n",
                super::auth::hex(&p.sps[1..4]),
                STANDARD.encode(&p.sps),
                STANDARD.encode(&p.pps),
            );
            return Ok((Video::H264(sub), sdp));
        }
        tracing::info!("no H.264 from this source, trying RTP/JPEG");
    }
    let mut sub = hub.subscribe_jpeg();
    let deadline = Instant::now() + if h264 && hub.has_h264() { JPEG_WAIT } else { H264_WAIT };
    let frame = loop {
        match timeout_at(deadline, sub.recv()).await {
            Ok(Ok(f)) => break f,
            Ok(Err(RecvError::Lagged(_))) => {}
            _ => return Err(503),
        }
    };
    if let Err(why) = jpeg::parse(&frame.data) {
        tracing::warn!("cannot send this camera's JPEG over RTP: {why}");
        return Err(503);
    }
    let sdp = "m=video 0 RTP/AVP 26\r\na=rtpmap:26 JPEG/90000\r\na=control:trackID=0\r\n";
    Ok((Video::Jpeg(sub), sdp.into()))
}

async fn open_audio(hub: &Hub, codec: Option<AudioCodec>) -> Option<(Audio, AudioFormat, String)> {
    let mut codec = codec?;
    let format = *hub.audio_format().borrow();
    let format =
        format.filter(|f| (4000..=192_000).contains(&f.sample_rate) && (1..=8).contains(&f.channels))?;
    if codec == AudioCodec::Aac {
        // Raw AAC cannot be told apart from "no AAC encoder" except by waiting.
        // Announcing a silent track would stall players.
        let mut sub = hub.subscribe_aac();
        let arrived = async { !matches!(sub.recv().await, Err(RecvError::Closed)) };
        if let Some(config) = aac_config(format)
            && hub.has_aac()
            && timeout(AAC_WAIT, arrived).await == Ok(true)
        {
            let sdp = format!(
                "m=audio 0 RTP/AVP 97\r\na=rtpmap:97 mpeg4-generic/{}/{}\r\n\
                 a=fmtp:97 streamtype=5;profile-level-id=1;mode=AAC-hbr;sizelength=13;\
                 indexlength=3;indexdeltalength=3;config={}\r\na=control:trackID=1\r\n",
                format.sample_rate,
                format.channels,
                super::auth::hex(&config),
            );
            return Some((Audio::Aac(sub), format, sdp));
        }
        tracing::info!("no AAC from this source, using G.711");
        codec = AudioCodec::Ulaw;
    }
    let sub = hub.subscribe_pcm();
    let g711 = |sub, encode: fn(i16) -> u8| Audio::G711 {
        sub,
        encode,
        resampler: g711::Resampler::new(format),
        carry: Vec::new(),
    };
    let (audio, pt, map) = match codec {
        AudioCodec::Ulaw => (g711(sub, g711::ulaw), 0, "PCMU/8000".to_string()),
        AudioCodec::Alaw => (g711(sub, g711::alaw), 8, "PCMA/8000".to_string()),
        _ => (Audio::L16(sub), 98, format!("L16/{}/{}", format.sample_rate, format.channels)),
    };
    let sdp = format!("m=audio 0 RTP/AVP {pt}\r\na=rtpmap:{pt} {map}\r\na=control:trackID=1\r\n");
    Some((audio, format, sdp))
}

#[cfg(test)]
mod tests {
    use super::super::jpeg::tests::sample;
    use super::*;

    fn params() -> H264Params {
        H264Params {
            sps: vec![0x67, 0x42, 0xc0, 0x1e].into(),
            pps: vec![0x68, 1].into(),
            width: 640,
            height: 480,
        }
    }

    #[test]
    fn names() {
        assert_eq!(parse_name("h264_aac"), Some((true, Some(AudioCodec::Aac))));
        assert_eq!(parse_name(""), parse_name("h264_opus"));
        assert_eq!(parse_name("jpeg_none"), Some((false, None)));
        assert_eq!(parse_name("h264"), Some((true, None)));
        assert_eq!(parse_name("h265_aac"), None);
        assert_eq!(parse_name("h264_mp3"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn encoder_starting_late_and_no_microphone() {
        let hub = Hub::new();
        let mut demand = hub.demand();
        let source = async {
            demand.wait_for(|d| d.h264 == 1).await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            hub.set_h264_params(params());
        };
        let (m, _) = tokio::join!(Media::open(&hub, "h264_aac"), source);
        let m = m.unwrap();
        assert!(m.audio.is_none() && !m.sdp.contains("m=audio"));
        assert!(m.sdp.contains("profile-level-id=42c01e;sprop-parameter-sets=Z0LAHg==,aAE="));
        drop(m);
        assert_eq!(hub.demand().borrow().h264, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn fallbacks() {
        let hub = Hub::new();
        assert_eq!(Media::open(&hub, "h264_none").await.err(), Some(503));
        assert_eq!(Media::open(&hub, "nope").await.err(), Some(404));
        hub.set_audio_format(Some(AudioFormat { sample_rate: 48_000, channels: 1 }));
        for (data, ok) in [(sample(false, 10), true), (vec![1, 2, 3], false)] {
            let mut demand = hub.demand();
            let source = async {
                demand.wait_for(|d| d.jpeg == 1).await.unwrap();
                hub.push_jpeg(JpegFrame { data: data.into(), width: 640, height: 480, pts_us: 0 });
            };
            let (m, _) = tokio::join!(Media::open(&hub, "h264_aac"), source);
            assert_eq!(m.is_ok(), ok);
            if let Ok(m) = m {
                assert!(m.sdp.contains("JPEG/90000") && m.sdp.contains("PCMU/8000"));
            }
        }
    }
}
