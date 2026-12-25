//! Optional desktop feedback. Audio never runs on an input or UI thread.
use crate::preferences::{Preferences, SoundPack};
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use yalis_service::{DesktopStatus, EventLog};

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
#[path = "sound_linux.rs"]
mod platform;
#[cfg(windows)]
#[allow(unsafe_code)]
#[path = "sound_windows.rs"]
mod platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Event {
    Connect,
    Disconnect,
    Switch,
    EdgesOn,
    EdgesOff,
}
impl Event {
    pub(super) fn wave(self, pack: SoundPack) -> &'static [u8] {
        match (pack, self) {
            (_, Self::EdgesOn) => include_bytes!("../../../assets/sounds/edge-on.wav"),
            (_, Self::EdgesOff) => include_bytes!("../../../assets/sounds/edge-off.wav"),
            (SoundPack::Soft, Self::Connect) => {
                include_bytes!("../../../assets/sounds/connect.wav")
            }
            (SoundPack::Soft, Self::Disconnect) => {
                include_bytes!("../../../assets/sounds/disconnect.wav")
            }
            (SoundPack::Soft, Self::Switch) => include_bytes!("../../../assets/sounds/switch.wav"),
            (SoundPack::Pebble, Self::Connect) => {
                include_bytes!("../../../assets/sounds/pebble/connect.wav")
            }
            (SoundPack::Pebble, Self::Disconnect) => {
                include_bytes!("../../../assets/sounds/pebble/disconnect.wav")
            }
            (SoundPack::Pebble, Self::Switch) => {
                include_bytes!("../../../assets/sounds/pebble/switch.wav")
            }
            (SoundPack::Vector, Self::Connect) => {
                include_bytes!("../../../assets/sounds/vector/connect.wav")
            }
            (SoundPack::Vector, Self::Disconnect) => {
                include_bytes!("../../../assets/sounds/vector/disconnect.wav")
            }
            (SoundPack::Vector, Self::Switch) => {
                include_bytes!("../../../assets/sounds/vector/switch.wav")
            }
            (SoundPack::Echo, Self::Connect) => {
                include_bytes!("../../../assets/sounds/echo/connect.wav")
            }
            (SoundPack::Echo, Self::Disconnect) => {
                include_bytes!("../../../assets/sounds/echo/disconnect.wav")
            }
            (SoundPack::Echo, Self::Switch) => {
                include_bytes!("../../../assets/sounds/echo/switch.wav")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mix {
    volume: u8,
    pack: SoundPack,
    switch_slot: u8,
}
impl From<&Preferences> for Mix {
    fn from(prefs: &Preferences) -> Self {
        Self {
            volume: prefs.sound_volume,
            pack: prefs.sound_pack,
            switch_slot: 1,
        }
    }
}
impl Mix {
    fn samples(self) -> std::io::Result<[Vec<u8>; 5]> {
        Ok([
            scaled_wave(Event::Connect.wave(self.pack), self.volume)?,
            scaled_wave(Event::Disconnect.wave(self.pack), self.volume)?,
            pitched_wave(Event::Switch.wave(self.pack), self.volume, self.switch_slot)?,
            scaled_wave(Event::EdgesOn.wave(self.pack), self.volume)?,
            scaled_wave(Event::EdgesOff.wave(self.pack), self.volume)?,
        ])
    }
}

/// Stable zero-based selector slots: 0.80, 1.00, 1.20, ... . Unavailable
/// devices retain their slot; adding a device never retunes existing ones.
fn pitched_wave(wave: &[u8], volume: u8, slot: u8) -> std::io::Result<Vec<u8>> {
    let original = scaled_wave(wave, volume)?;
    if slot == 1 {
        return Ok(original);
    }
    let factor = 0.8 + 0.2 * f64::from(slot);
    let samples = &original[44..];
    let count = samples.len() / 2;
    let length = (count as f64 / factor).round() as usize;
    let mut output = original[..44].to_vec();
    let sample = |i: usize| {
        let i = i.min(count.saturating_sub(1)) * 2;
        f64::from(i16::from_le_bytes([samples[i], samples[i + 1]]))
    };
    for i in 0..length {
        let position = i as f64 * factor;
        let left = position.floor() as usize;
        let fraction = position.fract();
        let value = sample(left) * (1.0 - fraction) + sample(left + 1) * fraction;
        output.extend_from_slice(&(value.round() as i16).to_le_bytes());
    }
    let size = output.len() as u32;
    output[4..8].copy_from_slice(&(size - 8).to_le_bytes());
    output[40..44].copy_from_slice(&(size - 44).to_le_bytes());
    Ok(output)
}

fn target_key(target: &yalis_service::interactions::DeviceTarget) -> &str {
    use yalis_service::interactions::DeviceTarget;
    match target {
        DeviceTarget::Host => "host",
        DeviceTarget::Peer(id) => id,
    }
}
fn switch_slot(status: Option<&DesktopStatus>) -> u8 {
    status
        .and_then(|s| s.multi.as_ref()?.roster.as_ref())
        .and_then(|roster| {
            roster
                .entries
                .iter()
                .position(|d| Some(&d.target) == roster.focused.as_ref())
        })
        .and_then(|i| u8::try_from(i).ok())
        .unwrap_or(1)
}

/// Embedded samples use canonical mono 48 kHz, signed 16-bit PCM WAV. Scale
/// only sample bytes, preserving exactly the existing amplitude at 40%.
fn scaled_wave(wave: &[u8], volume: u8) -> std::io::Result<Vec<u8>> {
    if volume > 100
        || wave.len() < 44
        || &wave[..4] != b"RIFF"
        || &wave[8..16] != b"WAVEfmt "
        || wave[16..24] != [16, 0, 0, 0, 1, 0, 1, 0]
        || wave[24..28] != 48000_u32.to_le_bytes()
        || wave[34..40] != [16, 0, b'd', b'a', b't', b'a']
        || u32::from_le_bytes(wave[4..8].try_into().unwrap()) as usize != wave.len() - 8
        || u32::from_le_bytes(wave[40..44].try_into().unwrap()) as usize != wave.len() - 44
        || !(wave.len() - 44).is_multiple_of(2)
    {
        return Err(std::io::Error::other(
            "Invalid embedded event sound or volume",
        ));
    }
    let mut scaled = wave.to_vec();
    for sample in scaled[44..].chunks_exact_mut(2) {
        let value = i32::from(i16::from_le_bytes([sample[0], sample[1]])) * i32::from(volume) / 40;
        sample
            .copy_from_slice(&(value.clamp(i16::MIN as i32, i16::MAX as i32) as i16).to_le_bytes());
    }
    Ok(scaled)
}

#[derive(Default)]
struct Changes {
    initialized: bool,
    connected: bool,
    route: Option<String>,
    edges: BTreeMap<String, bool>,
}
impl Changes {
    fn observe(&mut self, status: Option<&DesktopStatus>) -> Option<Event> {
        let connected = status.is_some_and(|s| s.phase == "Connected");
        let route = status.and_then(|s| {
            let fallback = s.focus_key()?;
            Some(
                s.multi
                    .as_ref()
                    .and_then(|m| m.roster.as_ref())
                    .and_then(|r| r.focused.as_ref())
                    .map_or(fallback, |t| target_key(t).into()),
            )
        });
        let mut edge_event = None;
        if connected {
            if let Some(roster) = status.and_then(|s| s.multi.as_ref()?.roster.as_ref()) {
                self.edges.retain(|key, _| {
                    roster.entries.iter().any(|d| {
                        d.ready && d.capabilities.edges.is_some() && target_key(&d.target) == key
                    })
                });
                for device in &roster.entries {
                    if device.ready
                        && let Some(edges) = device.capabilities.edges
                    {
                        let previous = self
                            .edges
                            .insert(target_key(&device.target).into(), edges.enabled);
                        if self.connected && previous.is_some_and(|value| value != edges.enabled) {
                            edge_event = Some(if edges.enabled {
                                Event::EdgesOn
                            } else {
                                Event::EdgesOff
                            });
                        }
                    }
                }
            }
        } else {
            self.edges.clear();
        }
        if !self.initialized {
            // Establish a baseline, including a tray opened on an active link.
            // An unavailable first poll is not an observed connection event.
            if status.is_some() {
                self.initialized = true;
                self.connected = connected;
                self.route = route;
            }
            return None;
        }
        if connected != self.connected {
            self.connected = connected;
            self.route = route;
            return Some(if connected {
                Event::Connect
            } else {
                Event::Disconnect
            });
        }
        if let Some(route) = route {
            let switched = self
                .route
                .as_ref()
                .is_some_and(|previous| previous != &route);
            self.route = Some(route);
            if switched {
                return Some(Event::Switch);
            }
        }
        edge_event
    }
}

pub struct Sounds {
    changes: Changes,
    send: mpsc::SyncSender<(u64, Event, Mix)>,
    gate: Arc<AtomicU64>,
    mix: Mix,
}
impl Sounds {
    pub fn start(log: Option<EventLog>, prefs: &Preferences) -> Self {
        let (send, receive) = mpsc::sync_channel::<(u64, Event, Mix)>(1);
        let gate = Arc::new(AtomicU64::new(u64::from(
            prefs.event_sounds && prefs.sound_volume > 0,
        )));
        let worker_gate = gate.clone();
        std::thread::spawn(move || {
            let mut backend = match platform::Player::new() {
                Ok(backend) => backend,
                Err(error) => {
                    if let Some(log) = &log {
                        log.event("sound_unavailable", error.to_string());
                    }
                    return;
                }
            };
            let mut reported = false;
            let mut loaded = None;
            while let Ok((generation, event, mix)) = receive.recv() {
                if worker_gate.load(Ordering::Acquire) != generation {
                    continue;
                }
                let result = (|| {
                    if loaded != Some(mix) {
                        backend.set_samples(mix.samples()?)?;
                        loaded = Some(mix);
                    }
                    // A preference may have changed during cache preparation.
                    if worker_gate.load(Ordering::Acquire) == generation {
                        backend.play(event)?;
                    }
                    Ok::<_, std::io::Error>(())
                })();
                if let Err(error) = result {
                    if !reported && let Some(log) = &log {
                        log.event("sound_failed", error.to_string());
                    }
                    reported = true;
                }
            }
        });
        Self {
            changes: Changes::default(),
            send,
            gate,
            mix: Mix::from(prefs),
        }
    }
    pub fn configure(&mut self, prefs: &Preferences) {
        let mix = Mix::from(prefs);
        let enabled = prefs.event_sounds && mix.volume > 0;
        let old = self.gate.load(Ordering::Acquire);
        if old & 1 != u64::from(enabled) || self.mix != mix {
            // Invalidate queued tones as well as future ones. Re-enabling
            // feedback must never replay transitions observed while muted.
            self.gate.store(
                (old.wrapping_add(2) & !1) | u64::from(enabled),
                Ordering::Release,
            );
        }
        self.mix = mix;
    }
    pub fn observe(&mut self, status: Option<&DesktopStatus>) {
        let generation = self.gate.load(Ordering::Acquire);
        if let Some(event) = self.changes.observe(status)
            && generation & 1 != 0
        {
            // Brief feedback may be skipped under audio pressure. Never block
            // status updates, queue a growing backlog or affect input routing.
            let mut mix = self.mix;
            if event == Event::Switch {
                mix.switch_slot = switch_slot(status);
            }
            let _ = self.send.try_send((generation, event, mix));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yalis_service::{ConfiguredRole, RepeatSettings, Settings, SwitchKey};

    fn status(phase: &str, route: &str) -> DesktopStatus {
        let mut state = DesktopStatus::idle(Settings {
            schema_version: 1,
            role: ConfiguredRole::Client,
            start_automatically: false,
            connect_automatically: false,
            repeat: RepeatSettings::System {},
            switch: vec![SwitchKey {
                page: 7,
                usage: 0x45,
            }],
            peer: None,
        });
        state.phase = phase.into();
        state.route = route.into();
        state
    }

    fn multi_status() -> DesktopStatus {
        use yalis_service::{MultiDeviceStatus, interactions::*, multi_peer::MultiPeerSettings};
        let mut s = status("Connected", "Client");
        let settings = &s.settings;
        s.multi = Some(MultiDeviceStatus {
            shortcut_receipt: None,
            links: None,
            settings: MultiPeerSettings {
                schema_version: 2,
                role: settings.role,
                start_automatically: false,
                connect_automatically: false,
                repeat: settings.repeat,
                switch: settings.switch.clone(),
                peers: vec![],
                cycle_order: vec![],
            },
            runtime: None,
            wanted: vec![],
            roster: Some(DeviceRoster {
                scope: InteractionScope {
                    run: [1; 16],
                    revision: 1,
                    selection: 0,
                },
                receiver: DeviceTarget::Host,
                focused: Some(DeviceTarget::Host),
                entries: (0..3)
                    .map(|i| DeviceEntry {
                        target: if i == 0 {
                            DeviceTarget::Host
                        } else {
                            DeviceTarget::Peer(format!("{i:032x}"))
                        },
                        label: format!("Device {i}"),
                        ready: true,
                        capabilities: UiCapabilities {
                            edges: Some(EdgeControl {
                                enabled: true,
                                shortcut: None,
                            }),
                            ..Default::default()
                        },
                    })
                    .collect(),
            }),
        });
        s
    }

    #[test]
    fn pitch_uses_full_stable_order_and_resampled_wavs_keep_valid_headers() {
        let mut s = multi_status();
        for index in 0..3 {
            let r = s.multi.as_mut().unwrap().roster.as_mut().unwrap();
            r.entries[1].ready = false;
            r.focused = Some(r.entries[index].target.clone());
            assert_eq!(switch_slot(Some(&s)), index as u8);
        }
        for pack in SoundPack::ALL {
            let original = Event::Switch.wave(pack);
            for (slot, factor) in [(0, 0.8), (1, 1.0), (2, 1.2), (16, 4.0)] {
                let wave = pitched_wave(original, 40, slot).unwrap();
                assert_eq!(
                    wave.len(),
                    44 + 2 * (((original.len() - 44) / 2) as f64 / factor).round() as usize
                );
                assert_eq!(scaled_wave(&wave, 40).unwrap(), wave);
                if slot == 1 {
                    assert_eq!(wave, original);
                }
            }
        }
    }

    #[test]
    fn edge_cues_follow_confirmed_per_device_state_not_focus_and_reconnects() {
        let mut changes = Changes::default();
        let mut s = multi_status();
        assert_eq!(changes.observe(Some(&s)), None);
        s.multi.as_mut().unwrap().roster.as_mut().unwrap().entries[0]
            .capabilities
            .edges
            .as_mut()
            .unwrap()
            .enabled = false;
        assert_eq!(changes.observe(Some(&s)), Some(Event::EdgesOff));
        assert_eq!(changes.observe(Some(&s)), None);
        let r = s.multi.as_mut().unwrap().roster.as_mut().unwrap();
        r.focused = Some(r.entries[1].target.clone());
        assert_eq!(changes.observe(Some(&s)), Some(Event::Switch));
        assert_eq!(changes.observe(Some(&s)), None);
        s.multi.as_mut().unwrap().roster.as_mut().unwrap().entries[0].ready = false;
        assert_eq!(changes.observe(Some(&s)), None);
        let d = &mut s.multi.as_mut().unwrap().roster.as_mut().unwrap().entries[0];
        d.ready = true;
        d.capabilities.edges.as_mut().unwrap().enabled = true;
        assert_eq!(changes.observe(Some(&s)), None); // Reconnect establishes a new baseline.
        s.multi.as_mut().unwrap().roster.as_mut().unwrap().entries[0]
            .capabilities
            .edges
            .as_mut()
            .unwrap()
            .enabled = false;
        assert_eq!(changes.observe(Some(&s)), Some(Event::EdgesOff));
    }

    #[test]
    fn startup_and_duplicate_polls_are_silent() {
        let mut changes = Changes::default();
        assert_eq!(changes.observe(None), None);
        assert_eq!(changes.observe(Some(&status("Connected", "Client"))), None);
        assert_eq!(changes.observe(Some(&status("Connected", "Client"))), None);
    }

    #[test]
    fn intermediate_route_states_do_not_duplicate_or_invent_switches() {
        let mut changes = Changes::default();
        changes.observe(Some(&status("Connected", "Host")));
        assert_eq!(
            changes.observe(Some(&status("Connected", "Switching"))),
            None
        );
        assert_eq!(changes.observe(Some(&status("Connected", "Host"))), None);
        changes.observe(Some(&status("Connected", "Switching")));
        assert_eq!(
            changes.observe(Some(&status("Connected", "Client"))),
            Some(Event::Switch)
        );
        assert_eq!(changes.observe(Some(&status("Connected", "Client"))), None);
    }

    #[test]
    fn recovery_and_reconnect_each_signal_once_without_a_false_switch() {
        let mut changes = Changes::default();
        changes.observe(Some(&status("Connected", "Client")));
        assert_eq!(
            changes.observe(Some(&status("Recovering", "Host"))),
            Some(Event::Disconnect)
        );
        assert_eq!(changes.observe(None), None);
        assert_eq!(changes.observe(Some(&status("Connecting", "Host"))), None);
        assert_eq!(
            changes.observe(Some(&status("Connected", "Host"))),
            Some(Event::Connect)
        );
    }

    #[test]
    fn muting_discards_transitions_and_invalidates_queued_tones() {
        let (send, receive) = mpsc::sync_channel(1);
        let mut prefs = Preferences::default();
        let mut sounds = Sounds {
            changes: Changes::default(),
            send,
            gate: Arc::new(AtomicU64::new(1)),
            mix: Mix::from(&prefs),
        };
        sounds.observe(Some(&status("Connected", "Host")));
        sounds.observe(Some(&status("Connected", "Client")));
        prefs.event_sounds = false;
        sounds.configure(&prefs);
        let (queued_generation, _, _) = receive.try_recv().unwrap();
        assert_ne!(queued_generation, sounds.gate.load(Ordering::Acquire));
        sounds.observe(Some(&status("Disconnected", "Host")));
        sounds.observe(Some(&status("Connected", "Host")));
        assert!(receive.try_recv().is_err());
        prefs.event_sounds = true;
        sounds.configure(&prefs);
        sounds.observe(Some(&status("Connected", "Host")));
        assert!(receive.try_recv().is_err());
        sounds.observe(Some(&status("Connected", "Client")));
        assert_eq!(receive.try_recv().unwrap().1, Event::Switch);
    }

    #[test]
    fn volume_preserves_default_and_scales_only_pcm_samples_without_clipping() {
        for pack in SoundPack::ALL {
            for event in [
                Event::Connect,
                Event::Disconnect,
                Event::Switch,
                Event::EdgesOn,
                Event::EdgesOff,
            ] {
                let original = event.wave(pack);
                assert_eq!(scaled_wave(original, 40).unwrap(), original);
                let muted = scaled_wave(original, 0).unwrap();
                assert_eq!(&muted[..44], &original[..44]);
                assert!(muted[44..].iter().all(|s| *s == 0));
                let full = scaled_wave(original, 100).unwrap();
                assert_eq!(&full[..44], &original[..44]);
                for (before, after) in original[44..]
                    .chunks_exact(2)
                    .zip(full[44..].chunks_exact(2))
                {
                    let before = i32::from(i16::from_le_bytes(before.try_into().unwrap()));
                    let after = i32::from(i16::from_le_bytes(after.try_into().unwrap()));
                    assert_eq!(after, before * 100 / 40);
                    assert!(after.abs() < i16::MAX as i32);
                }
                assert!(scaled_wave(original, 101).is_err());
                assert!(scaled_wave(&original[..43], 40).is_err());
            }
        }
    }

    #[test]
    fn sound_changes_invalidate_old_mix_and_never_replay_while_at_zero() {
        let (send, receive) = mpsc::sync_channel(1);
        let mut prefs = Preferences::default();
        let mut sounds = Sounds {
            changes: Changes::default(),
            send,
            gate: Arc::new(AtomicU64::new(1)),
            mix: Mix::from(&prefs),
        };
        sounds.observe(Some(&status("Connected", "Host")));
        sounds.observe(Some(&status("Connected", "Client")));
        let old = receive.try_recv().unwrap().0;
        prefs.sound_volume = 80;
        prefs.sound_pack = SoundPack::Pebble;
        sounds.configure(&prefs);
        assert_ne!(old, sounds.gate.load(Ordering::Acquire));
        sounds.observe(Some(&status("Connected", "Host")));
        let (_, _, mix) = receive.try_recv().unwrap();
        assert_eq!(
            mix,
            Mix {
                volume: 80,
                pack: SoundPack::Pebble,
                switch_slot: 1,
            }
        );
        prefs.sound_volume = 0;
        sounds.configure(&prefs);
        sounds.observe(Some(&status("Connected", "Client")));
        assert!(receive.try_recv().is_err());
        prefs.sound_volume = 40;
        sounds.configure(&prefs);
        sounds.observe(Some(&status("Connected", "Client")));
        assert!(receive.try_recv().is_err());
    }

    #[test]
    #[ignore = "Plays the selected quiet switch tone on the native user audio backend"]
    fn native_switch_tone_request_is_accepted() {
        let mut player = platform::Player::new().unwrap();
        player
            .set_samples(Mix::from(&Preferences::default()).samples().unwrap())
            .unwrap();
        player.play(Event::Switch).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
