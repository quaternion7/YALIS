//! Small elastic clock bridges. Resampling runs on workers, never in callbacks.
use crate::{FRAME, Result};
use rtrb::{Consumer, Producer};
use rubato::{
    Resampler, SincFixedIn, SincFixedOut, SincInterpolationParameters, SincInterpolationType,
    WindowFunction,
};

pub const CAPACITY: usize = FRAME * 12;
pub const CUSHION: usize = FRAME * 3;
const MAX_PPM: f64 = 2_000.0;

fn parameters() -> SincInterpolationParameters {
    SincInterpolationParameters {
        sinc_len: 64,
        f_cutoff: 0.90,
        interpolation: SincInterpolationType::Cubic,
        oversampling_factor: 128,
        window: WindowFunction::BlackmanHarris2,
    }
}

/// Queue feedback controls a small output/input ratio correction. Filtering,
/// anti-windup and slew limiting keep callback/timer bursts out of the pitch.
#[derive(Default)]
pub struct Drift {
    filtered: f64,
    integral: f64,
    ppm: f64,
}
impl Drift {
    pub fn update(&mut self, queued: usize, target: usize) -> f64 {
        let error = (queued as f64 - target as f64) / FRAME as f64;
        self.filtered += 0.01 * (error - self.filtered);
        self.integral = (self.integral + self.filtered * 0.5).clamp(-MAX_PPM, MAX_PPM);
        let wanted = (-self.filtered * 1_000.0 - self.integral).clamp(-MAX_PPM, MAX_PPM);
        self.ppm += (wanted - self.ppm).clamp(-10.0, 10.0);
        1.0 + self.ppm / 1_000_000.0
    }
    pub fn ppm(&self) -> i64 {
        self.ppm.round() as i64
    }
}

pub struct Capture {
    resampler: SincFixedOut<f32>,
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
    drift: Drift,
    running: bool,
}
impl Capture {
    pub fn new(channels: usize) -> Result<Self> {
        let resampler = SincFixedOut::new(1.0, 1.003, parameters(), FRAME, channels)?;
        let input = resampler.input_buffer_allocate(true);
        let output = resampler.output_buffer_allocate(true);
        Ok(Self {
            resampler,
            input,
            output,
            drift: Drift::default(),
            running: false,
        })
    }
    pub fn reset(&mut self) {
        self.resampler.reset();
        self.drift = Drift::default();
        self.running = false;
    }
    pub fn running(&self) -> bool {
        self.running
    }
    pub fn ppm(&self) -> i64 {
        self.drift.ppm()
    }
    /// None means rebuffer without consuming a partial device block.
    pub fn read(&mut self, ring: &mut Consumer<[f32; 2]>) -> Result<Option<Vec<f32>>> {
        let queued = ring.slots();
        if !self.running {
            if queued < CUSHION {
                return Ok(None);
            }
            self.running = true;
        }
        let ratio = self.drift.update(queued, CUSHION);
        self.resampler.set_resample_ratio(ratio, true)?;
        let needed = self.resampler.input_frames_next();
        if queued < needed {
            self.reset();
            return Ok(None);
        }
        for n in 0..needed {
            // Only this worker consumes the SPSC ring, so slots cannot shrink.
            let pair = ring
                .pop()
                .map_err(|_| crate::invalid("Capture queue changed unexpectedly"))?;
            for (channel, &sample) in self.input.iter_mut().zip(&pair) {
                channel[n] = sample;
            }
        }
        self.resampler
            .process_into_buffer(&self.input, &mut self.output, None)?;
        let mut result = Vec::with_capacity(FRAME * self.output.len());
        for n in 0..FRAME {
            for channel in &self.output {
                result.push(channel[n]);
            }
        }
        Ok(Some(result))
    }
}

