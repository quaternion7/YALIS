//! KWin manages libinput on Plasma Wayland. Only address the virtual mouse
//! from this login's session bus, never the global mouse configuration.
use gtk::{
    gio,
    glib::{Variant, variant::ToVariant},
};
use std::{collections::HashMap, fs};
use yalis_service::Result;

const IFACE: &str = "org.kde.KWin.InputDevice";
const FLAT: &str = "pointerAccelerationProfileFlat";
const SPEED: &str = "pointerAcceleration";
type Properties = HashMap<String, Variant>;

pub(super) struct Kwin(gio::DBusConnection);

fn ours(props: &Properties) -> bool {
    props.get("name").and_then(Variant::str) == Some(yalis_linux_input::MOUSE_NAME)
        && props.get("vendor").and_then(Variant::get::<u32>) == Some(0x1209)
        && props.get("product").and_then(Variant::get::<u32>) == Some(0x5942)
}

fn speed(props: &Properties) -> Result<f32> {
    props
        .get(SPEED)
        .and_then(Variant::get::<f64>)
        .filter(|v| (-1.0..=1.0).contains(v))
        .map(|v| v as f32)
        .ok_or_else(|| "Invalid KWin mouse speed".into())
}

impl Kwin {
    pub(super) fn connect() -> Result<Self> {
        Ok(Self(gio::bus_get_sync(
            gio::BusType::Session,
            gio::Cancellable::NONE,
        )?))
    }

    fn call(&self, path: &str, method: &str, params: Variant) -> Result<Variant> {
        Ok(self.0.call_sync(
            Some("org.kde.KWin"),
            path,
            "org.freedesktop.DBus.Properties",
            method,
            Some(&params),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            500,
            gio::Cancellable::NONE,
        )?)
    }

    fn properties(&self, path: &str) -> Result<Properties> {
        let result = self.call(path, "GetAll", (IFACE,).to_variant())?;
        let (props,) = result
            .get::<(Properties,)>()
            .ok_or("Invalid KWin input properties")?;
        if !ours(&props) {
            return Err("KWin mouse identity changed".into());
        }
        Ok(props)
    }

    pub(super) fn apply(&self, requested: Option<f32>) -> Result<Option<(u16, f32)>> {
        // Limit D-Bus polling to candidates. An event number can be reused
        // after disconnect, so verify the compositor's identity on each poll.
        for entry in fs::read_dir("/sys/class/input")? {
            let entry = entry?;
            let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("event"))
                .and_then(|v| v.parse::<u16>().ok())
            else {
                continue;
            };
            if !fs::read_to_string(entry.path().join("device/name"))
                .is_ok_and(|s| s.trim_end() == yalis_linux_input::MOUSE_NAME)
            {
                continue;
            }
            let path = format!("/org/kde/KWin/InputDevice/event{id}");
            let mut props = self.properties(&path)?;
            let current = speed(&props)?;
            let target = requested.unwrap_or(current);
            if !(-1.0..=1.0).contains(&target) {
                return Err("Invalid mouse speed".into());
            }
            if props.get(FLAT).and_then(Variant::get::<bool>) != Some(true) {
                if props
                    .get("supportsPointerAccelerationProfileFlat")
                    .and_then(Variant::get::<bool>)
                    != Some(true)
                {
                    return Err("Flat acceleration unavailable for the YALIS mouse".into());
                }
                self.call(&path, "Set", (IFACE, FLAT, true.to_variant()).to_variant())?;
                props = self.properties(&path)?;
            }
            if (speed(&props)? - target).abs() > 0.0005 {
                self.call(
                    &path,
                    "Set",
                    (IFACE, SPEED, f64::from(target).to_variant()).to_variant(),
                )?;
                props = self.properties(&path)?;
            }
            let actual = speed(&props)?;
            if props.get(FLAT).and_then(Variant::get::<bool>) != Some(true)
                || (actual - target).abs() > 0.0005
            {
                return Err("KWin did not retain YALIS mouse settings".into());
            }
            return Ok(Some((id, actual)));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_virtual_mouse_only_and_reject_invalid_speed() {
        let mut props = Properties::from([
            ("name".into(), yalis_linux_input::MOUSE_NAME.to_variant()),
            ("vendor".into(), 0x1209u32.to_variant()),
            ("product".into(), 0x5942u32.to_variant()),
            (SPEED.into(), f64::NAN.to_variant()),
        ]);
        assert!(ours(&props));
        assert!(speed(&props).is_err());
        for key in ["vendor", "product", "name"] {
            let v = props.remove(key).unwrap();
            assert!(!ours(&props));
            props.insert(key.into(), v);
        }
        props.insert("product".into(), 0x5941u32.to_variant());
        assert!(!ours(&props));
    }
}
