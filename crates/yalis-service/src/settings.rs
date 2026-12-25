use crate::Result;
use atomic_write_file::AtomicWriteFile;
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::{RootCertStore, pki_types::CertificateDer};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read, Write},
    net::SocketAddr,
    path::Path,
};
use yalis_core::{Input, Role, SwitchCapture};
pub use yalis_windows_input::RepeatSettings;

pub const SETTINGS_LIMIT: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfiguredRole {
    Host,
    Client,
}

impl From<ConfiguredRole> for Role {
    fn from(role: ConfiguredRole) -> Self {
        match role {
            ConfiguredRole::Host => Role::Host,
            ConfiguredRole::Client => Role::Client,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwitchKey {
    pub page: u16,
    pub usage: u16,
}

impl From<SwitchKey> for Input {
    fn from(key: SwitchKey) -> Self {
        Input::Key {
            page: key.page,
            usage: key.usage,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerSettings {
    pub endpoint: SocketAddr,
    /// Explicitly exchanged public certificate; never a private key or CA store.
    pub certificate_der_base64: String,
}

impl PeerSettings {
    pub fn validate(&self) -> Result<()> {
        let ip = self.endpoint.ip();
        if self.endpoint.port() == 0 || ip.is_unspecified() || ip.is_multicast() {
            return Err(invalid("Peer requires a unicast address and nonzero port").into());
        }
        if let SocketAddr::V4(address) = self.endpoint
            && *address.ip() == std::net::Ipv4Addr::BROADCAST
        {
            return Err(invalid("Broadcast is not a peer endpoint").into());
        }
        self.certificate().map_err(|e| {
            invalid(&format!(
                "Invalid peer certificate ({e}). Copy the full public key from the other device."
            ))
        })?;
        Ok(())
    }
    pub fn certificate(&self) -> Result<CertificateDer<'static>> {
        if self.certificate_der_base64.len() > 12 * 1024 {
            return Err(invalid("Peer certificate length limit").into());
        }
        let certificate = CertificateDer::from(STANDARD.decode(&self.certificate_der_base64)?);
        let mut roots = RootCertStore::empty();
        roots.add(certificate.clone())?;
        Ok(certificate)
    }
}

/// Product settings only. Protocol budgets, commands and model sinks cannot be
/// configured here. Loading settings never connects or captures input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub schema_version: u32,
    pub role: ConfiguredRole,
    pub start_automatically: bool,
    pub connect_automatically: bool,
    #[serde(default)]
    pub repeat: RepeatSettings,
    pub switch: Vec<SwitchKey>,
    pub peer: Option<PeerSettings>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl Settings {
    pub fn initial(role: ConfiguredRole) -> Self {
        Self {
            schema_version: 1,
            role,
            start_automatically: false,
            connect_automatically: false,
            repeat: RepeatSettings::System {},
            switch: vec![SwitchKey {
                page: 7,
                usage: 0x45,
            }],
            peer: None,
        }
    }
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1 {
            return Err(invalid("Unsupported settings schema version").into());
        }
        self.repeat.validate()?;
        if self.switch.is_empty() || self.switch.len() > 8 {
            return Err(invalid("Switch requires one to eight distinct keys").into());
        }
        let binding: BTreeSet<Input> = self.switch.iter().copied().map(Input::from).collect();
        if binding.len() != self.switch.len() || SwitchCapture::new(binding).is_err() {
            return Err(invalid("Invalid or duplicate switch keys").into());
        }
        if let Some(peer) = &self.peer {
            peer.validate()?;
        } else if self.connect_automatically {
            return Err(invalid("Automatic connection requires an explicitly trusted peer").into());
        }
        Ok(())
    }

    pub fn parse(text: &str) -> Result<Self> {
        if text.len() > SETTINGS_LIMIT {
            return Err(invalid("Settings length limit").into());
        }
        let settings: Self = toml::from_str(text)?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn encode(&self) -> Result<String> {
        self.validate()?;
        let text = toml::to_string_pretty(self)?;
        if text.len() > SETTINGS_LIMIT || text.contains('\r') {
            return Err(invalid("Settings encoding limit or invalid line endings").into());
        }
        Ok(text)
    }

    /// Caller supplies a service-owned path in an installer-protected directory.
    /// This is not a public path-taking IPC operation or an ACL installer.
    pub fn load(path: &Path) -> Result<Self> {
        let mut bytes = Vec::new();
        File::open(path)?
            .take(SETTINGS_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        Self::parse(std::str::from_utf8(&bytes)?)
    }

    /// Invalid settings never replace the previous file. AtomicWriteFile keeps
    /// the old document until commit and discards incomplete temporary writes.
    /// Windows access inherits the protected parent; Unix files are mode 0600.
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = self.encode()?;
        let mut file = AtomicWriteFile::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(text.as_bytes())?;
        file.commit()?;
        Ok(())
    }
}
