//! Receiver-local attenuation. File polling never runs on media/device threads.
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

pub const FILE: &str = "receive-level.json";
pub const UNITY: u8 = 100;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Level {
    pub percent: u8,
}
impl Level {
    pub fn read(path: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(129)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > 128 {
            return None;
        }
        let value: Self = serde_json::from_slice(&bytes).ok()?;
        (value.percent <= UNITY).then_some(value)
    }
}
pub struct Watch {
    pub value: Arc<AtomicU8>,
    stop: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}
impl Watch {
    pub fn start(profile: &Path) -> Self {
        let path: PathBuf = profile.join(FILE);
        let value = Arc::new(AtomicU8::new(
            Level::read(&path).map_or(UNITY, |l| l.percent),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let current = value.clone();
        let ended = stop.clone();
        let task = std::thread::spawn(move || {
            let mut changed = None;
            while !ended.load(Ordering::Acquire) {
                let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                if stamp.is_some() && stamp != changed {
                    if let Some(level) = Level::read(&path) {
                        current.store(level.percent, Ordering::Release);
                    }
                    changed = stamp;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        Self {
            value,
            stop,
            task: Some(task),
        }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}
pub struct Gain {
    current: f32,
    target: f32,
    step: f32,
    remaining: usize,
}
impl Gain {
    pub fn new(percent: u8) -> Self {
        let gain = percent.min(UNITY) as f32 / UNITY as f32;
        Self {
            current: gain,
            target: gain,
            step: 0.0,
            remaining: 0,
        }
    }
    pub fn apply(&mut self, frame: &mut [f32], channels: usize, percent: u8) {
        let target = percent.min(UNITY) as f32 / UNITY as f32;
        if target != self.target {
            self.target = target;
            self.remaining = 240; // Five milliseconds at 48 kHz.
            self.step = (target - self.current) / self.remaining as f32;
        }
        for samples in frame.chunks_exact_mut(channels) {
            if self.remaining > 0 {
                self.current += self.step;
                self.remaining -= 1;
                if self.remaining == 0 {
                    self.current = self.target;
                }
            }
            for sample in samples {
                *sample *= self.current;
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn attenuation_is_local_stereo_balanced_and_ramped() {
        let mut first = Gain::new(100);
        let mut other = Gain::new(100);
        let mut frame = vec![1.0; 960];
        first.apply(&mut frame, 2, 50);
        assert!(frame[0] < 1.0 && frame[0] > 0.99);
        assert!(frame.chunks_exact(2).all(|s| s[0] == s[1]));
        assert!(frame.windows(2).all(|s| s[1] <= s[0]));
        assert_eq!(frame[958], 0.5);
        let mut untouched = vec![1.0; 480];
        other.apply(&mut untouched, 1, 100);
        assert!(untouched.iter().all(|v| *v == 1.0));
        first.apply(&mut frame, 2, 0);
        assert_eq!(frame[958], 0.0);
    }
    #[test]
    fn file_changes_apply_without_reopening_media_and_corruption_retains_level() {
        let mut id = [0; 16];
        getrandom::fill(&mut id).unwrap();
        let path =
            std::env::temp_dir().join(format!("yalis-level-{:032x}", u128::from_ne_bytes(id)));
        std::fs::create_dir_all(&path).unwrap();
        let file = path.join(FILE);
        std::fs::write(&file, b"{\"percent\":0}").unwrap();
        let watch = Watch::start(&path);
        assert_eq!(watch.value.load(Ordering::Acquire), 0);
        std::fs::write(&file, b"{\"percent\":40}").unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while watch.value.load(Ordering::Acquire) != 40 && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(watch.value.load(Ordering::Acquire), 40);
        std::fs::write(&file, b"{\"percent\":101}").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(watch.value.load(Ordering::Acquire), 40);
        std::fs::remove_file(&file).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(watch.value.load(Ordering::Acquire), 40);
        drop(watch);
        std::fs::remove_dir_all(path).unwrap();
    }
}
