//! Per-identity local routes; the old flat file remains a rollback projection.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};
use yalis_audio::app::Settings;
use yalis_service::{ConfiguredRole, multi_peer::TrustedPeer};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Route {
    pub send: bool,
    pub receive: bool,
    pub input: Option<String>,
    pub output: Option<String>,
}
impl Route {
    pub fn enabled(&self) -> bool {
        self.send || self.receive
    }
    pub fn settings(&self, peer: &TrustedPeer) -> Settings {
        Settings {
            peer: Some(peer.id.to_string()),
            send: self.send,
            receive: self.receive,
            input: self.input.clone(),
            output: self.output.clone(),
        }
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub peers: BTreeMap<String, Route>,
}
impl Preferences {
    pub fn migrate(old: Settings, peers: &[TrustedPeer], role: ConfiguredRole) -> Self {
        let mut result = Self::default();
        if let Some(peer) = peers.iter().find(|p| {
            if role == ConfiguredRole::Host {
                old.peer.as_deref() == Some(&p.id.to_string())
            } else {
                p.enabled
            }
        }) {
            result.peers.insert(
                peer.connection.certificate_der_base64.clone(),
                Route {
                    send: old.send,
                    receive: old.receive,
                    input: old.input,
                    output: old.output,
                },
            );
        }
        result
    }
    pub fn validate(&self) -> io::Result<()> {
        if self.peers.len() > 64 {
            return Err(io::Error::other("Too many configured audio peers"));
        }
        for (key, route) in &self.peers {
            if key.is_empty() || key.len() > 8192 || key.chars().any(char::is_control) {
                return Err(io::Error::other("Invalid audio peer identity"));
            }
            Settings {
                input: route.input.clone(),
                output: route.output.clone(),
                ..Settings::default()
            }
            .validate()?;
        }
        Ok(())
    }
    pub fn discard_untrusted_consent(&mut self, peers: &[TrustedPeer]) {
        for (key, route) in &mut self.peers {
            if !peers
                .iter()
                .any(|p| p.enabled && p.connection.certificate_der_base64 == *key)
            {
                route.send = false;
                route.receive = false;
            }
        }
    }
    pub fn respect_legacy(&mut self, old: &Settings, peers: &[TrustedPeer], role: ConfiguredRole) {
        for (key, route) in &mut self.peers {
            if !route.enabled() {
                continue;
            }
            let selected = peers.iter().any(|p| {
                p.connection.certificate_der_base64 == *key
                    && (old.peer.as_deref() == Some(&p.id.to_string())
                        || (role == ConfiguredRole::Client && old.peer.is_none()))
            });
            // A rolled-back UI may disable a route or choose different endpoints.
            // It cannot grant a new identity consent through the old flat file.
            if selected {
                route.send &= old.send;
                route.receive &= old.receive;
                route.input = old.input.clone();
                route.output = old.output.clone();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yalis_service::{PeerSettings, multi_peer::PeerId};
    fn peer(id: u128, identity: &str) -> TrustedPeer {
        TrustedPeer {
            id: format!("{id:032x}").parse::<PeerId>().unwrap(),
            label: format!("Device {id}"),
            enabled: true,
            connect_automatically: false,
            role: ConfiguredRole::Client,
            connection: PeerSettings {
                endpoint: "127.0.0.1:24192".parse().unwrap(),
                certificate_der_base64: identity.into(),
            },
        }
    }
    #[test]
    fn migration_preserves_both_routes_and_local_endpoints() {
        let peers = [peer(1, "one"), peer(2, "two")];
        let old = Settings {
            peer: Some(peers[1].id.to_string()),
            send: true,
            receive: true,
            input: Some("input-id".into()),
            output: Some("output-id".into()),
        };
        let prefs = Preferences::migrate(old.clone(), &peers, ConfiguredRole::Host);
        assert_eq!(prefs.peers["two"].settings(&peers[1]), old);
        assert!(!prefs.peers.contains_key("one"));
        prefs.validate().unwrap();
        let client = Preferences::migrate(old, &peers[..1], ConfiguredRole::Client);
        assert!(client.peers["one"].send && client.peers["one"].receive);
    }
    #[test]
    fn endpoint_choices_follow_identity_not_name_order_or_address() {
        let p = peer(1, "original");
        let mut prefs = Preferences::migrate(
            Settings {
                peer: Some(p.id.to_string()),
                receive: true,
                output: Some("speakers".into()),
                ..Settings::default()
            },
            &[p],
            ConfiguredRole::Host,
        );
        prefs.discard_untrusted_consent(&[peer(1, "replacement")]);
        assert!(!prefs.peers["original"].enabled());
        assert_eq!(prefs.peers["original"].output.as_deref(), Some("speakers"));
        assert!(!prefs.peers.contains_key("replacement"));
    }
    #[test]
    fn independent_audio_peers_can_be_enabled_together() {
        let mut prefs = Preferences::default();
        prefs.peers.insert(
            "one".into(),
            Route {
                receive: true,
                ..Route::default()
            },
        );
        prefs.peers.insert(
            "two".into(),
            Route {
                output: Some("other-output".into()),
                ..Route::default()
            },
        );
        prefs.validate().unwrap();
        prefs.peers.get_mut("two").unwrap().send = true;
        prefs.validate().unwrap();
    }
    #[test]
    fn rollback_changes_cannot_resurrect_capture_or_redirect_consent() {
        let peers = [peer(1, "one"), peer(2, "two")];
        let enabled = Settings {
            peer: Some(peers[0].id.to_string()),
            send: true,
            receive: true,
            ..Settings::default()
        };
        let mut prefs = Preferences::migrate(enabled.clone(), &peers, ConfiguredRole::Host);
        let mut old = enabled.clone();
        old.send = false;
        old.output = Some("changed-speakers".into());
        prefs.respect_legacy(&old, &peers, ConfiguredRole::Host);
        assert!(!prefs.peers["one"].send && prefs.peers["one"].receive);
        assert_eq!(
            prefs.peers["one"].output.as_deref(),
            Some("changed-speakers")
        );
        old.peer = Some(peers[1].id.to_string());
        prefs.respect_legacy(&old, &peers, ConfiguredRole::Host);
        assert!(prefs.peers["one"].receive);
        assert!(!prefs.peers.contains_key("two"));
        prefs.respect_legacy(&enabled, &peers, ConfiguredRole::Host);
        assert!(!prefs.peers["one"].send);
    }
}

/// Independent file keeps older consent documents readable on rollback.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Levels {
    pub peers: BTreeMap<String, u8>,
}
impl Levels {
    pub fn validate(&self) -> io::Result<()> {
        if self.peers.len() > 64
            || self.peers.iter().any(|(key, level)| {
                key.is_empty()
                    || key.len() > 8192
                    || key.chars().any(char::is_control)
                    || *level > 100
            })
        {
            return Err(io::Error::other("Invalid local audio volume"));
        }
        Ok(())
    }
    pub fn get(&self, key: &str) -> u8 {
        self.peers.get(key).copied().unwrap_or(100)
    }
}
#[cfg(test)]
mod level_tests {
    use super::*;
    #[test]
    fn volume_is_identity_bound_and_absent_levels_are_unity() {
        let mut levels = Levels::default();
        assert_eq!(levels.get("first"), 100);
        levels.peers.insert("first".into(), 35);
        levels.validate().unwrap();
        assert_eq!(levels.get("first"), 35);
        assert_eq!(levels.get("replacement"), 100);
        levels.peers.insert("second".into(), 101);
        assert!(levels.validate().is_err());
    }
}
