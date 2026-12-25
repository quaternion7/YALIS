use serde::{Deserialize, Serialize};
use std::{io, time::Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub enum RepeatSettings {
    System {},
    Custom { delay_ms: u32, rate_hz: u16 },
}

impl Default for RepeatSettings {
    fn default() -> Self {
        Self::System {}
    }
}

impl RepeatSettings {
    pub fn validate(self) -> io::Result<()> {
        if let Self::Custom { delay_ms, rate_hz } = self {
            RepeatTiming::custom(delay_ms, rate_hz)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepeatTiming {
    delay_us: u64,
    interval_us: u64,
}

impl RepeatTiming {
    pub fn custom(delay_ms: u32, rate_hz: u16) -> io::Result<Self> {
        if !(1..=5000).contains(&delay_ms) || !(1..=1000).contains(&rate_hz) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Repeat timing out of range",
            ));
        }
        Ok(Self {
            delay_us: u64::from(delay_ms) * 1000,
            interval_us: 1_000_000 / u64::from(rate_hz),
        })
    }

    /// SPI keyboard delay is 0..3 (250..1000 ms), speed is 0..31
    /// (approximately 2.5..30 Hz). This interpolation follows documented ranges;
    /// it does not promise bit-exact hardware typematic or alter OS settings.
    pub fn windows(delay: u32, speed: u32) -> io::Result<Self> {
        if delay > 3 || speed > 31 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid Windows repeat settings",
            ));
        }
        let divisor = 31 + 11 * u64::from(speed);
        Ok(Self {
            delay_us: (u64::from(delay) + 1) * 250_000,
            interval_us: (12_400_000 + divisor / 2) / divisor,
        })
    }

    pub fn delay_us(self) -> u64 {
        self.delay_us
    }
    pub fn interval_us(self) -> u64 {
        self.interval_us
    }
}

pub trait Clock {
    fn now_us(&self) -> u64;
}

pub struct MonotonicClock(Instant);
impl Default for MonotonicClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}
impl Clock for MonotonicClock {
    fn now_us(&self) -> u64 {
        u64::try_from(self.0.elapsed().as_micros()).unwrap_or(u64::MAX)
    }
}
