//! Plasma Wayland only. XWayland can report a frozen pointer and the same
//! X focus token for unrelated native windows. Keep this on the UI agent.
use super::Position;
use gtk::{
    gio,
    glib::{self, Variant, variant::ToVariant},
};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    io::Write,
    sync::{Arc, Mutex},
};
use yalis_service::Result;

const PLUGIN: &str = "org.yalis.seat";
const API: &str = "org.kde.kwin.Scripting";
const NODE: &str = r#"<node><interface name="org.yalis.Seat">
    <method name="Changed"><arg type="s" direction="in"/></method>
</interface></node>"#;

fn decode(message: &str) -> Option<(Position, u64)> {
    // Representatives of the 2px trigger and 8px re-arm bands on each side.
    let coord = |b: u8| {
        [0, 4, 10, 16, 20]
            .get(usize::from(b.checked_sub(b'0')?))
            .copied()
    };
    let [x, y, id @ ..] = message.as_bytes() else {
        return None;
    };
    let position = Position {
        x: coord(*x)?,
        y: coord(*y)?,
        width: 21,
        height: 21,
        ..Default::default()
    };
    let mut hash = DefaultHasher::new();
    id.hash(&mut hash);
    let token = if id.len() == 36 || id.len() == 38 {
        hash.finish()
    } else {
        0
    };
    Some((position, token))
}

pub(super) struct Seat {
    bus: gio::DBusConnection,
    owner: String,
    registration: Option<gio::RegistrationId>,
    context: glib::MainContext,
    state: Arc<Mutex<(Position, u64)>>,
    loaded: bool,
}
impl Seat {
    fn call(&self, path: &str, interface: &str, method: &str, args: Variant) -> Result<Variant> {
        Ok(self.bus.call_sync(
            Some(&self.owner),
            path,
            interface,
            method,
            Some(&args),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            750,
            gio::Cancellable::NONE,
        )?)
    }

    pub(super) fn connect() -> Result<Self> {
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        let owner = bus
            .call_sync(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetNameOwner",
                Some(&("org.kde.KWin",).to_variant()),
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                500,
                gio::Cancellable::NONE,
            )?
            .child_get::<String>(0);
        let mut script = tempfile::NamedTempFile::new()?;
        let destination = bus.unique_name().ok_or("Missing session bus name")?;
        script.write_all(
            include_str!("kwin_seat.js")
                .replace("@BUS@", &destination)
                .as_bytes(),
        )?;
        let path = script.path().to_str().ok_or("Non-UTF8 script path")?;
        let info = gio::DBusNodeInfo::for_xml(NODE)?
            .lookup_interface("org.yalis.Seat")
            .ok_or("Missing seat interface")?;
        let state = Arc::new(Mutex::new((Position::default(), 0)));
        let context = glib::MainContext::new();
        let sample = state.clone();
        let sender = owner.clone();
        let registration = context.with_thread_default(|| {
            bus.register_object(
                "/org/yalis/Seat",
                &info,
                move |_, from, _, _, _, args, invocation| {
                    if from == sender {
                        *sample.lock().unwrap() = args
                            .get::<(String,)>()
                            .and_then(|(s,)| decode(&s))
                            .unwrap_or_default();
                    }
                    invocation.return_value(None);
                },
                |_, _, _, _, _| ().to_variant(),
                |_, _, _, _, _, _| false,
            )
        })??;
        let mut seat = Self {
            bus,
            owner,
            registration: Some(registration),
            context,
            state,
            loaded: false,
        };
        // The desktop agent already owns the per-display singleton. Recover
        // this one named observer after an unclean UI exit.
        if seat
            .call("/Scripting", API, "isScriptLoaded", (PLUGIN,).to_variant())?
            .child_get::<bool>(0)
        {
            seat.unload();
        }
        let id = seat
            .call("/Scripting", API, "loadScript", (path, PLUGIN).to_variant())?
            .child_get::<i32>(0);
        if id < 0 {
            return Err("KWin refused the YALIS seat observer".into());
        }
        seat.loaded = true;
        seat.call(
            &format!("/Scripting/Script{id}"),
            "org.kde.kwin.Script",
            "run",
            ().to_variant(),
        )
        .or_else(|_| {
            seat.call(
                &format!("/{id}"),
                "org.kde.kwin.Script",
                "run",
                ().to_variant(),
            )
        })?;
        Ok(seat)
    }

    fn unload(&self) {
        let _ = self.call("/Scripting", API, "unloadScript", (PLUGIN,).to_variant());
    }

    pub(super) fn sample(&self) -> (Position, u64) {
        for _ in 0..32 {
            if !self.context.iteration(false) {
                return *self.state.lock().unwrap();
            }
        }
        // Never act on stale focus or coordinates if the queue is backed up.
        Default::default()
    }
}
impl Drop for Seat {
    fn drop(&mut self) {
        if self.loaded {
            self.unload();
        }
        if let Some(registration) = self.registration.take() {
            let _ = self.bus.unregister_object(registration);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::preferences::Edge;
    #[test]
    fn bands_preserve_edge_corner_and_rearm_thresholds() {
        let (p, token) = decode("40").unwrap();
        assert!(p.near(Edge::TopRight, 2));
        assert_eq!(token, 0);
        let (p, _) = decode("31").unwrap();
        assert!(!p.near(Edge::TopRight, 2));
        assert!(p.near(Edge::TopRight, 8));
        assert!(!decode("22").unwrap().0.near(Edge::Right, 8));
        assert!(decode("72").is_none());
    }
}
