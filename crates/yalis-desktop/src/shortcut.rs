use yalis_service::{Result, SwitchKey};
pub fn parse(value: &str) -> Result<Vec<SwitchKey>> {
    value
        .split('+')
        .map(|part| {
            let key = part.trim().to_ascii_uppercase();
            let usage = match key.as_str() {
                "CTRL" | "CONTROL" => 0xe0,
                "SHIFT" => 0xe1,
                "ALT" => 0xe2,
                "WIN" | "SUPER" | "META" => 0xe3,
                "RCTRL" => 0xe4,
                "RSHIFT" => 0xe5,
                "RALT" => 0xe6,
                "RWIN" | "RSUPER" => 0xe7,
                "ESC" | "ESCAPE" => 0x29,
                "ENTER" => 0x28,
                "BACKSPACE" => 0x2a,
                "INSERT" => 0x49,
                "HOME" => 0x4a,
                "PAGEUP" => 0x4b,
                "DELETE" => 0x4c,
                "END" => 0x4d,
                "PAGEDOWN" => 0x4e,
                "RIGHT" => 0x4f,
                "LEFT" => 0x50,
                "DOWN" => 0x51,
                "UP" => 0x52,
                "TAB" => 0x2b,
                "0" => 0x27,
                _ if key.len() == 1 && key.as_bytes()[0].is_ascii_digit() => {
                    0x1e + u16::from(key.as_bytes()[0] - b'1')
                }
                "SPACE" => 0x2c,
                "PAUSE" => 0x48,
                "SCROLLLOCK" => 0x47,
                _ if key.len() == 1 && key.as_bytes()[0].is_ascii_uppercase() => {
                    u16::from(key.as_bytes()[0] - b'A') + 4
                }
                _ if key.starts_with('F') => {
                    let n: u16 = key[1..].parse()?;
                    if (1..=12).contains(&n) {
                        0x39 + n
                    } else if (13..=24).contains(&n) {
                        0x68 + n - 13
                    } else {
                        return Err("Function key must be F1 to F24".into());
                    }
                }
                _ => return Err(format!("Unknown shortcut key: {part}").into()),
            };
            Ok(SwitchKey { page: 7, usage })
        })
        .collect()
}
pub fn format(keys: &[SwitchKey]) -> String {
    keys.iter()
        .map(|k| match k.usage {
            0xe0 => "Ctrl".into(),
            0xe1 => "Shift".into(),
            0xe2 => "Alt".into(),
            0xe3 => "Super".into(),
            0xe4 => "RCtrl".into(),
            0xe5 => "RShift".into(),
            0xe6 => "RAlt".into(),
            0xe7 => "RSuper".into(),
            4..=29 => char::from(b'A' + (k.usage - 4) as u8).to_string(),
            0x3a..=0x45 => std::format!("F{}", k.usage - 0x39),
            0x68..=0x73 => std::format!("F{}", k.usage - 0x68 + 13),
            0x1e..=0x26 => (k.usage - 0x1d).to_string(),
            0x27 => "0".into(),
            0x28 => "Enter".into(),
            0x2a => "Backspace".into(),
            0x49..=0x52 => [
                "Insert", "Home", "PageUp", "Delete", "End", "PageDown", "Right", "Left", "Down",
                "Up",
            ][(k.usage - 0x49) as usize]
                .into(),
            0x29 => "Escape".into(),
            0x2b => "Tab".into(),
            0x2c => "Space".into(),
            0x47 => "ScrollLock".into(),
            0x48 => "Pause".into(),
            _ => std::format!("HID {}:{}", k.page, k.usage),
        })
        .collect::<Vec<_>>()
        .join("+")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remapped_chords_round_trip() {
        for chord in [
            "F9",
            "Ctrl+Space",
            "Shift+0",
            "Super+9",
            "Alt+Home",
            "RCtrl+Left",
            "F24",
        ] {
            assert_eq!(format(&parse(chord).unwrap()), chord);
        }
    }
}
