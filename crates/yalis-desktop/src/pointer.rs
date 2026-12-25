//! Per-device settings for our uinput mouse. The desktop applies the gain.
#[path = "pointer_kwin.rs"]
mod kwin;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use x11rb::{
    connection::Connection,
    protocol::{
        xinput::{ConnectionExt as _, DeviceType, XIChangePropertyAux, XIGetPropertyItems},
        xproto::{Atom, AtomEnum, ConnectionExt as _, PropMode},
    },
    rust_connection::RustConnection,
};
use yalis_service::EventLog;

pub enum Update {
    Applied(f32),
    Absent,
    Failed(String),
}
pub struct Mouse {
    requested: Arc<Mutex<Option<f32>>>,
    wake: mpsc::SyncSender<()>,
    updates: mpsc::Receiver<Update>,
}
impl Mouse {
    pub fn start(speed: Option<f32>, log: Option<EventLog>) -> Self {
        let requested = Arc::new(Mutex::new(speed));
        let state = requested.clone();
        let (wake, receive) = mpsc::sync_channel(1);
        let (send, updates) = mpsc::sync_channel(4);
        std::thread::spawn(move || {
            let mut connection = None;
            let mut last = None;
            let mut previous_error = None;
            loop {
                let result = (|| -> yalis_service::Result<Option<(u16, f32)>> {
                    if connection.is_none() {
                        connection = Some(Pointer::connect()?);
                    }
                    let pointer = connection.as_ref().unwrap();
                    let speed = *state.lock().unwrap();
                    pointer.apply(speed)
                })();
                match result {
                    Ok(applied) => {
                        previous_error = None;
                        if applied != last || last.is_none() {
                            let update = match applied {
                                Some((device, speed)) => {
                                    // Adopt once; UI persists this speed for reconnects.
                                    state.lock().unwrap().get_or_insert(speed);
                                    if let Some(log) = &log {
                                        log.event(
                                            "pointer_configured",
                                            format!(
                                                "device={device}; speed={speed}; acceleration=flat"
                                            ),
                                        );
                                    }
                                    Update::Applied(speed)
                                }
                                None => Update::Absent,
                            };
                            let _ = send.try_send(update);
                            last = applied;
                        }
                    }
                    Err(e) => {
                        let error = e.to_string();
                        if previous_error.as_ref() != Some(&error) {
                            if let Some(log) = &log {
                                log.event("pointer_configuration_failed", &error);
                            }
                            let _ = send.try_send(Update::Failed(error.clone()));
                            previous_error = Some(error);
                        }
                        connection = None;
                        last = None;
                    }
                }
                // A new device is discovered after reconnect, without blocking
                // the UI or input service. Coalesced wakes read the latest speed.
                if let Err(mpsc::RecvTimeoutError::Disconnected) =
                    receive.recv_timeout(Duration::from_secs(1))
                {
                    break;
                }
            }
        });
        Self {
            requested,
            wake,
            updates,
        }
    }
    pub fn set_speed(&self, speed: f32) {
        *self.requested.lock().unwrap() = Some(speed.clamp(-1., 1.));
        let _ = self.wake.try_send(());
    }
    pub fn update(&self) -> Option<Update> {
        self.updates.try_recv().ok()
    }
}

pub(crate) fn wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland")
}

enum Pointer {
    X11(XPointer),
    Kwin(kwin::Kwin),
}
impl Pointer {
    fn connect() -> yalis_service::Result<Self> {
        if wayland_session() {
            return kwin::Kwin::connect().map(Self::Kwin);
        }
        XPointer::connect().map(Self::X11)
    }

    fn apply(&self, speed: Option<f32>) -> yalis_service::Result<Option<(u16, f32)>> {
        match self {
            Self::X11(x) => x.apply(speed),
            Self::Kwin(k) => k.apply(speed),
        }
    }
}