pub struct Playback {
    resampler: SincFixedIn<f32>,
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
    drift: Drift,
}
impl Playback {
    pub fn new(channels: usize) -> Result<Self> {
        let resampler = SincFixedIn::new(1.0, 1.003, parameters(), FRAME, channels)?;
        let input = resampler.input_buffer_allocate(true);
        let output = resampler.output_buffer_allocate(true);
        Ok(Self {
            resampler,
            input,
            output,
            drift: Drift::default(),
        })
    }
    pub fn reset(&mut self) {
        self.resampler.reset();
        self.drift = Drift::default();
    }
    pub fn ppm(&self) -> i64 {
        self.drift.ppm()
    }
    pub fn write(
        &mut self,
        frame: &[f32],
        channels: usize,
        native: usize,
        ring: &mut Producer<[f32; 2]>,
        running: bool,
    ) -> Result<usize> {
        let queued = ring.buffer().capacity() - ring.slots();
        let ratio = if running {
            // Observe before enqueue: retain two frames behind the next one.
            self.drift.update(queued, CUSHION - FRAME)
        } else {
            1.0
        };
        self.resampler.set_resample_ratio(ratio, true)?;
        for (n, samples) in frame.chunks_exact(channels).enumerate() {
            let left = samples[0];
            let right = if channels == 2 { samples[1] } else { left };
            self.input[0][n] = if native == 1 {
                (left + right) * 0.5
            } else {
                left
            };
            if native == 2 {
                self.input[1][n] = right;
            }
        }
        let (_, count) = self
            .resampler
            .process_into_buffer(&self.input, &mut self.output, None)?;
        let mut dropped = 0;
        for n in 0..count {
            let pair = [
                self.output[0][n],
                if native == 2 { self.output[1][n] } else { 0.0 },
            ];
            if ring.push(pair).is_err() {
                dropped += native;
            }
        }
        Ok(dropped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drift_control_converges_without_hard_sample_slips() {
        for device_ppm in [-1_000.0, 1_000.0] {
            let mut drift = Drift::default();
            let mut queued = CUSHION as f64;
            let mut previous = 0;
            // Ten simulated minutes; a fixed consumer would drift by 600 ms.
            for _ in 0..60_000 {
                queued += FRAME as f64 * (1.0 + device_ppm / 1_000_000.0);
                let ratio = drift.update(queued.round() as usize, CUSHION + FRAME);
                queued -= FRAME as f64 / ratio;
                assert!((FRAME as f64..(FRAME * 6) as f64).contains(&queued));
                assert!((drift.ppm() - previous).abs() <= 11);
                assert!(drift.ppm().abs() <= MAX_PPM as i64);
                previous = drift.ppm();
            }
            assert!((drift.ppm() as f64 + device_ppm).abs() < 10.0);
            assert!((queued - CUSHION as f64).abs() < 4.0);
        }
    }

    #[test]
    fn capture_survives_coarse_ticks_and_device_clock_skew() {
        for skew in [-800.0, 800.0] {
            let (mut producer, mut consumer) = rtrb::RingBuffer::new(CAPACITY);
            let mut capture = Capture::new(2).unwrap();
            let mut generated = 0;
            let mut next = 0;
            let mut started = false;
            let mut measured = 0;
            // Real resampling, two simulated minutes, 15.625 ms worker wakes.
            for wake in 0..7_680_u64 {
                let us = wake * 15_625;
                let total = (us as f64 * 0.048 * (1.0 + skew / 1_000_000.0)) as u64;
                while generated < total {
                    let v =
                        (generated as f32 * std::f32::consts::TAU * 440.0 / 48_000.0).sin() * 0.02;
                    producer.push([v, -v]).unwrap();
                    generated += 1;
                }
                let slot = us / 10_000;
                for _ in next..=slot {
                    if let Some(frame) = capture.read(&mut consumer).unwrap() {
                        started = true;
                        assert!(frame.iter().all(|v| v.is_finite()));
                        assert!(frame.chunks_exact(2).all(|p| (p[0] + p[1]).abs() < 0.00001));
                        measured += 1;
                    } else {
                        assert!(!started, "capture reprime at {us} us, skew {skew}");
                    }
                }
                next = slot + 1;
                assert!(consumer.slots() < FRAME * 6);
            }
            assert!(measured > 11_900);
            assert!((capture.ppm() as f64 + skew).abs() < 300.0);
        }
    }
}
