//! Explicit application configuration. Reading never migrates or starts input.
use crate::{
    Result, Settings,
    multi_peer::{Destination, MultiPeerSettings, PeerId},
};
use atomic_write_file::AtomicWriteFile;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Write},
    path::Path,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "mode",
    content = "settings",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Configuration {
    Pair(Settings),
    Multi(MultiPeerSettings),
}
impl Configuration {
    pub fn parse(text: &str) -> Result<Self> {
        if text.len() > crate::multi_peer::MULTI_SETTINGS_LIMIT {
            return Err("Configuration length limit".into());
        }
        let document: toml::Value = toml::from_str(text)?;
        match document
            .get("schema_version")
            .and_then(toml::Value::as_integer)
        {
            Some(1) => Ok(Self::Pair(Settings::parse(text)?)),
            Some(2) => Ok(Self::Multi(MultiPeerSettings::parse(text)?)),
            _ => Err("Unsupported configuration schema version".into()),
        }
    }
    pub fn load(path: &Path) -> Result<Self> {
        let mut bytes = Vec::new();
        File::open(path)?
            .take(crate::multi_peer::MULTI_SETTINGS_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        Self::parse(std::str::from_utf8(&bytes)?)
    }
    /// Roster changes can be applied to a running coordinated session. Role,
    /// capture, repeat and startup changes still use the full configuration path.
    pub fn is_roster_edit_of(&self, previous: &Self) -> bool {
        let (Self::Multi(new), Self::Multi(old)) = (self, previous) else {
            return false;
        };
        new.schema_version == old.schema_version
            && new.role == old.role
            && new.switch == old.switch
            && new.repeat == old.repeat
            && new.start_automatically == old.start_automatically
            && (new.connect_automatically == old.connect_automatically
                || new.peers.is_empty() && !new.connect_automatically)
    }
    pub fn remap_switch(&mut self, change: &crate::ShortcutChange) -> Result<()> {
        change.validate()?;
        if self.common().role != crate::ConfiguredRole::Host {
            return Err("Only the Host owns the switch shortcut".into());
        }
        let keys = match self {
            Self::Pair(s) => &mut s.switch,
            Self::Multi(m) => &mut m.switch,
        };
        if !keys
            .iter()
            .map(|k| [k.page, k.usage])
            .eq(change.before.iter().copied())
        {
            return Err("Host shortcut changed. Reload it and try again.".into());
        }
        *keys = change
            .after
            .iter()
            .map(|&[page, usage]| crate::SwitchKey { page, usage })
            .collect();
        self.validate()
    }
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Pair(s) => s.validate(),
            Self::Multi(s) => s.validate(),
        }
    }
    pub fn encode(&self) -> Result<String> {
        match self {
            Self::Pair(s) => s.encode(),
            Self::Multi(s) => s.encode(),
        }
    }
    /// Preserve one original v1 backup on explicit upgrade. Never regenerate
    /// identities, rewrite on load, or silently discard additional trusted peers.
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = self.encode()?;
        if matches!(self, Self::Multi(_))
            && path.exists()
            && matches!(Self::load(path)?, Self::Pair(_))
        {
            let backup = path.with_file_name("settings-v1.backup.toml");
            let previous = std::fs::read_to_string(path)?.replace("\r\n", "\n");
            if backup.exists() {
                if !matches!(Self::load(&backup)?, Self::Pair(_)) {
                    return Err("Invalid original pair backup".into());
                }
            } else {
                write_atomic(&backup, previous.as_bytes())?;
            }
        }
        write_atomic(path, text.as_bytes())
    }
    /// Compatibility view for the existing local status, preferences and role
    /// cards. A multi configuration must always be saved using the full document.
    pub fn common(&self) -> Settings {
        match self {
            Self::Pair(s) => s.clone(),
            Self::Multi(s) => Settings {
                schema_version: 1,
                role: s.role,
                start_automatically: s.start_automatically,
                connect_automatically: s.connect_automatically,
                repeat: s.repeat,
                switch: s.switch.clone(),
                peer: s.peers.first().map(|p| p.connection.clone()),
            },
        }
    }
    pub fn multi(&self) -> Option<&MultiPeerSettings> {
        if let Self::Multi(s) = self {
            Some(s)
        } else {
            None
        }
    }
    pub fn into_pair(self) -> Result<Settings> {
        match self {
            Self::Pair(s) => Ok(s),
            Self::Multi(s) if s.peers.len() <= 1 => {
                if s.peers.iter().any(|p| !p.enabled) {
                    return Err(
                        "Enable or remove the disabled device before returning to single-pair mode"
                            .into(),
                    );
                }
                let automatic = s.connect_automatically
                    && s.peers.first().is_some_and(|p| p.connect_automatically);
                let mut result = Self::Multi(s).common();
                result.connect_automatically = automatic;
                result.validate()?;
                Ok(result)
            }
            Self::Multi(_) => {
                Err("Remove additional devices before returning to single-pair mode".into())
            }
        }
    }
}

