//! Keep the stream and its sample-format dispatch on the capture thread.
use super::Shared;
use anyhow::{Context, Result, bail};
use cpal::{
    Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig, StreamError,
    SupportedStreamConfig,
    traits::{DeviceTrait, StreamTrait},
};
use std::sync::{Arc, Mutex};

pub(super) fn open(
    device: Device,
    format: SupportedStreamConfig,
    state: Arc<Mutex<Shared>>,
    fail: impl FnMut(StreamError) + Send + 'static,
) -> Result<Stream> {
    let config = format.config();
    let stream = match format.sample_format() {
        SampleFormat::I16 => connect::<i16>(&device, &config, state, fail),
        SampleFormat::I32 => connect::<i32>(&device, &config, state, fail),
        SampleFormat::U16 => connect::<u16>(&device, &config, state, fail),
        SampleFormat::F32 => connect::<f32>(&device, &config, state, fail),
        other => bail!("不支持的音频格式 {other:?}"),
    }
    .context("麦克风打开失败")?;
    stream.play().context("麦克风启动失败")?;
    Ok(stream)
}

fn connect<T: SizedSample>(
    device: &Device,
    config: &StreamConfig,
    state: Arc<Mutex<Shared>>,
    fail: impl FnMut(StreamError) + Send + 'static,
) -> Result<Stream, cpal::BuildStreamError>
where
    f32: FromSample<T>,
{
    let width = usize::from(config.channels);
    let mut scratch = Vec::with_capacity(1024);
    device.build_input_stream(
        config,
        move |input: &[T], _| {
            downmix(input, width, &mut scratch);
            if !scratch.is_empty()
                && let Ok(mut out) = state.lock()
            {
                out.feed(&scratch);
            }
        },
        fail,
        None,
    )
}

fn downmix<T: SizedSample>(input: &[T], width: usize, mono: &mut Vec<f32>)
where
    f32: FromSample<T>,
{
    mono.clear();
    let scale = 1.0 / width as f32;
    mono.extend(
        input
            .chunks_exact(width)
            .map(|samples| samples.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() * scale),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn integer_formats_center_silence_and_discard_partial_interleaved_frames() {
        let mut v = vec![7.0];
        downmix(&[0u16, 32768, 65535], 1, &mut v);
        assert_eq!(v, [-1.0, 0.0, 32767.0 / 32768.0]);
        downmix(&[-16384i16, 16384, 1], 2, &mut v);
        assert_eq!(v, [0.]);
        downmix(&[i32::MIN, 0], 2, &mut v);
        assert_eq!(v, [-0.5]);
    }
}
