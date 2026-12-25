use crate::{ConfiguredRole, PeerSettings, RepeatSettings, Result, Settings, SwitchKey};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, io,
    str::FromStr,
};
use yalis_transport::Link;

/// Resource bound, not a discovery or product-enrollment feature.
pub const MAX_PEERS: usize = 16;
pub const MULTI_SETTINGS_LIMIT: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PeerId([u8; 16]);
impl PeerId {
    pub fn generate() -> Result<Self> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)?;
        if bytes == [0; 16] {
            return Err(invalid("Empty peer identity").into());
        }
        Ok(Self(bytes))
    }
}
impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}
impl From<PeerId> for String {
    fn from(id: PeerId) -> Self {
        id.to_string()
    }
}
impl FromStr for PeerId {
    type Err = io::Error;
    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        if value.len() != 32
            || !value
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(invalid(
                "Peer identity requires 32 lowercase hexadecimal digits",
            ));
        }
        let mut bytes = [0; 16];
        for (byte, index) in bytes.iter_mut().zip((0..32).step_by(2)) {
            *byte = u8::from_str_radix(&value[index..index + 2], 16)
                .map_err(|_| invalid("Invalid peer identity"))?;
        }
        if bytes == [0; 16] {
            return Err(invalid("Empty peer identity"));
        }
        Ok(Self(bytes))
    }
}
impl TryFrom<String> for PeerId {
    type Error = io::Error;
    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        value.parse()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "peer_id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Destination {
    Host,
    Peer(PeerId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedPeer {
    pub id: PeerId,
    pub label: String,
    pub role: ConfiguredRole,
    pub enabled: bool,
    pub connect_automatically: bool,
    pub connection: PeerSettings,
}
impl TrustedPeer {
    fn validate(&self) -> Result<()> {
        if self.label.trim().is_empty()
            || self.label.len() > 64
            || self.label.chars().any(char::is_control)
        {
            return Err(
                invalid("Peer label requires 1-64 bytes without control characters").into(),
            );
        }
        self.connection.validate()
    }
}

/// Separate v2 document: v1 loaders, runners and installed files are unchanged.
/// Parse/encode/import are pure; application migration/persistence is a later slice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiPeerSettings {
    pub schema_version: u32,
    pub role: ConfiguredRole,
    pub start_automatically: bool,
    pub connect_automatically: bool,
    pub repeat: RepeatSettings,
    pub switch: Vec<SwitchKey>,
    pub peers: Vec<TrustedPeer>,
    pub cycle_order: Vec<Destination>,
}
impl MultiPeerSettings {
    /// The caller supplies/persists the stable enrollment ID; retries must not
    /// allocate a different identity or touch the original v1 settings file.
    pub fn from_legacy(settings: &Settings, id: PeerId, label: &str) -> Result<Self> {
        settings.validate()?;
        let peers = settings
            .peer
            .iter()
            .map(|connection| TrustedPeer {
                id,
                label: label.into(),
                role: match settings.role {
                    ConfiguredRole::Host => ConfiguredRole::Client,
                    ConfiguredRole::Client => ConfiguredRole::Host,
                },
                enabled: true,
                connect_automatically: settings.connect_automatically,
                connection: connection.clone(),
            })
            .collect::<Vec<_>>();
        let mut cycle_order = Vec::new();
        if settings.role == ConfiguredRole::Host {
            cycle_order.push(Destination::Host);
            if !peers.is_empty() {
                cycle_order.push(Destination::Peer(id));
            }
        }
        let result = Self {
            schema_version: 2,
            role: settings.role,
            start_automatically: settings.start_automatically,
            connect_automatically: settings.connect_automatically,
            repeat: settings.repeat,
            switch: settings.switch.clone(),
            peers,
            cycle_order,
        };
        result.validate()?;
        Ok(result)
    }
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 2 {
            return Err(invalid("Unsupported multi-peer settings schema").into());
        }
        // Reuse v1's repeat/binding validation without selecting/mutating a peer.
        Settings {
            schema_version: 1,
            role: self.role,
            start_automatically: self.start_automatically,
            connect_automatically: false,
            repeat: self.repeat,
            switch: self.switch.clone(),
            peer: None,
        }
        .validate()?;
        let registry = TrustRegistry::new(&self.peers)?;
        if self.connect_automatically && self.peers.is_empty() {
            return Err(invalid("Automatic connection requires explicit peer trust").into());
        }
        match self.role {
            ConfiguredRole::Host => {
                if self.peers.iter().any(|p| p.role != ConfiguredRole::Client) {
                    return Err(invalid("A host registry accepts only client destinations").into());
                }
                validate_order(&self.cycle_order, &registry)?;
            }
            ConfiguredRole::Client => {
                if self.peers.len() > 1
                    || self.peers.iter().any(|p| p.role != ConfiguredRole::Host)
                    || !self.cycle_order.is_empty()
                {
                    return Err(invalid(
                        "A client trusts at most one host and has no local cycle order",
                    )
                    .into());
                }
            }
        }
        Ok(())
    }
    pub fn parse(text: &str) -> Result<Self> {
        if text.len() > MULTI_SETTINGS_LIMIT {
            return Err(invalid("Multi-peer settings length limit").into());
        }
        let result: Self = toml::from_str(text)?;
        result.validate()?;
        Ok(result)
    }
    pub fn encode(&self) -> Result<String> {
        self.validate()?;
        let text = toml::to_string_pretty(self)?;
        if text.len() > MULTI_SETTINGS_LIMIT || text.contains('\r') {
            return Err(invalid("Multi-peer settings encoding limit").into());
        }
        Ok(text)
    }
}

