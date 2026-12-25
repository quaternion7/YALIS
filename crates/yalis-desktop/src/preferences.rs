//! Interactive-user preferences. Never sent to the service or peer.
use serde::{Deserialize, Serialize};
use std::{io, io::Write, path::Path, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub event_sounds: bool,
    pub sound_volume: u8,
    pub sound_pack: SoundPack,
    /// X11/libinput speed, not a network motion multiplier. None adopts the
    /// existing YALIS device speed on first use instead of resetting it.
    pub mouse_speed: Option<f32>,
    pub edge_enabled: bool,
    pub edge: Edge,
    pub edge_modifier: Modifier,
    pub edge_allow_held_key: bool,
    pub paste_shortcut: String,
    pub device_edges: Vec<DeviceEdge>,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            event_sounds: true,
            sound_volume: 40,
            sound_pack: SoundPack::Soft,
            mouse_speed: None,
            edge_enabled: false,
            edge: Edge::Left,
            edge_modifier: Modifier::Ctrl,
            edge_allow_held_key: false,
            paste_shortcut: "Ctrl+F12".into(),
            device_edges: Vec::new(),
        }
    }
}
impl Preferences {
    fn validate(&self) -> io::Result<()> {
        if self.device_edges.len() > yalis_service::interactions::DEVICE_LIMIT {
            return Err(io::Error::other("Too many device edge rules"));
        }
        let mut targets = std::collections::BTreeSet::new();
        for rule in &self.device_edges {
            rule.target.validate()?;
            if !targets.insert(&rule.target) {
                return Err(io::Error::other("Duplicate device edge target"));
            }
        }
        for (n, a) in self
            .device_edges
            .iter()
            .enumerate()
            .filter(|(_, r)| r.enabled)
        {
            if self.device_edges[..n]
                .iter()
                .any(|b| b.enabled && a.edge == b.edge && a.modifier == b.modifier)
            {
                return Err(io::Error::other(
                    "Choose a distinct edge/key combination for each device",
                ));
            }
        }
        if self.sound_volume > 100 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Sound volume must be between 0 and 100",
            ));
        }
        if self
            .mouse_speed
            .is_some_and(|v| !v.is_finite() || !(-1.0..=1.0).contains(&v))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Mouse sensitivity must be between -1 and 1",
            ));
        }
        crate::desktop_features::binding(&self.paste_shortcut)?;
        Ok(())
    }
    pub fn load(path: &Path) -> io::Result<Self> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let prefs: Self = serde_json::from_slice(&bytes)?;
        prefs.validate()?;
        Ok(prefs)
    }
    pub fn save(&self, path: &Path) -> io::Result<()> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = atomic_write_file::AtomicWriteFile::open(path)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.write_all(b"\n")?;
        file.commit()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceEdge {
    pub target: yalis_service::interactions::DeviceTarget,
    pub enabled: bool,
    pub edge: Edge,
    pub modifier: Modifier,
    pub allow_held_key: bool,
}
impl DeviceEdge {
    pub fn new(target: yalis_service::interactions::DeviceTarget) -> Self {
        Self {
            target,
            enabled: false,
            edge: Edge::Left,
            modifier: Modifier::Ctrl,
            allow_held_key: false,
        }
    }
}

pub fn path() -> PathBuf {
    #[cfg(windows)]
    let directory =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Yalis");
    #[cfg(not(windows))]
    let directory = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".config"))
        .join("yalis");
    directory.join("desktop-preferences.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_rules_are_local_optional_and_unambiguous() {
        let old: Preferences = serde_json::from_str("{}").unwrap();
        assert!(old.device_edges.is_empty());
        let mut a = DeviceEdge::new(yalis_service::interactions::DeviceTarget::Host);
        a.enabled = true;
        let mut b = DeviceEdge::new(yalis_service::interactions::DeviceTarget::Peer(format!(
            "{:032x}",
            1
        )));
        b.enabled = true;
        let mut p = Preferences {
            device_edges: vec![a.clone(), b],
            ..Default::default()
        };
        assert!(p.validate().is_err());
        p.device_edges[1].edge = Edge::TopLeft;
        assert!(p.validate().is_ok());
        p.device_edges[1] = a;
        assert!(p.validate().is_err());
    }
    #[test]
    fn old_preferences_keep_sounds_and_adopt_pointer_speed() {
        let p: Preferences = serde_json::from_str("{}").unwrap();
        assert_eq!(p, Preferences::default());
    }
    #[test]
    fn automatic_edge_migrates_to_left_without_losing_local_settings() {
        let p: Preferences = serde_json::from_str(
            r#"{"edge":"automatic","event_sounds":false,"mouse_speed":-0.4,"edge_enabled":true}"#,
        )
        .unwrap();
        assert_eq!(p.edge, Edge::Left);
        assert!(p.edge_enabled);
        assert!(!p.event_sounds);
        assert_eq!(p.mouse_speed, Some(-0.4));
        assert_eq!(p.sound_volume, 40);
        assert!(!p.edge_allow_held_key);
        assert_eq!(serde_json::to_value(p).unwrap()["edge"], "left");
    }
    #[test]
    fn invalid_pointer_settings_cannot_replace_saved_preferences() {
        let directory = std::env::temp_dir().join(format!("yalis-prefs-{}", std::process::id()));
        let path = directory.join("desktop-preferences.json");
        let saved = Preferences {
            event_sounds: false,
            mouse_speed: Some(-0.7),
            ..Default::default()
        };
        saved.save(&path).unwrap();
        for speed in [f32::NAN, f32::INFINITY, -1.01, 1.01] {
            let bad = Preferences {
                mouse_speed: Some(speed),
                ..saved.clone()
            };
            assert!(bad.save(&path).is_err());
            assert_eq!(Preferences::load(&path).unwrap(), saved);
        }
        let bad = Preferences {
            sound_volume: 101,
            ..saved.clone()
        };
        assert!(bad.save(&path).is_err());
        assert_eq!(Preferences::load(&path).unwrap(), saved);
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.contains(&b'\r'));
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    #[default]
    #[serde(alias = "automatic")]
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}
impl Edge {
    pub const ALL: [Self; 8] = [
        Self::Left,
        Self::Right,
        Self::Top,
        Self::Bottom,
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];
    pub fn corner(self) -> bool {
        matches!(
            self,
            Self::TopLeft | Self::TopRight | Self::BottomLeft | Self::BottomRight
        )
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Left => "Left edge",
            Self::Right => "Right edge",
            Self::Top => "Top edge",
            Self::Bottom => "Bottom edge",
            Self::TopLeft => "Top-left corner",
            Self::TopRight => "Top-right corner",
            Self::BottomLeft => "Bottom-left corner",
            Self::BottomRight => "Bottom-right corner",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundPack {
    #[default]
    Soft,
    Pebble,
    Vector,
    Echo,
}
impl SoundPack {
    pub const ALL: [Self; 4] = [Self::Soft, Self::Pebble, Self::Vector, Self::Echo];
    pub fn label(self) -> &'static str {
        match self {
            Self::Soft => "Soft",
            Self::Pebble => "Pebble",
            Self::Vector => "Vector",
            Self::Echo => "Echo",
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modifier {
    None,
    #[default]
    Ctrl,
    Shift,
    Alt,
    Super,
}
impl Modifier {
    pub const ALL: [Self; 5] = [Self::None, Self::Ctrl, Self::Shift, Self::Alt, Self::Super];
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "No key",
            Self::Ctrl => "Ctrl",
            Self::Shift => "Shift",
            Self::Alt => "Alt",
            Self::Super => "Super",
        }
    }
}
