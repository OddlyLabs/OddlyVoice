//! Bound scratch space to one FFT input block and one speech frame.
use crate::AudioFrame;
use anyhow::{Result, ensure};
use rubato::{FftFixedIn, Resampler};
use std::sync::Arc;

const HZ: usize = 16_000;
pub const FRAME: usize = HZ / 50;

pub(super) fn to_i16(value: f32) -> i16 {
    (value.clamp(-1., 1.) * f32::from(i16::MAX)) as i16
}

/// Display range is -50 to -10 dBFS. Compute power before taking the log.
pub fn level(pcm: &[i16]) -> f32 {
    if pcm.is_empty() {
        return 0.0;
    }
    let power = pcm.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>()
        / (pcm.len() as f64 * 32768.0_f64.powi(2));
    ((power.log10() + 5.) / 4.).clamp(0., 1.) as f32
}

struct Packet {
    samples: [i16; FRAME],
    used: usize,
}
impl Packet {
    fn append(&mut self, mut input: &[f32], out: &mut impl FnMut(AudioFrame)) {
        while !input.is_empty() {
            let count = input.len().min(FRAME - self.used);
            let (part, rest) = input.split_at(count);
            for (dest, &value) in self.samples[self.used..].iter_mut().zip(part) {
                *dest = to_i16(value);
            }
            self.used += count;
            input = rest;
            if self.used == FRAME {
                out(Arc::from(self.samples));
                self.used = 0;
            }
        }
    }
}

struct RateConverter {
    filter: FftFixedIn<f32>,
    block: Vec<f32>,
    output: Vec<Vec<f32>>,
    dirty: bool,
}
impl RateConverter {
    fn convert(&mut self, packet: &mut Packet, emit: &mut impl FnMut(AudioFrame)) {
        let written = self
            .filter
            .process_into_buffer(&[self.block.as_slice()], &mut self.output, None)
            .expect("mono buffers sized by the active resampler")
            .1;
        packet.append(&self.output[0][..written], emit);
        self.block.clear();
    }
}

/// Accept arbitrary mono callback sizes and deliver 20 ms of PCM16 at a time.
pub struct Framer {
    packet: Packet,
    rate: Option<RateConverter>,
}
impl Framer {
    pub fn new(rate: u32) -> Result<Self> {
        ensure!(rate > 0, "麦克风采样率不能为零");
        let hz = rate as usize;
        let rate = if hz == HZ {
            None
        } else {
            let filter = FftFixedIn::new(hz, HZ, (hz / 100).max(1), 1, 1)?;
            Some(RateConverter {
                block: Vec::with_capacity(filter.input_frames_max()),
                output: filter.output_buffer_allocate(true),
                filter,
                dirty: false,
            })
        };
        Ok(Self {
            packet: Packet {
                samples: [0; FRAME],
                used: 0,
            },
            rate,
        })
    }
    pub fn push_each(&mut self, mut input: &[f32], mut emit: impl FnMut(AudioFrame)) {
        let Some(stage) = &mut self.rate else {
            return self.packet.append(input, &mut emit);
        };
        while !input.is_empty() {
            let n = stage.filter.input_frames_next();
            let (part, rest) = input.split_at((n - stage.block.len()).min(input.len()));
            stage.block.extend_from_slice(part);
            stage.dirty = true;
            input = rest;
            if stage.block.len() == n {
                stage.convert(&mut self.packet, &mut emit);
            }
        }
    }

    pub fn flush(&mut self) -> Vec<AudioFrame> {
        let mut frames = Vec::new();
        if let Some(stage) = &mut self.rate
            && std::mem::take(&mut stage.dirty)
        {
            // A partial block must first be completed. Drain the FFT overlap separately.
            let rounds = 1 + usize::from(!stage.block.is_empty());
            for _ in 0..rounds {
                stage.block.resize(stage.filter.input_frames_next(), 0.);
                stage.convert(&mut self.packet, &mut |f| frames.push(f));
            }
            stage.filter.reset();
        }
        let filled = std::mem::take(&mut self.packet.used);
        if filled != 0 {
            self.packet.samples[filled..].fill(0);
            frames.push(Arc::from(self.packet.samples));
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn next_utterance_starts_with_empty_filter_and_packet() {
        assert!(Framer::new(0).is_err());
        for hz in [16000, 22050, 44100, 48000] {
            let mut f = Framer::new(hz).unwrap();
            f.push_each(&[1.; 991], |_| {});
            f.flush();
            let mut quiet = vec![];
            f.push_each(&[0.; 1024], |x| quiet.push(x));
            quiet.extend(f.flush());
            assert!(!quiet.is_empty());
            assert!(quiet.iter().all(|x| x.iter().all(|s| *s == 0)), "rate {hz}");
        }
    }
}