pub(super) fn validate_order(order: &[Destination], registry: &TrustRegistry) -> Result<()> {
    let expected: BTreeSet<_> = std::iter::once(Destination::Host)
        .chain(registry.peers.keys().copied().map(Destination::Peer))
        .collect();
    if order.len() != expected.len() || order.iter().copied().collect::<BTreeSet<_>>() != expected {
        return Err(invalid("Cycle order must contain Host and every peer exactly once").into());
    }
    Ok(())
}

/// A policy check of a completed TLS link, not a caller-supplied certificate or
/// IP/name claim. Admission rechecks it against the coordinator's current pins.
pub struct AuthorizedPeer {
    pub(super) id: PeerId,
    pub(super) role: ConfiguredRole,
    pub(super) link: Link,
}
impl AuthorizedPeer {
    pub fn id(&self) -> PeerId {
        self.id
    }
}

#[derive(Clone)]
pub struct TrustRegistry {
    peers: BTreeMap<PeerId, TrustedPeer>,
    pins: BTreeMap<Vec<u8>, PeerId>,
}
impl TrustRegistry {
    pub fn new(peers: &[TrustedPeer]) -> Result<Self> {
        if peers.len() > MAX_PEERS {
            return Err(invalid("Peer registry limit").into());
        }
        let mut result = Self {
            peers: BTreeMap::new(),
            pins: BTreeMap::new(),
        };
        for peer in peers {
            peer.validate()?;
            let pin = peer.connection.certificate()?.as_ref().to_vec();
            if result.peers.insert(peer.id, peer.clone()).is_some()
                || result.pins.insert(pin, peer.id).is_some()
            {
                return Err(invalid("Duplicate peer identity or certificate pin").into());
            }
        }
        Ok(result)
    }
    pub fn get(&self, id: PeerId) -> Option<&TrustedPeer> {
        self.peers.get(&id)
    }
    /// Current trust records, including runtime revocations. A future settings
    /// adapter must persist these explicitly; this registry never writes files.
    /// Iteration order is not the user's cycle order.
    pub fn peers(&self) -> impl Iterator<Item = &TrustedPeer> {
        self.peers.values()
    }
    /// `role` must come from validated application negotiation on this link.
    /// It is a role claim/policy check, not a certificate attribute. The v1
    /// pilot has no multi-peer role negotiation and does not call this API.
    pub fn authenticate(
        &self,
        link: &Link,
        expected: Option<PeerId>,
        role: ConfiguredRole,
    ) -> Result<AuthorizedPeer> {
        if link.is_closed() {
            return Err(invalid("Peer link is closed").into());
        }
        let certificate = link.peer_certificate()?;
        let id = self
            .pins
            .get(certificate.as_ref())
            .copied()
            .ok_or_else(|| invalid("Unknown peer certificate"))?;
        let peer = &self.peers[&id];
        if expected.is_some_and(|value| value != id) {
            return Err(invalid("Certificate does not match the selected device").into());
        }
        if !peer.enabled {
            return Err(invalid("Peer trust is disabled").into());
        }
        if peer.role != role {
            return Err(invalid("Peer role mismatch").into());
        }
        Ok(AuthorizedPeer {
            id,
            role,
            link: link.clone(),
        })
    }
    pub(super) fn disable(&mut self, id: PeerId) -> Result<()> {
        self.peers
            .get_mut(&id)
            .ok_or_else(|| invalid("Unknown peer"))?
            .enabled = false;
        Ok(())
    }
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
