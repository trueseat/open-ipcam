//! Microphone through the system sound API, as 16-bit PCM.
use crate::pipeline::Shared;
use cpal::{
    BufferSize, FromSample, SampleFormat, SizedSample, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use ipcam_core::{
    Demand,
    media::{AudioFormat, PcmChunk},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

/// Runs until `shared.stop`. Without a microphone it returns at once.
pub fn run(shared: &Arc<Shared>) {
    let Some(device) = cpal::default_host().default_input_device() else {
        tracing::info!("no microphone");
        return;
    };
    let supported = match device.default_input_config() {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("microphone: {e}");
            return;
        }
    };
    let sample = supported.sample_format();
    // More than two channels are studio hardware; the first two are enough.
    let channels = supported.channels();
    let format = AudioFormat { sample_rate: supported.sample_rate(), channels: channels.min(2) };
    let config = StreamConfig { channels, sample_rate: format.sample_rate, buffer_size: BufferSize::Default };
    tracing::info!("microphone: {} Hz, {} channel(s)", format.sample_rate, format.channels);
    shared.hub.set_audio_format(Some(format));

    let mut demand = shared.hub.demand();
    while !shared.stop.load(Relaxed) {
        if demand.borrow_and_update().pcm == 0 {
            wait(shared, &mut demand);
            continue;
        }
        let broken = Arc::new(AtomicBool::new(false));
        let stream = match sample {
            SampleFormat::I16 => open::<i16>(&device, config, format.channels, shared, &broken),
            SampleFormat::I32 => open::<i32>(&device, config, format.channels, shared, &broken),
            SampleFormat::U8 => open::<u8>(&device, config, format.channels, shared, &broken),
            SampleFormat::F32 => open::<f32>(&device, config, format.channels, shared, &broken),
            other => {
                tracing::warn!("microphone: unsupported sample format {other}");
                shared.hub.set_audio_format(None);
                return;
            }
        };
        match stream.and_then(|s| s.play().map(|()| s)) {
            Ok(_stream) => {
                while !shared.stop.load(Relaxed)
                    && !broken.load(Relaxed)
                    && demand.borrow_and_update().pcm > 0
                {
                    wait(shared, &mut demand);
                }
            }
            Err(e) => tracing::warn!("microphone: {e}"),
        }
        if demand.borrow().pcm > 0 {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

fn wait(shared: &Shared, demand: &mut tokio::sync::watch::Receiver<Demand>) {
    shared.runtime.block_on(async {
        let _ = tokio::time::timeout(Duration::from_millis(500), demand.changed()).await;
    });
}

fn open<T: SizedSample>(
    device: &cpal::Device,
    config: StreamConfig,
    keep: u16,
    shared: &Arc<Shared>,
    broken: &Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::Error>
where
    i16: FromSample<T>,
{
    let (shared, broken) = (shared.clone(), broken.clone());
    let channels = usize::from(config.channels.max(1));
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            let samples = data.chunks_exact(channels).flat_map(|f| &f[..usize::from(keep)]);
            let pcm: Vec<u8> = samples.flat_map(|s| i16::from_sample_(*s).to_le_bytes()).collect();
            let pts_us = shared.start.elapsed().as_micros() as u64;
            shared.state.set_sensor("sound", "%", ipcam_core::audio::level(&pcm));
            shared.hub.push_pcm(PcmChunk { data: pcm.into(), pts_us });
        },
        move |e: cpal::Error| {
            if matches!(e.kind(), cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied) {
                tracing::debug!("microphone: {e}");
            } else {
                tracing::warn!("microphone: {e}");
                broken.store(true, Relaxed);
            }
        },
        None,
    )
}
