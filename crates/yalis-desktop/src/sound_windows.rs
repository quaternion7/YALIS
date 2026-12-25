use super::Event;
use std::io;
use windows_sys::Win32::Media::Audio::*;

pub(super) struct Player {
    waves: [Vec<u8>; 5],
}
impl Player {
    pub(super) fn new() -> io::Result<Self> {
        Ok(Self {
            waves: Default::default(),
        })
    }
    pub(super) fn set_samples(&mut self, waves: [Vec<u8>; 5]) -> io::Result<()> {
        self.waves = waves;
        Ok(())
    }
    pub(super) fn play(&mut self, event: Event) -> io::Result<()> {
        let index = match event {
            Event::Connect => 0,
            Event::Disconnect => 1,
            Event::Switch => 2,
            Event::EdgesOn => 3,
            Event::EdgesOff => 4,
        };
        if self.waves[index].is_empty() {
            return Err(io::Error::other("Event sound samples are not prepared"));
        }
        // SAFETY: SND_MEMORY reads an owned complete PCM WAV. Synchronous
        // playback stays on the dedicated audio thread and uses System Sounds.
        if unsafe {
            PlaySoundW(
                self.waves[index].as_ptr().cast(),
                std::ptr::null_mut(),
                SND_MEMORY | SND_SYNC | SND_NODEFAULT | SND_SYSTEM,
            )
        } == 0
        {
            return Err(io::Error::other("Windows event sound playback unavailable"));
        }
        Ok(())
    }
}
