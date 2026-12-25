//! Local desktop control data. No captured input or remote-frame control API.
use crate::{
    Configuration, ConfiguredRole, Settings,
    multi_peer::{MultiPeerSettings, MultiStatus, PeerId},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopStatus {
    /// Local focused Client only. Bits 0..3 are Ctrl, Shift, Alt and Super.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_modifiers: Option<u8>,
    pub settings: Settings,
    pub phase: String,
    pub route: String,
    pub error: Option<String>,
    pub public_identity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multi: Option<MultiDeviceStatus>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiDeviceStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut_receipt: Option<crate::ShortcutReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<yalis_transport::LinkReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roster: Option<crate::interactions::DeviceRoster>,
    pub settings: MultiPeerSettings,
    pub runtime: Option<MultiStatus>,
    pub wanted: Vec<PeerId>,
}
impl DesktopStatus {
    pub fn idle(settings: Settings) -> Self {
        Self {
            applied_modifiers: None,
            settings,
            phase: "Disconnected".into(),
            route: "Host".into(),
            error: None,
            public_identity: String::new(),
            multi: None,
        }
    }
    pub fn configuration(&self) -> Configuration {
        self.multi
            .as_ref()
            .map(|m| Configuration::Multi(m.settings.clone()))
            .unwrap_or_else(|| Configuration::Pair(self.settings.clone()))
    }
    pub fn set_configuration(&mut self, configuration: Configuration) {
        if configuration.is_roster_edit_of(&self.configuration()) {
            self.settings = configuration.common();
            if let (Some(current), Configuration::Multi(settings)) =
                (&mut self.multi, configuration)
            {
                current.settings = settings;
            }
            return;
        }
        self.settings = configuration.common();
        self.multi = configuration
            .multi()
            .cloned()
            .map(|settings| MultiDeviceStatus {
                shortcut_receipt: None,
                links: None,
                roster: None,
                settings,
                runtime: None,
                wanted: Vec::new(),
            });
    }
    pub fn focus_key(&self) -> Option<String> {
        if self.phase != "Connected" || !matches!(self.route.as_str(), "Host" | "Client") {
            return None;
        }
        if self.settings.role == ConfiguredRole::Host
            && let Some(multi) = &self.multi
        {
            return multi
                .runtime
                .as_ref()
                .and_then(|r| r.focused)
                .map(|d| match d {
                    crate::multi_peer::Destination::Host => "host".into(),
                    crate::multi_peer::Destination::Peer(id) => format!("peer:{id}"),
                });
        }
        Some(self.route.clone())
    }
    pub fn focus_label(&self) -> String {
        if self.route == "Switching" {
            return "Switching".into();
        }
        if let Some(multi) = &self.multi {
            if self.settings.role == ConfiguredRole::Host {
                return multi
                    .runtime
                    .as_ref()
                    .and_then(|r| r.focused)
                    .map(|d| crate::destination_label(&multi.settings, d))
                    .unwrap_or_else(|| {
                        if multi.runtime.is_some() {
                            "Switching"
                        } else {
                            "Host"
                        }
                        .into()
                    });
            }
            return if self.input_focused() {
                "This device"
            } else {
                "Another device"
            }
            .into();
        }
        self.route.clone()
    }
    pub fn input_focused(&self) -> bool {
        if self.settings.role == ConfiguredRole::Host
            && let Some(multi) = &self.multi
        {
            return self.phase == "Connected"
                && self.route == "Host"
                && multi
                    .runtime
                    .as_ref()
                    .is_some_and(|r| r.focused == Some(crate::multi_peer::Destination::Host));
        }
        self.phase == "Connected"
            && matches!(
                (self.settings.role, self.route.as_str()),
                (ConfiguredRole::Host, "Host") | (ConfiguredRole::Client, "Client")
            )
    }
    pub fn role_name(&self) -> &'static str {
        match self.settings.role {
            ConfiguredRole::Host => "Host",
            ConfiguredRole::Client => "Client",
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", deny_unknown_fields)]
pub enum DesktopRequest {
    SetSwitch {
        change: crate::ShortcutChange,
    },
    Audio {
        poll: yalis_transport::AudioPoll,
    },
    Status {},
    Features {
        poll: crate::FeaturePoll,
    },
    Interactions {
        poll: crate::interactions::InteractionPoll,
    },
    Monitor {
        enabled: bool,
    },
    Connect {},
    Disconnect {},
    Save {
        settings: Settings,
    },
    SaveConfiguration {
        configuration: Configuration,
    },
    ConnectPeer {
        peer: PeerId,
    },
    DisconnectPeer {
        peer: PeerId,
    },
}
impl DesktopRequest {
    pub fn is_observation(&self) -> bool {
        matches!(
            self,
            Self::Status {}
                | Self::Audio { .. }
                | Self::Monitor { .. }
                | Self::Features { .. }
                | Self::Interactions { .. }
        )
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<Vec<yalis_transport::RemoteAudio>>,
    pub status: DesktopStatus,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<crate::QualitySample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<crate::FeatureReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interactions: Option<crate::interactions::InteractionReply>,
}

pub struct DesktopAction {
    pub request: DesktopRequest,
    pub reply: mpsc::SyncSender<std::result::Result<(), String>>,
}
pub struct DesktopOwner {
    pub status: Arc<Mutex<DesktopStatus>>,
    pub actions: mpsc::Receiver<DesktopAction>,
    pub quality: Arc<crate::QualityMonitor>,
    pub features: Arc<crate::FeatureHub>,
    pub interactions: Arc<crate::InteractionHub>,
}
#[derive(Clone)]
pub struct DesktopControl {
    status: Arc<Mutex<DesktopStatus>>,
    actions: mpsc::SyncSender<DesktopAction>,
    quality: Arc<crate::QualityMonitor>,
    features: Arc<crate::FeatureHub>,
    interactions: Arc<crate::InteractionHub>,
}
impl DesktopOwner {
    pub fn start_timing(&self, directory: &Path, log: &EventLog) {
        match crate::start_timing(directory, Arc::downgrade(&self.status)) {
            Ok(Some(timing)) => {
                self.quality.set_timing(timing);
                log.event(
                    "timing_started",
                    "Opt-in background component capture; no input contents",
                );
            }
            Ok(None) => (),
            Err(error) => log.event("timing_unavailable", error.to_string()),
        }
    }
    pub fn new(settings: Settings) -> (Self, DesktopControl) {
        let status = Arc::new(Mutex::new(DesktopStatus::idle(settings)));
        let (send, actions) = mpsc::sync_channel(4);
        let quality = Arc::new(crate::QualityMonitor::default());
        let features = Arc::new(crate::FeatureHub::default());
        let interactions = Arc::new(crate::InteractionHub::default());
        (
            Self {
                status: status.clone(),
                actions,
                quality: quality.clone(),
                features: features.clone(),
                interactions: interactions.clone(),
            },
            DesktopControl {
                status,
                actions: send,
                quality,
                features,
                interactions,
            },
        )
    }
    pub fn connection_intent(&self, intent: &crate::ConnectionIntent) {
        if let Some(multi) = &mut self.status.lock().unwrap().multi {
            multi.wanted = intent.peers.iter().copied().collect();
        }
    }
    pub fn publish(
        &self,
        phase: impl Into<String>,
        route: impl Into<String>,
        error: Option<String>,
    ) {
        let mut status = self.status.lock().unwrap();
        status.phase = phase.into();
        if matches!(
            status.phase.as_str(),
            "Disconnected" | "Recovering" | "Stopped"
        ) && let Some(multi) = &mut status.multi
        {
            multi.runtime = None;
        }
        status.route = route.into();
        status.error = error;
    }
}
impl DesktopControl {
    pub fn dispatch(&self, request: DesktopRequest) -> DesktopReply {
        #[cfg(target_os = "linux")]
        let edge_poll = matches!(
            request,
            DesktopRequest::Features { .. } | DesktopRequest::Interactions { .. }
        );
        let include_links = matches!(
            request,
            DesktopRequest::Status {} | DesktopRequest::Monitor { enabled: true }
        );
        let mut reply = self.dispatch_inner(request);
        #[cfg(target_os = "linux")]
        if edge_poll && reply.status.input_focused() {
            reply.status.applied_modifiers = Some(
                self.features
                    .applied_modifiers
                    .load(std::sync::atomic::Ordering::Relaxed),
            );
        }
        if reply.status.phase == "Connected"
            && let Some(multi) = &mut reply.status.multi
        {
            multi.roster = self.interactions.roster();
            if include_links {
                multi.links = self.link_report(multi);
                if multi.settings.role == ConfiguredRole::Client
                    && let Some(p) = multi.settings.peers.first()
                {
                    multi.shortcut_receipt = self
                        .interactions
                        .audio
                        .host_receipt(&p.connection.certificate_der_base64);
                }
            }
        }
        reply
    }
    fn link_report(&self, multi: &MultiDeviceStatus) -> Option<yalis_transport::LinkReport> {
        match multi.settings.role {
            ConfiguredRole::Host => {
                let run = multi.runtime.as_ref()?;
                Some(yalis_transport::LinkReport {
                    sample: run.link_sample,
                    switch: multi
                        .settings
                        .switch
                        .iter()
                        .map(|k| [k.page, k.usage])
                        .collect(),
                    rtt_us: run
                        .peers
                        .iter()
                        .filter_map(|p| Some((p.id.to_string(), p.rtt_us?)))
                        .collect(),
                })
            }
            ConfiguredRole::Client => {
                let host = multi.settings.peers.first()?;
                self.interactions
                    .audio
                    .host_report(&host.connection.certificate_der_base64)
            }
        }
    }

    fn dispatch_inner(&self, request: DesktopRequest) -> DesktopReply {
        if let DesktopRequest::Audio { mut poll } = request {
            let status = self.status.lock().unwrap().clone();
            if status.settings.role == ConfiguredRole::Host
                && let Some(multi) = &status.multi
            {
                let report = self.link_report(multi);
                for overview in poll
                    .offers
                    .values_mut()
                    .filter_map(|offer| offer.desktop.as_mut())
                {
                    overview.links.clone_from(&report);
                }
            }
            let allowed: Vec<String> = status
                .configuration()
                .multi()
                .map(|m| {
                    m.peers
                        .iter()
                        .filter(|p| p.enabled)
                        .map(|p| p.connection.certificate_der_base64.clone())
                        .collect()
                })
                .unwrap_or_default();
            let (audio, error) = match self.interactions.audio.poll(poll, &allowed) {
                Ok(p) => (Some(p), None),
                Err(e) => (None, Some(e.to_string())),
            };
            return DesktopReply {
                status,
                error,
                audio,
                quality: None,
                features: None,
                interactions: None,
            };
        }
        if let DesktopRequest::SetSwitch { change } = &request {
            let status = self.status.lock().unwrap().clone();
            if status.settings.role == ConfiguredRole::Client {
                let result = status
                    .multi
                    .as_ref()
                    .and_then(|m| m.settings.peers.first())
                    .filter(|p| p.enabled && status.phase == "Connected")
                    .ok_or_else(|| io::Error::other("Connect to the Host to edit its shortcut"))
                    .and_then(|p| {
                        self.interactions
                            .audio
                            .request_shortcut(&p.connection.certificate_der_base64, change.clone())
                    });
                return DesktopReply {
                    status,
                    error: result.err().map(|e| e.to_string()),
                    audio: None,
                    quality: None,
                    features: None,
                    interactions: None,
                };
            }
        }
        let validation = match &request {
            DesktopRequest::Save { settings } => {
                if self.status.lock().unwrap().multi.is_some() {
                    Err("Use multi-device settings to preserve the trusted roster".into())
                } else {
                    settings.validate()
                }
            }
            DesktopRequest::SaveConfiguration { configuration } => configuration.validate(),
            _ => Ok(()),
        };
        if let Err(error) = validation {
            return DesktopReply {
                status: self.status.lock().unwrap().clone(),
                error: Some(error.to_string()),
                quality: None,
                features: None,
                interactions: None,
                audio: None,
            };
        }
        if let DesktopRequest::Interactions { poll } = request {
            let status = self.status.lock().unwrap().clone();
            let (interactions, error) = if status.multi.is_some() {
                match self.interactions.poll(poll) {
                    Ok(reply) => (Some(reply), None),
                    Err(error) => (None, Some(error.to_string())),
                }
            } else {
                (None, None)
            };
            return DesktopReply {
                status,
                error,
                quality: None,
                features: None,
                interactions,
                audio: None,
            };
        }
        if let DesktopRequest::Features { poll } = request {
            let status = self.status.lock().unwrap().clone();
            if status.multi.is_some() {
                return DesktopReply {
                    status,
                    error: None,
                    quality: None,
                    features: None,
                    interactions: None,
                    audio: None,
                };
            }
            let result = self
                .features
                .poll(poll, status.settings.role, status.input_focused());
            let (features, error) = match result {
                Ok(reply) => (Some(reply), None),
                Err(e) => (None, Some(e.to_string())),
            };
            return DesktopReply {
                status,
                error,
                quality: None,
                features,
                interactions: None,
                audio: None,
            };
        }
        let quality = if let DesktopRequest::Monitor { enabled } = &request {
            Some(self.quality.observe(*enabled))
        } else {
            None
        };
        let error = if request.is_observation() {
            None
        } else {
            let (reply, received) = mpsc::sync_channel(1);
            match self.actions.try_send(DesktopAction { request, reply }) {
                Err(_) => Some("Service control queue unavailable".into()),
                Ok(()) => match received.recv_timeout(std::time::Duration::from_secs(3)) {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error),
                    Err(_) => Some(
                        "Service control response timed out; refresh status before retrying".into(),
                    ),
                },
            }
        };
        DesktopReply {
            status: self.status.lock().unwrap().clone(),
            error,
            quality,
            features: None,
            interactions: None,
            audio: None,
        }
    }
}

/// Bounded lifecycle/fault log. Call only outside capture callbacks. Never pass
/// supported key identities, text, pointer paths, credentials or packet payloads
/// here. Bounded unsupported-mapping diagnostics may identify unmapped hardware
/// codes; never use them as a trace of ordinary typing.
#[derive(Clone)]
pub struct EventLog(Arc<Mutex<PathBuf>>, u64);
impl EventLog {
    pub fn new(directory: &Path, component: &str) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        Ok(Self(
            Arc::new(Mutex::new(directory.join(format!("{component}.jsonl")))),
            1024 * 1024,
        ))
    }
    pub fn with_limit(mut self, bytes: u64) -> Self {
        self.1 = bytes.clamp(1024 * 1024, 16 * 1024 * 1024);
        self
    }
    pub fn event(&self, kind: &str, detail: impl AsRef<str>) {
        let path = self.0.lock().unwrap();
        let result = (|| -> io::Result<()> {
            if fs::metadata(&*path).is_ok_and(|m| m.len() >= self.1) {
                let previous = path.with_extension("previous.jsonl");
                if previous.exists() {
                    fs::remove_file(&previous)?;
                }
                fs::rename(&*path, previous)?;
            }
            let mut options = OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let detail: String = detail.as_ref().chars().take(2048).collect();
            let value = serde_json::json!({"time_unix_ms":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),"event":kind,"detail":detail});
            writeln!(options.open(&*path)?, "{value}")
        })();
        if let Err(error) = result {
            eprintln!("YALIS log write failed: {error}");
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn only_focused_edge_polls_get_applied_modifiers() {
        let (owner, control) = DesktopOwner::new(Settings::initial(ConfiguredRole::Client));
        owner
            .features
            .applied_modifiers
            .store(5, std::sync::atomic::Ordering::Relaxed);
        let sample = || {
            control
                .dispatch(DesktopRequest::Interactions {
                    poll: Default::default(),
                })
                .status
                .applied_modifiers
        };
        assert_eq!(sample(), None);
        owner.publish("Connected", "Client", None);
        assert_eq!(sample(), Some(5));
        assert_eq!(
            control
                .dispatch(DesktopRequest::Status {})
                .status
                .applied_modifiers,
            None
        );
        owner.publish("Connected", "Host", None);
        assert_eq!(sample(), None);
        owner.status.lock().unwrap().settings.role = ConfiguredRole::Host;
        owner.features.set_host_modifiers(2);
        assert_eq!(sample(), Some(2));
        owner.publish("Recovering", "Client", None);
        assert_eq!(sample(), None);
    }
}