/// Service-owned connection intent survives helper recovery. Manual actions do
/// not rewrite trust, startup, automatic-connection preferences or cycle order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionIntent {
    pub pair: bool,
    pub peers: BTreeSet<PeerId>,
}
impl ConnectionIntent {
    fn update_in_progress(directory: &Path) -> bool {
        // Ignore a marker left behind by an interrupted or powered-off installer.
        directory
            .join("update-request")
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() < 600)
    }
    // The installer owns this short-lived marker. Normal service starts keep
    // their configured startup policy, and input focus always starts locally.
    pub fn for_start(directory: &Path, config: &Configuration) -> Self {
        if !Self::update_in_progress(directory) {
            return Self::automatic(config);
        }
        let saved = File::open(directory.join("update-intent.json"))
            .ok()
            .and_then(|f| serde_json::from_reader::<_, Self>(f.take(64 * 1024)).ok())
            .unwrap_or_default();
        let mut intent = Self::default();
        match config {
            Configuration::Pair(settings) => intent.pair = saved.pair && settings.peer.is_some(),
            Configuration::Multi(_) => {
                for id in saved.peers {
                    let _ = intent.peer(config, id, true);
                }
            }
        }
        intent
    }
    pub fn save_for_update(&self, directory: &Path) -> Result<()> {
        if Self::update_in_progress(directory) {
            write_atomic(
                &directory.join("update-intent.json"),
                &serde_json::to_vec(self)?,
            )?;
        }
        Ok(())
    }
    pub fn automatic(config: &Configuration) -> Self {
        match config {
            Configuration::Pair(s) => Self {
                pair: s.connect_automatically,
                peers: BTreeSet::new(),
            },
            Configuration::Multi(s) => Self {
                pair: false,
                peers: s
                    .peers
                    .iter()
                    .filter(|p| s.connect_automatically && p.enabled && p.connect_automatically)
                    .map(|p| p.id)
                    .collect(),
            },
        }
    }
    pub fn wanted(&self) -> bool {
        self.pair || !self.peers.is_empty()
    }
    pub fn retain_enabled(&mut self, config: &MultiPeerSettings) {
        self.peers
            .retain(|id| config.peers.iter().any(|p| p.id == *id && p.enabled));
    }
    pub fn connect_all(&mut self, config: &Configuration) -> Result<()> {
        config.validate()?;
        let next = match config {
            Configuration::Pair(s) => {
                if s.peer.is_none() {
                    return Err("Configure an explicitly trusted peer first".into());
                }
                Self {
                    pair: true,
                    peers: BTreeSet::new(),
                }
            }
            Configuration::Multi(s) => {
                let peers: BTreeSet<_> =
                    s.peers.iter().filter(|p| p.enabled).map(|p| p.id).collect();
                if peers.is_empty() {
                    return Err("Configure an enabled trusted device first".into());
                }
                Self { pair: false, peers }
            }
        };
        *self = next;
        Ok(())
    }
    pub fn peer(&mut self, config: &Configuration, id: PeerId, connect: bool) -> Result<()> {
        let Configuration::Multi(s) = config else {
            return Err("Per-device connections require multi-device mode".into());
        };
        let peer = s
            .peers
            .iter()
            .find(|p| p.id == id)
            .ok_or("Unknown trusted device")?;
        if connect && !peer.enabled {
            return Err("Device is disabled".into());
        }
        if connect {
            self.peers.insert(id);
        } else {
            self.peers.remove(&id);
        }
        Ok(())
    }
    pub fn disconnect(&mut self) {
        self.pair = false;
        self.peers.clear();
    }
}

pub fn destination_label(settings: &MultiPeerSettings, target: Destination) -> String {
    match target {
        Destination::Host => "Host".into(),
        Destination::Peer(id) => settings
            .peers
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.label.clone())
            .unwrap_or_else(|| "Unavailable device".into()),
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = AtomicWriteFile::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.commit()?;
    Ok(())
}
