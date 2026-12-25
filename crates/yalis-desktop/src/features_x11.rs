use super::{Modifier, Position};
#[cfg(feature = "wayland-ui")]
#[path = "kwin_seat.rs"]
mod kwin;
use std::io;
#[cfg(test)]
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::{
    CURRENT_TIME,
    connection::Connection,
    protocol::{Event, xproto::*},
    rust_connection::RustConnection,
};
use yalis_service::SwitchKey;
fn err(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(e)
}
pub struct Desktop {
    connection: RustConnection,
    root: Window,
    owner: Window,
    shortcut: Option<(u8, ModMask)>,
    latched: bool,
    applied_modifiers: Option<u8>,
    wayland: bool,
    #[cfg(feature = "wayland-ui")]
    seat: Option<Result<kwin::Seat, ()>>,
}
impl Desktop {
    pub fn new() -> io::Result<Self> {
        let (connection, screen) = x11rb::connect(None).map_err(err)?;
        let root = connection.setup().roots[screen].root;
        let atom = connection
            .intern_atom(false, b"_YALIS_FEATURE_AGENT")
            .map_err(err)?
            .reply()
            .map_err(err)?
            .atom;
        if connection
            .get_selection_owner(atom)
            .map_err(err)?
            .reply()
            .map_err(err)?
            .owner
            != 0
        {
            return Err(err("A YALIS desktop feature agent already exists"));
        }
        let owner = connection.generate_id().map_err(err)?;
        connection
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                owner,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::default(),
            )
            .map_err(err)?
            .check()
            .map_err(err)?;
        connection
            .set_selection_owner(owner, atom, CURRENT_TIME)
            .map_err(err)?
            .check()
            .map_err(err)?;
        connection.flush().map_err(err)?;
        Ok(Self {
            connection,
            root,
            owner,
            shortcut: None,
            latched: false,
            applied_modifiers: None,
            wayland: crate::pointer::wayland_session(),
            #[cfg(feature = "wayland-ui")]
            seat: None,
        })
    }
    pub fn disable_shortcut(&mut self) -> io::Result<()> {
        if let Some((code, mods)) = self.shortcut.take() {
            for locks in [
                ModMask::default(),
                ModMask::LOCK,
                ModMask::M2,
                ModMask::LOCK | ModMask::M2,
            ] {
                self.connection
                    .ungrab_key(code, self.root, mods | locks)
                    .map_err(err)?
                    .check()
                    .map_err(err)?;
            }
            self.connection.flush().map_err(err)?;
        }
        self.latched = false;
        Ok(())
    }
    pub fn focused(&self, _focused: bool) {}
    pub fn update_seat(&mut self, status: Option<&yalis_service::DesktopStatus>) {
        if !self.wayland {
            return;
        }
        // Only the local worker knows the modifier state it applied to uinput.
        self.applied_modifiers = status.and_then(|s| s.applied_modifiers);
        #[cfg(feature = "wayland-ui")]
        {
            if !status.is_some_and(|s| s.phase == "Connected") {
                self.seat = None;
                return;
            }
            // One attempt per connection. Never poll a missing compositor or
            // fall back to frozen XWayland coordinates under native focus.
            let seat = self.seat.get_or_insert_with(|| {
                if !std::env::var("XDG_CURRENT_DESKTOP")
                    .is_ok_and(|s| s.split(':').any(|s| s.eq_ignore_ascii_case("KDE")))
                {
                    return Err(());
                }
                kwin::Seat::connect().map_err(|e| eprintln!("KWin seat unavailable: {e}"))
            });
            if let Ok(seat) = seat {
                // Drain notifications even in standby or with edge rules off.
                seat.sample();
            }
        }
    }
    pub fn shortcut(&mut self, keys: &[SwitchKey]) -> io::Result<()> {
        let mut mask = ModMask::default();
        let mut code = 0;
        for key in keys {
            match key.usage {
                0xe0 | 0xe4 => mask |= ModMask::CONTROL,
                0xe1 | 0xe5 => mask |= ModMask::SHIFT,
                0xe2 | 0xe6 => mask |= ModMask::M1,
                0xe3 | 0xe7 => mask |= ModMask::M4,
                _ => {
                    code = u8::try_from(
                        yalis_linux_input::hid_to_evdev((*key).into())
                            .ok_or_else(|| err("Unsupported paste shortcut"))?
                            + 8,
                    )
                    .map_err(err)?;
                }
            }
        }
        if self.shortcut == Some((code, mask)) {
            return Ok(());
        }
        let mut grabbed = Vec::new();
        for locks in [
            ModMask::default(),
            ModMask::LOCK,
            ModMask::M2,
            ModMask::LOCK | ModMask::M2,
        ] {
            let mods = mask | locks;
            if let Err(e) = self
                .connection
                .grab_key(
                    false,
                    self.root,
                    mods,
                    code,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )
                .map_err(err)?
                .check()
                .map_err(err)
            {
                for mods in grabbed {
                    let _ = self.connection.ungrab_key(code, self.root, mods);
                }
                return Err(err(format!("Paste shortcut is already in use: {e}")));
            }
            grabbed.push(mods);
        }
        if let Some((old, mods)) = self.shortcut.take() {
            for locks in [
                ModMask::default(),
                ModMask::LOCK,
                ModMask::M2,
                ModMask::LOCK | ModMask::M2,
            ] {
                self.connection
                    .ungrab_key(old, self.root, mods | locks)
                    .map_err(err)?
                    .check()
                    .map_err(err)?;
            }
        }
        self.shortcut = Some((code, mask));
        self.latched = false;
        self.connection.flush().map_err(err)
    }
    pub fn drain(&mut self) -> io::Result<bool> {
        let mut pressed = false;
        while let Some(event) = self.connection.poll_for_event().map_err(err)? {
            if let Event::KeyPress(e) = event
                && self.shortcut.is_some_and(|(code, _)| code == e.detail)
                && !self.latched
            {
                pressed = true;
                self.latched = true;
            }
        }
        if let Some((code, _)) = self.shortcut {
            let keys = self
                .connection
                .query_keymap()
                .map_err(err)?
                .reply()
                .map_err(err)?
                .keys;
            if keys[usize::from(code / 8)] & (1 << (code % 8)) == 0 {
                self.latched = false;
            }
        }
        Ok(pressed)
    }
    pub fn focus_target(&self) -> io::Result<u64> {
        if self.wayland {
            return Ok(self.native_state().1);
        }
        Ok(u64::from(
            self.connection
                .get_input_focus()
                .map_err(err)?
                .reply()
                .map_err(err)?
                .focus,
        ))
    }
    fn native_state(&self) -> (Position, u64) {
        #[cfg(feature = "wayland-ui")]
        if let Some(Ok(seat)) = &self.seat {
            return seat.sample();
        }
        Default::default()
    }
    pub fn edge_state(&self, key: Modifier) -> io::Result<(Position, bool)> {
        if self.wayland {
            return Ok((
                self.native_state().0,
                self.applied_modifiers
                    .is_some_and(|bits| applied_key(bits, key)),
            ));
        }
        let p = self
            .connection
            .query_pointer(self.root)
            .map_err(err)?
            .reply()
            .map_err(err)?;
        let size = self
            .connection
            .get_geometry(self.root)
            .map_err(err)?
            .reply()
            .map_err(err)?;
        let position = Position {
            x: i32::from(p.root_x),
            y: i32::from(p.root_y),
            left: 0,
            top: 0,
            width: i32::from(size.width),
            height: i32::from(size.height),
        };
        // Keep the single X11 sample on an X11 desktop, including during grabs.
        let mask = p.mask;
        let held = match key {
            Modifier::None => true,
            Modifier::Ctrl => mask.contains(KeyButMask::CONTROL),
            Modifier::Shift => mask.contains(KeyButMask::SHIFT),
            Modifier::Alt => mask.contains(KeyButMask::MOD1),
            Modifier::Super => mask.contains(KeyButMask::MOD4),
        };
        Ok((position, held))
    }
    pub fn keys_released(&self) -> io::Result<bool> {
        Ok(self
            .connection
            .query_keymap()
            .map_err(err)?
            .reply()
            .map_err(err)?
            .keys
            .iter()
            .all(|v| *v == 0))
    }
    #[cfg(test)]
    pub fn paste(&self) -> io::Result<()> {
        for (kind, code) in [
            (KEY_PRESS_EVENT, 37),
            (KEY_PRESS_EVENT, 55),
            (KEY_RELEASE_EVENT, 55),
            (KEY_RELEASE_EVENT, 37),
        ] {
            self.connection
                .xtest_fake_input(kind, code, CURRENT_TIME, self.root, 0, 0, 0)
                .map_err(err)?
                .check()
                .map_err(err)?;
        }
        self.connection.flush().map_err(err)
    }
}
fn applied_key(bits: u8, key: Modifier) -> bool {
    let bit = match key {
        Modifier::None => return true,
        Modifier::Ctrl => 1,
        Modifier::Shift => 2,
        Modifier::Alt => 4,
        Modifier::Super => 8,
    };
    bits & bit != 0
}
impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.connection.destroy_window(self.owner);
        let _ = self.connection.flush();
    }
}