struct XPointer {
    connection: RustConnection,
    speed: Atom,
    profiles: Atom,
    enabled: Atom,
    product: Atom,
    float: Atom,
}
impl XPointer {
    fn connect() -> yalis_service::Result<Self> {
        let (connection, _) = x11rb::connect(None)?;
        connection.xinput_xi_query_version(2, 0)?.reply()?;
        let atom = |name: &[u8]| -> yalis_service::Result<Atom> {
            Ok(connection.intern_atom(false, name)?.reply()?.atom)
        };
        Ok(Self {
            speed: atom(b"libinput Accel Speed")?,
            profiles: atom(b"libinput Accel Profiles Available")?,
            enabled: atom(b"libinput Accel Profile Enabled")?,
            product: atom(b"Device Product ID")?,
            float: atom(b"FLOAT")?,
            connection,
        })
    }
    fn property(&self, device: u16, property: Atom) -> yalis_service::Result<XIGetPropertyItems> {
        Ok(self
            .connection
            .xinput_xi_get_property(device, false, property, AtomEnum::ANY.into(), 0, 16)?
            .reply()?
            .items)
    }
    fn apply(&self, speed: Option<f32>) -> yalis_service::Result<Option<(u16, f32)>> {
        for device in self.connection.xinput_xi_query_device(0u16)?.reply()?.infos {
            if device.name != b"YALIS Virtual Mouse" || device.type_ != DeviceType::SLAVE_POINTER {
                continue;
            }
            let id = device.deviceid;
            if self
                .property(id, self.product)?
                .as_data32()
                .map(Vec::as_slice)
                != Some(&[0x1209, 0x5942])
            {
                continue;
            }
            let profiles = self.property(id, self.profiles)?;
            let available = profiles
                .as_data8()
                .ok_or("Missing libinput acceleration profiles")?;
            let flat =
                flat_profile(available).ok_or("Flat mouse acceleration profile unavailable")?;
            let current = self.property(id, self.speed)?;
            let current = current
                .as_data32()
                .and_then(|v| v.first())
                .copied()
                .map(f32::from_bits)
                .filter(|v| v.is_finite() && (-1.0..=1.0).contains(v))
                .ok_or("Invalid libinput mouse speed")?;
            let speed = speed.unwrap_or(current);
            if self.property(id, self.enabled)?.as_data8() != Some(&flat) {
                self.connection
                    .xinput_xi_change_property(
                        id,
                        PropMode::REPLACE,
                        self.enabled,
                        AtomEnum::INTEGER.into(),
                        flat.len() as u32,
                        &XIChangePropertyAux::Data8(flat.clone()),
                    )?
                    .check()?;
            }
            if current != speed {
                self.connection
                    .xinput_xi_change_property(
                        id,
                        PropMode::REPLACE,
                        self.speed,
                        self.float,
                        1,
                        &XIChangePropertyAux::Data32(vec![speed.to_bits()]),
                    )?
                    .check()?;
            }
            self.connection.flush()?;
            // Read back both properties; a successful request alone is not proof.
            if self.property(id, self.enabled)?.as_data8() != Some(&flat)
                || self
                    .property(id, self.speed)?
                    .as_data32()
                    .and_then(|v| v.first())
                    .copied()
                    != Some(speed.to_bits())
            {
                return Err("X11 did not retain YALIS mouse settings".into());
            }
            return Ok(Some((id, speed)));
        }
        Ok(None)
    }
}
fn flat_profile(available: &[u8]) -> Option<Vec<u8>> {
    if available.get(1) != Some(&1) {
        return None;
    }
    let mut flat = vec![0; available.len()];
    flat[1] = 1;
    Some(flat)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flat_profile_supports_libinput_with_and_without_custom_profile() {
        assert_eq!(flat_profile(&[1, 1]), Some(vec![0, 1]));
        assert_eq!(flat_profile(&[1, 1, 1]), Some(vec![0, 1, 0]));
        assert_eq!(flat_profile(&[1, 0]), None);
    }
    #[test]
    #[ignore = "Applies flat acceleration to the current user's virtual YALIS mouse; injects no input"]
    fn native_device_accepts_flat_profile_and_preserves_existing_speed() {
        let pointer = Pointer::connect().unwrap();
        let (_, speed) = pointer.apply(None).unwrap().expect("YALIS mouse present");
        if matches!(pointer, Pointer::Kwin(_)) {
            let test_speed = if speed < 0.0 { 0.35 } else { -0.35 };
            assert_eq!(
                pointer.apply(Some(test_speed)).unwrap().unwrap().1,
                test_speed
            );
            assert_eq!(pointer.apply(None).unwrap().unwrap().1, test_speed);
        }
        assert_eq!(pointer.apply(Some(speed)).unwrap().unwrap().1, speed);
    }
}
