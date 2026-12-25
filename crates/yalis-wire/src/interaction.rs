//! Optional v2 UI/clipboard protocol. None of these messages grants input.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io};

pub const INTERACTION_CAPABILITY: u64 = 1 << 9;
pub const FILE_CAPABILITY: u64 = 1 << 15;
pub const FILE_BYTES: usize = 1024 * 1024 * 1024;
pub const FILE_CHOICE_MS: u64 = 300_000;
pub const EDGE_CONTROL_CAPABILITY: u64 = 1 << 11;
pub const INTERACTION_PACKET_LIMIT: usize = 32 * 1024;
pub const INTERACTION_QUEUE: usize = 8;
pub const DEVICE_LIMIT: usize = 17;
pub const CLIPBOARD_BYTES: usize = 8 * 1024 * 1024;
pub const CLIPBOARD_PART_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum SelectorAction {
    TogglePrevious,
    ToggleEdges,
    Paste,
    Open,
    Step { reverse: bool },
    Confirm,
    PointerConfirm,
    Choose { index: usize },
    FastChoose { index: usize },
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum DeviceTarget {
    Host,
    Peer(String),
}
impl DeviceTarget {
    pub fn validate(&self) -> io::Result<()> {
        if let Self::Peer(id) = self
            && (id.len() != 32
                || id
                    .bytes()
                    .any(|b| !b.is_ascii_digit() && !(b'a'..=b'f').contains(&b))
                || id.bytes().all(|b| b == b'0'))
        {
            return Err(invalid("Invalid roster device identity"));
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasteShortcut {
    pub key: u16,
    pub modifiers: u8,
}
impl PasteShortcut {
    pub fn validate(&self) -> io::Result<()> {
        if self.key == 0
            || self.key > 0xdf
            || self.modifiers > 15
            || (self.key == 0x19 && self.modifiers == 1)
        {
            return Err(invalid("Invalid paste shortcut"));
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeControl {
    pub enabled: bool,
    pub shortcut: Option<PasteShortcut>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edges: Option<EdgeControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste_shortcut: Option<PasteShortcut>,
    pub selector: bool,
    pub text: bool,
    pub png: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub files: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InteractionScope {
    pub run: [u8; 16],
    pub revision: u64,
    pub selection: u64,
}
impl InteractionScope {
    pub fn validate(&self) -> io::Result<()> {
        if self.run == [0; 16]
            || self.revision == 0
            || self.revision == u64::MAX
            || self.selection == u64::MAX
        {
            return Err(invalid("Invalid interaction scope"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceEntry {
    pub target: DeviceTarget,
    pub label: String,
    pub ready: bool,
    pub capabilities: UiCapabilities,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceRoster {
    pub scope: InteractionScope,
    pub receiver: DeviceTarget,
    pub focused: Option<DeviceTarget>,
    pub entries: Vec<DeviceEntry>,
}
impl DeviceRoster {
    pub fn validate(&self) -> io::Result<()> {
        self.scope.validate()?;
        if self.entries.is_empty() || self.entries.len() > DEVICE_LIMIT {
            return Err(invalid("Device roster size limit"));
        }
        let mut targets = BTreeSet::new();
        for entry in &self.entries {
            entry.target.validate()?;
            if let Some(binding) = entry.capabilities.edges.and_then(|e| e.shortcut) {
                binding.validate()?;
            }
            if let Some(binding) = entry.capabilities.paste_shortcut {
                binding.validate()?;
            }
            if entry.label.trim().is_empty()
                || entry.label.len() > 64
                || entry.label.chars().any(char::is_control)
                || !targets.insert(entry.target.clone())
            {
                return Err(invalid("Invalid or duplicate roster entry"));
            }
        }
        if !targets.contains(&DeviceTarget::Host)
            || !targets.contains(&self.receiver)
            || self.focused.as_ref().is_some_and(|d| !targets.contains(d))
        {
            return Err(invalid("Roster references an unknown device"));
        }
        Ok(())
    }
    /// Indices include unavailable entries; they must never shift as peers join.
    pub fn numbered_target(&self, index: usize) -> Option<&DeviceTarget> {
        self.entries
            .get(index)
            .filter(|entry| index < 9 && entry.ready)
            .map(|e| &e.target)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuKind {
    Devices,
    ClipboardSources,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum MenuAction {
    Open {
        kind: MenuKind,
        roster: DeviceRoster,
        selected: Option<DeviceTarget>,
    },
    Step {
        reverse: bool,
    },
    Confirm,
    PointerConfirm,
    Close,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardFormat {
    Text,
    Png,
    File,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InteractionControl {
    Capabilities {
        capabilities: UiCapabilities,
    },
    SetEdges {
        id: u64,
        enabled: bool,
    },
    EdgesApplied {
        id: u64,
        enabled: bool,
    },
    Roster {
        roster: DeviceRoster,
    },
    Menu {
        id: u64,
        scope: InteractionScope,
        action: MenuAction,
    },
    MenuReady {
        id: u64,
        scope: InteractionScope,
    },
    MenuSelected {
        id: u64,
        scope: InteractionScope,
        target: DeviceTarget,
    },
    MenuCancelled {
        id: u64,
        scope: InteractionScope,
    },
    RequestPaste {
        id: u64,
        scope: InteractionScope,
    },
    SelectDevice {
        id: u64,
        scope: InteractionScope,
        target: DeviceTarget,
    },
    PasteUnavailable {
        request: u64,
    },
    Paste {
        id: u64,
        scope: InteractionScope,
        source: DeviceTarget,
    },
    FileSaved {
        id: u64,
        scope: InteractionScope,
    },
    FileChoice {
        id: u64,
        copy: bool,
    },
    ClipboardRead {
        id: u64,
        formats: Vec<ClipboardFormat>,
    },
    ClipboardOffer {
        request: u64,
        transfer: u64,
        scope: InteractionScope,
        source: DeviceTarget,
    },
    ClipboardCancel {
        id: u64,
    },
    ClipboardReady {
        id: u64,
        scope: InteractionScope,
    },
    ClipboardAccepted {
        id: u64,
        scope: InteractionScope,
    },
    ClipboardDone {
        id: u64,
        scope: InteractionScope,
    },
}
impl InteractionControl {
    /// Old optional-lane peers keep their exact v2 JSON schema.
    pub fn for_peer(self, edges: bool) -> Option<Self> {
        self.for_features(edges, false)
    }
    pub fn for_features(mut self, edges: bool, files: bool) -> Option<Self> {
        if !files {
            match &mut self {
                Self::Capabilities { capabilities } => capabilities.files = false,
                Self::Roster { roster }
                | Self::Menu {
                    action: MenuAction::Open { roster, .. },
                    ..
                } => {
                    for entry in &mut roster.entries {
                        entry.capabilities.files = false;
                    }
                }
                Self::FileChoice { .. } | Self::FileSaved { .. } => return None,
                Self::ClipboardRead { formats, .. } => {
                    formats.retain(|f| *f != ClipboardFormat::File)
                }
                _ => (),
            }
        }
        if edges {
            return Some(self);
        }
        fn roster(r: &mut DeviceRoster) {
            for e in &mut r.entries {
                e.capabilities.edges = None;
            }
        }
        match &mut self {
            Self::Capabilities { capabilities } => capabilities.edges = None,
            Self::Roster { roster: r } => roster(r),
            Self::Menu {
                action: MenuAction::Open { roster: r, .. },
                ..
            } => roster(r),
            Self::SetEdges { .. } | Self::EdgesApplied { .. } => return None,
            _ => (),
        }
        Some(self)
    }
    pub fn validate(&self) -> io::Result<()> {
        match self {
            Self::Capabilities { capabilities } => {
                if let Some(binding) = capabilities.edges.and_then(|e| e.shortcut) {
                    binding.validate()?;
                }
                if let Some(binding) = capabilities.paste_shortcut {
                    binding.validate()?;
                }
            }
            Self::Roster { roster } => roster.validate()?,
            Self::ClipboardRead { id, formats } => {
                nonzero(*id)?;
                if formats.is_empty()
                    || formats.len() > 3
                    || formats
                        .iter()
                        .enumerate()
                        .any(|(i, f)| formats[..i].contains(f))
                {
                    return Err(invalid("Clipboard format capability limit"));
                }
            }
            Self::SetEdges { id, .. }
            | Self::EdgesApplied { id, .. }
            | Self::FileChoice { id, .. }
            | Self::ClipboardCancel { id } => nonzero(*id)?,
            Self::PasteUnavailable { request } => nonzero(*request)?,
            Self::RequestPaste { id, scope }
            | Self::FileSaved { id, scope }
            | Self::ClipboardReady { id, scope }
            | Self::ClipboardAccepted { id, scope }
            | Self::ClipboardDone { id, scope } => {
                nonzero(*id)?;
                scope.validate()?;
            }
            Self::Menu { id, scope, action } => {
                nonzero(*id)?;
                scope.validate()?;
                if let MenuAction::Open {
                    roster, selected, ..
                } = action
                {
                    roster.validate()?;
                    if roster.scope != *scope
                        || selected.as_ref().is_some_and(|d| {
                            !roster.entries.iter().any(|e| &e.target == d && e.ready)
                        })
                    {
                        return Err(invalid("Stale menu roster or unavailable highlight"));
                    }
                }
            }
            Self::MenuReady { id, scope } | Self::MenuCancelled { id, scope } => {
                nonzero(*id)?;
                scope.validate()?;
            }
            Self::MenuSelected { id, scope, target }
            | Self::SelectDevice { id, scope, target }
            | Self::Paste {
                id,
                scope,
                source: target,
            } => {
                nonzero(*id)?;
                scope.validate()?;
                target.validate()?;
            }
            Self::ClipboardOffer {
                request,
                transfer,
                scope,
                source,
            } => {
                nonzero(*request)?;
                nonzero(*transfer)?;
                scope.validate()?;
                source.validate()?;
            }
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClipboardData {
    FileOffer {
        id: u64,
        path: String,
        size: u64,
    },
    Start {
        id: u64,
        format: ClipboardFormat,
        size: usize,
    },
    Chunk {
        id: u64,
        offset: usize,
        data: String,
    },
    End {
        id: u64,
    },
    Error {
        id: u64,
    },
}
impl ClipboardData {
    pub fn id(&self) -> u64 {
        match *self {
            Self::FileOffer { id, .. }
            | Self::Start { id, .. }
            | Self::Chunk { id, .. }
            | Self::End { id }
            | Self::Error { id } => id,
        }
    }
    pub fn validate(&self) -> io::Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        nonzero(self.id())?;
        match self {
            Self::FileOffer { path, .. }
                if path.is_empty() || path.len() > 4096 || path.contains(char::is_control) =>
            {
                return Err(invalid("Invalid offered path"));
            }
            Self::Start { size, format, .. }
                if *size
                    > if *format == ClipboardFormat::File {
                        FILE_BYTES
                    } else {
                        CLIPBOARD_BYTES
                    } =>
            {
                return Err(invalid("Clipboard size limit"));
            }
            Self::Chunk { offset, data, .. } => {
                if *offset > FILE_BYTES || data.len() > CLIPBOARD_PART_BYTES.div_ceil(3) * 4 {
                    return Err(invalid("Clipboard chunk limit"));
                }
                let bytes = STANDARD
                    .decode(data)
                    .map_err(|_| invalid("Invalid clipboard chunk encoding"))?;
                if bytes.is_empty()
                    || bytes.len() > CLIPBOARD_PART_BYTES
                    || bytes.len() > FILE_BYTES - offset
                {
                    return Err(invalid("Clipboard chunk size limit"));
                }
            }
            _ => (),
        }
        Ok(())
    }
}
fn nonzero(id: u64) -> io::Result<()> {
    if id == 0 || id == u64::MAX {
        Err(invalid("Invalid interaction request"))
    } else {
        Ok(())
    }
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Acknowledged private UI mailbox; generation changes discard old local work.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InteractionPoll {
    pub generation: u64,
    pub ack_control: u64,
    pub ack_data: u64,
    pub sequence_control: u64,
    pub sequence_data: u64,
    pub control: Option<InteractionControl>,
    pub data: Option<ClipboardData>,
    pub capabilities: UiCapabilities,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InteractionReply {
    pub generation: u64,
    pub accepted_control: u64,
    pub accepted_data: u64,
    pub control: Option<(u64, InteractionControl)>,
    pub data: Option<(u64, ClipboardData)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_peers_never_receive_edge_fields_or_new_commands() {
        let edges = EdgeControl {
            enabled: false,
            shortcut: Some(PasteShortcut {
                key: 0x44,
                modifiers: 1,
            }),
        };
        let caps = UiCapabilities {
            edges: Some(edges),
            ..Default::default()
        };
        let current = InteractionControl::Capabilities { capabilities: caps };
        assert_eq!(current.clone().for_peer(true), Some(current.clone()));
        assert!(matches!(
            current.for_peer(false).unwrap(),
            InteractionControl::Capabilities {
                capabilities: UiCapabilities { edges: None, .. }
            }
        ));
        let mut r = roster();
        for device in &mut r.entries {
            device.capabilities = caps;
        }
        for packet in [
            InteractionControl::Roster { roster: r.clone() },
            InteractionControl::Menu {
                id: 1,
                scope: r.scope,
                action: MenuAction::Open {
                    kind: MenuKind::Devices,
                    selected: None,
                    roster: r,
                },
            },
        ] {
            let aware = packet.clone().for_peer(true).unwrap();
            aware.validate().unwrap();
            assert_eq!(aware, packet);
            let legacy = packet.for_peer(false).unwrap();
            legacy.validate().unwrap();
            let legacy_roster = match legacy {
                InteractionControl::Roster { roster }
                | InteractionControl::Menu {
                    action: MenuAction::Open { roster, .. },
                    ..
                } => roster,
                _ => unreachable!(),
            };
            assert!(
                legacy_roster
                    .entries
                    .iter()
                    .all(|d| d.capabilities.edges.is_none())
            );
        }
        for packet in [
            InteractionControl::SetEdges {
                id: 1,
                enabled: false,
            },
            InteractionControl::EdgesApplied {
                id: 1,
                enabled: false,
            },
        ] {
            packet.validate().unwrap();
            assert_eq!(packet.for_peer(false), None);
        }
        assert!(
            InteractionControl::SetEdges {
                id: 0,
                enabled: false
            }
            .validate()
            .is_err()
        );
    }
    fn roster() -> DeviceRoster {
        DeviceRoster {
            scope: InteractionScope {
                run: [1; 16],
                revision: 1,
                selection: 0,
            },
            receiver: DeviceTarget::Host,
            focused: Some(DeviceTarget::Host),
            entries: vec![
                DeviceEntry {
                    target: DeviceTarget::Host,
                    label: "Host".into(),
                    ready: true,
                    capabilities: UiCapabilities::default(),
                },
                DeviceEntry {
                    target: DeviceTarget::Peer("11111111111111111111111111111111".into()),
                    label: "Offline".into(),
                    ready: false,
                    capabilities: UiCapabilities::default(),
                },
                DeviceEntry {
                    target: DeviceTarget::Peer("22222222222222222222222222222222".into()),
                    label: "Ready".into(),
                    ready: true,
                    capabilities: UiCapabilities::default(),
                },
            ],
        }
    }
    #[test]
    fn stable_numbers_do_not_compact_around_offline_devices() {
        let r = roster();
        r.validate().unwrap();
        assert!(r.numbered_target(1).is_none());
        assert_eq!(r.numbered_target(2), Some(&r.entries[2].target));
        assert!(r.numbered_target(9).is_none());
    }
    #[test]
    fn roster_rejects_unknown_duplicate_or_unbounded_identity() {
        let mut r = roster();
        r.entries[1].target = DeviceTarget::Host;
        assert!(r.validate().is_err());
        let mut r = roster();
        r.receiver = DeviceTarget::Peer("3".repeat(32));
        assert!(r.validate().is_err());
        let mut r = roster();
        r.entries[0].label = "x".repeat(65);
        assert!(r.validate().is_err());
        let mut r = roster();
        r.scope.run = [0; 16];
        assert!(r.validate().is_err());
    }
    #[test]
    fn menu_rejects_stale_or_unavailable_initial_selection() {
        let r = roster();
        let mut scope = r.scope;
        scope.revision += 1;
        let action = MenuAction::Open {
            kind: MenuKind::Devices,
            selected: Some(r.entries[1].target.clone()),
            roster: r.clone(),
        };
        assert!(
            InteractionControl::Menu {
                id: 1,
                scope: r.scope,
                action: action.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            InteractionControl::Menu {
                id: 1,
                scope,
                action
            }
            .validate()
            .is_err()
        );
    }
    #[test]
    fn clipboard_rejects_oversize_empty_and_bad_base64_without_payload_errors() {
        assert!(
            ClipboardData::Start {
                id: 1,
                format: ClipboardFormat::Text,
                size: CLIPBOARD_BYTES + 1
            }
            .validate()
            .is_err()
        );
        for data in [
            "".to_owned(),
            "not base64".to_owned(),
            "A".repeat(CLIPBOARD_PART_BYTES * 2),
        ] {
            assert!(
                ClipboardData::Chunk {
                    id: 1,
                    offset: 0,
                    data
                }
                .validate()
                .is_err()
            );
        }
        assert!(ClipboardData::End { id: 0 }.validate().is_err());
    }
}
