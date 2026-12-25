//! Interactive desktop agent. Never captures network input or owns the service.
use crate::{
    preferences::{Edge, Modifier, Preferences},
    shortcut,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    collections::VecDeque,
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use yalis_service::{
    CLIPBOARD_LIMIT, ConfiguredRole, DesktopRequest, EventLog, FEATURE_CHUNK, FeaturePacket,
    FeaturePoll, desktop_request,
};
#[cfg(target_os = "linux")]
#[path = "features_x11.rs"]
mod platform;
#[cfg(windows)]
#[allow(unsafe_code)]
#[path = "features_windows.rs"]
mod platform;

#[path = "multi_edges.rs"]
mod multi_edges;

#[path = "multi_features.rs"]
mod multi;

pub fn binding(text: &str) -> io::Result<Vec<yalis_service::SwitchKey>> {
    if text.len() > 64 {
        return Err(io::Error::other("Paste shortcut is too long"));
    }
    let keys = shortcut::parse(text).map_err(io::Error::other)?;
    if keys.is_empty()
        || keys.len() > 5
        || keys
            .iter()
            .filter(|k| !(0xe0..=0xe7).contains(&k.usage))
            .count()
            != 1
    {
        return Err(io::Error::other(
            "Paste shortcut requires one key and optional modifiers",
        ));
    }
    if keys.iter().any(|k| k.usage == 0x19)
        && keys
            .iter()
            .filter(|k| (0xe0..=0xe7).contains(&k.usage))
            .all(|k| matches!(k.usage, 0xe0 | 0xe4))
        && keys.iter().any(|k| matches!(k.usage, 0xe0 | 0xe4))
    {
        return Err(io::Error::other(
            "Paste shortcut cannot be Ctrl+V: that is the generated paste action",
        ));
    }
    let distinct: std::collections::BTreeSet<_> = keys.iter().map(|k| (k.page, k.usage)).collect();
    if distinct.len() != keys.len() {
        return Err(io::Error::other("Duplicate paste shortcut key"));
    }
    Ok(keys)
}
#[derive(Clone, Copy, Default)]
pub(super) struct Position {
    pub x: i32,
    pub y: i32,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}
impl Position {
    fn near(self, edge: Edge, band: i32) -> bool {
        if self.width <= 0 || self.height <= 0 {
            return false;
        }
        let left = self.x - self.left < band;
        let right = self.left + self.width - 1 - self.x < band;
        let top = self.y - self.top < band;
        let bottom = self.top + self.height - 1 - self.y < band;
        match edge {
            Edge::Left => left,
            Edge::Right => right,
            Edge::Top => top,
            Edge::Bottom => bottom,
            Edge::TopLeft => top && left,
            Edge::TopRight => top && right,
            Edge::BottomLeft => bottom && left,
            Edge::BottomRight => bottom && right,
        }
    }
}
#[derive(Default)]
struct EdgeTrigger {
    armed: bool,
    focused: bool,
    key_down: bool,
}
impl EdgeTrigger {
    fn observe(
        &mut self,
        position: Position,
        prefs: &Preferences,
        focused: bool,
        key: bool,
    ) -> bool {
        self.observe_settings(
            position,
            (
                prefs.edge_enabled,
                prefs.edge,
                prefs.edge_modifier,
                prefs.edge_allow_held_key,
            ),
            focused,
            key,
        )
    }
    fn observe_device(
        &mut self,
        position: Position,
        rule: &crate::preferences::DeviceEdge,
        focused: bool,
        key: bool,
    ) -> bool {
        self.observe_settings(
            position,
            (rule.enabled, rule.edge, rule.modifier, rule.allow_held_key),
            focused,
            key,
        )
    }
    fn observe_settings(
        &mut self,
        position: Position,
        settings: (bool, Edge, Modifier, bool),
        focused: bool,
        key: bool,
    ) -> bool {
        let (enabled, edge, modifier, allow_held) = settings;
        let pressed = key && !self.key_down;
        self.key_down = key;
        if !focused || !enabled {
            self.focused = false;
            self.armed = false;
            return false;
        }
        if !self.focused {
            self.focused = true;
            self.armed = false;
        }
        if !position.near(edge, 8) {
            self.armed = true;
        }
        let activate = if modifier == Modifier::None {
            true
        } else if allow_held {
            key
        } else {
            pressed
        };
        if self.armed && activate && position.near(edge, 2) {
            self.armed = false;
            return true;
        }
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeProgress {
    Waiting,
    Send,
    Cancelled,
    Expired,
}

/// Mailbox acceptance is not switch completion: the source may still be busy
/// draining capture. Retry the same role/epoch, never an unqualified toggle.
struct EdgeRequest {
    context: (u64, u64, ConfiguredRole),
    config: (Edge, Modifier, bool),
    started: Instant,
    next: Instant,
    attempts: u32,
}
impl EdgeRequest {
    fn new(now: Instant, context: (u64, u64, ConfiguredRole), prefs: &Preferences) -> Self {
        Self {
            context,
            config: (prefs.edge, prefs.edge_modifier, prefs.edge_allow_held_key),
            started: now,
            next: now,
            attempts: 0,
        }
    }
    fn progress(
        &self,
        now: Instant,
        context: (u64, u64, ConfiguredRole),
        prefs: &Preferences,
        focused: bool,
        position: Position,
        key: bool,
    ) -> EdgeProgress {
        if context != self.context
            || !focused
            || !prefs.edge_enabled
            || self.config != (prefs.edge, prefs.edge_modifier, prefs.edge_allow_held_key)
            || !position.near(prefs.edge, 2)
            || (prefs.edge_allow_held_key && prefs.edge_modifier != Modifier::None && !key)
        {
            EdgeProgress::Cancelled
        } else if now.duration_since(self.started) >= Duration::from_secs(1) {
            EdgeProgress::Expired
        } else if now >= self.next {
            EdgeProgress::Send
        } else {
            EdgeProgress::Waiting
        }
    }
    fn sent(&mut self, now: Instant) {
        self.attempts += 1;
        self.next = now + Duration::from_millis(100);
    }
}

pub struct Agent {
    stop: Arc<AtomicBool>,
}
impl Drop for Agent {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
impl Agent {
    pub fn start(directory: PathBuf, log: Option<EventLog>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let ended = stop.clone();
        std::thread::spawn(move || {
            while !ended.load(Ordering::Acquire) {
                if let Err(e) = run(directory.clone(), ended.clone(), log.clone()) {
                    log_error(&log, "desktop_features_restarting", e);
                }
                if !ended.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        });
        Self { stop }
    }
}
struct Transfer {
    id: u64,
    started: Instant,
    mime: String,
    size: usize,
    bytes: Vec<u8>,
    focus: (ConfiguredRole, String),
    target: u64,
    route: u64,
}
struct Pending {
    id: u64,
    started: Instant,
    focus: (ConfiguredRole, String),
    target: u64,
    route: u64,
}
struct Payload {
    mime: String,
    bytes: Vec<u8>,
}
enum ClipboardJob {
    ReadWithFiles(u64),
    Read(u64),
    Write(u64, Payload),
}
enum ClipboardResult {
    File(u64, crate::file_paste::LocalFile),
    Read(u64, io::Result<Payload>),
    Written(u64, io::Result<()>),
}
fn clipboard_worker() -> (
    mpsc::SyncSender<ClipboardJob>,
    mpsc::Receiver<ClipboardResult>,
) {
    let (send, receive) = mpsc::sync_channel(1);
    let (results, reader) = mpsc::sync_channel(2);
    std::thread::spawn(move || {
        let mut clipboard = arboard::Clipboard::new().map_err(io::Error::other);
        while let Ok(job) = receive.recv() {
            if clipboard.is_err() {
                clipboard = arboard::Clipboard::new().map_err(io::Error::other);
            }
            let result = match job {
                ClipboardJob::ReadWithFiles(id) => match &mut clipboard {
                    Ok(c) => match read_clipboard(c) {
                        Ok(payload) => {
                            if let Some(file) = (payload.mime.starts_with("text/"))
                                .then(|| {
                                    std::str::from_utf8(&payload.bytes)
                                        .ok()
                                        .and_then(crate::file_paste::LocalFile::from_text)
                                })
                                .flatten()
                            {
                                ClipboardResult::File(id, file)
                            } else {
                                ClipboardResult::Read(id, Ok(payload))
                            }
                        }
                        Err(e) => ClipboardResult::Read(id, Err(e)),
                    },
                    Err(e) => ClipboardResult::Read(id, Err(io::Error::other(e.to_string()))),
                },
                ClipboardJob::Read(id) => ClipboardResult::Read(
                    id,
                    match &mut clipboard {
                        Ok(c) => read_clipboard(c),
                        Err(e) => Err(io::Error::other(e.to_string())),
                    },
                ),
                ClipboardJob::Write(id, payload) => ClipboardResult::Written(
                    id,
                    match &mut clipboard {
                        Ok(c) => write_clipboard(c, payload),
                        Err(e) => Err(io::Error::other(e.to_string())),
                    },
                ),
            };
            if results.send(result).is_err() {
                return;
            }
        }
    });
    (send, reader)
}
fn read_clipboard(c: &mut arboard::Clipboard) -> io::Result<Payload> {
    if let Ok(files) = c.get().file_list()
        && !files.is_empty()
    {
        let [path] = files.as_slice() else {
            return Err(io::Error::other("Select a single clipboard file"));
        };
        let text = path
            .to_str()
            .ok_or_else(|| io::Error::other("Clipboard path is not valid Unicode"))?;
        return Ok(Payload {
            mime: "text/plain;charset=utf-8".into(),
            bytes: text.as_bytes().to_vec(),
        });
    }
    if let Ok(image) = c.get_image() {
        if image.bytes.len() > 64 * 1024 * 1024 {
            return Err(io::Error::other(
                "Clipboard image exceeds decoded size limit",
            ));
        }
        let width = u32::try_from(image.width).map_err(io::Error::other)?;
        let height = u32::try_from(image.height).map_err(io::Error::other)?;
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::write_buffer_with_format(
            &mut bytes,
            &image.bytes,
            width,
            height,
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        )
        .map_err(io::Error::other)?;
        let bytes = bytes.into_inner();
        if bytes.len() > CLIPBOARD_LIMIT {
            return Err(io::Error::other("Clipboard transfer exceeds 8 MiB"));
        }
        return Ok(Payload {
            mime: "image/png".into(),
            bytes,
        });
    }
    let text = c.get_text().map_err(io::Error::other)?;
    if text.len() > CLIPBOARD_LIMIT {
        return Err(io::Error::other("Clipboard transfer exceeds 8 MiB"));
    }
    Ok(Payload {
        mime: "text/plain;charset=utf-8".into(),
        bytes: text.into_bytes(),
    })
}
fn write_clipboard(c: &mut arboard::Clipboard, payload: Payload) -> io::Result<()> {
    if payload.mime == "text/plain;charset=utf-8" {
        return c
            .set_text(String::from_utf8(payload.bytes).map_err(io::Error::other)?)
            .map_err(io::Error::other);
    }
    let mut reader = image::ImageReader::with_format(
        std::io::Cursor::new(payload.bytes),
        image::ImageFormat::Png,
    );
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(io::Error::other)?.into_rgba8();
    c.set_image(arboard::ImageData {
        width: image.width() as usize,
        height: image.height() as usize,
        bytes: std::borrow::Cow::Owned(image.into_raw()),
    })
    .map_err(io::Error::other)
}
fn log_error(log: &Option<EventLog>, event: &str, error: impl ToString) {
    if let Some(log) = log {
        log.event(event, error.to_string());
    }
}
fn run(directory: PathBuf, stop: Arc<AtomicBool>, log: Option<EventLog>) -> io::Result<()> {
    let mut platform = platform::Desktop::new()?;
    let (clipboard, results) = clipboard_worker();
    let mut preferences = Preferences::default();
    let mut next_preferences = Instant::now();
    let mut generation = 0;
    let mut sequence = 0;
    let mut ack = 0;
    let mut outgoing = VecDeque::new();
    let mut pending: Option<Pending> = None;
    let mut transfer: Option<Transfer> = None;
    let mut paste: Option<Pending> = None;
    let mut edge = EdgeTrigger::default();
    let mut edge_request: Option<EdgeRequest> = None;
    let mut next_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let mut serving: Option<(u64, Instant, bool)> = None;
    let mut last_error = String::new();
    while !stop.load(Ordering::Acquire) {
        if Instant::now() >= next_preferences {
            if let Ok(p) = Preferences::load(&crate::preferences::path()) {
                preferences = p;
            }
            next_preferences = Instant::now() + Duration::from_secs(1);
        }
        let poll = FeaturePoll {
            generation,
            ack,
            sequence,
            outgoing: outgoing.front().cloned(),
        };
        let reply = match desktop_request(&directory, &DesktopRequest::Features { poll }) {
            Ok(reply) => reply,
            Err(e) => {
                #[cfg(target_os = "linux")]
                platform.update_seat(None);
                let error = e.to_string();
                if error != last_error {
                    log_error(&log, "feature_control_unavailable", &error);
                    last_error = error;
                }
                platform.focused(false);
                edge = EdgeTrigger::default();
                edge_request = None;
                platform.drain()?;
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
        };
        last_error.clear();
        if reply.status.multi.is_some() {
            platform.disable_shortcut()?;
            // The v1 pair-only feature lane cannot name a source/destination.
            // Do not consume a shortcut, reuse an old transfer, or queue a
            // blind toggle until device-targeted routing is available.
            platform.focused(false);
            edge = EdgeTrigger::default();
            edge_request = None;
            outgoing.clear();
            pending = None;
            transfer = None;
            paste = None;
            serving = None;
            platform.drain()?;
            multi::run(&directory, &stop, &mut platform, &clipboard, &results, &log)?;
            continue;
        }
        if let Err(e) = platform.shortcut(&binding(&preferences.paste_shortcut)?) {
            log_error(&log, "paste_shortcut_failed", e);
        }
        if let Some(error) = reply.error {
            log_error(&log, "feature_request_failed", error);
            outgoing.pop_front();
            sequence += 1;
        }
        let focus = (reply.status.settings.role, reply.status.route.clone());
        let focused = reply.status.input_focused();
        #[cfg(target_os = "linux")]
        platform.update_seat(Some(&reply.status));
        platform.focused(focused);
        let peer_focused = reply.status.phase == "Connected"
            && matches!(
                (reply.status.settings.role, reply.status.route.as_str()),
                (ConfiguredRole::Host, "Client") | (ConfiguredRole::Client, "Host")
            );
        let target = platform.focus_target()?;
        let Some(features) = reply.features else {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        };
        if features.generation != generation {
            generation = features.generation;
            sequence = features.accepted.saturating_add(1);
            ack = 0;
            outgoing.clear();
            edge = EdgeTrigger::default();
            edge_request = None;
            pending = None;
            transfer = None;
            paste = None;
            serving = None;
        } else if outgoing.front().is_some() && features.accepted == sequence {
            outgoing.pop_front();
            sequence += 1;
        }
        if generation == 0 {
            platform.focused(false);
            platform.drain()?;
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        if pending.as_ref().is_some_and(|p| {
            !focused
                || p.focus != focus
                || p.route != features.route
                || p.target != target
                || p.started.elapsed() > Duration::from_secs(20)
        }) {
            log_error(
                &log,
                "clipboard_cancelled",
                "Focus changed or transfer timed out",
            );
            pending = None;
            transfer = None;
            paste = None;
        }
        if serving.is_some_and(|(_, started, _)| started.elapsed() > Duration::from_secs(20)) {
            serving = None;
            outgoing.clear();
        }
        while let Ok(result) = results.try_recv() {
            match result {
                ClipboardResult::File(..) => continue,
                ClipboardResult::Read(id, result) => {
                    if serving.map(|s| s.0) != Some(id) {
                        continue;
                    }
                    if let Some(s) = &mut serving {
                        s.2 = true;
                    }
                    match result {
                        Ok(payload) => {
                            outgoing.push_back(FeaturePacket::ClipboardStart {
                                id,
                                mime: payload.mime,
                                size: payload.bytes.len(),
                            });
                            for (index, bytes) in payload.bytes.chunks(FEATURE_CHUNK).enumerate() {
                                outgoing.push_back(FeaturePacket::ClipboardChunk {
                                    id,
                                    offset: index * FEATURE_CHUNK,
                                    data: STANDARD.encode(bytes),
                                });
                            }
                            outgoing.push_back(FeaturePacket::ClipboardEnd { id });
                        }
                        Err(e) => outgoing.push_back(FeaturePacket::ClipboardError {
                            id,
                            message: e.to_string().chars().take(200).collect(),
                        }),
                    }
                }
                ClipboardResult::Written(id, result) => {
                    if let Err(e) = result {
                        log_error(&log, "clipboard_set_failed", e);
                        pending = None;
                    } else if pending.as_ref().is_some_and(|p| p.id == id) {
                        paste = pending.take();
                    }
                }
            }
        }
        if let Some((id, packet)) = features.incoming
            && id > ack
        {
            match packet {
                FeaturePacket::ClipboardRequest { id } if peer_focused && serving.is_none() => {
                    if clipboard.try_send(ClipboardJob::Read(id)).is_ok() {
                        serving = Some((id, Instant::now(), false));
                    } else {
                        outgoing.push_back(FeaturePacket::ClipboardError {
                            id,
                            message: "Clipboard is busy".into(),
                        });
                    }
                }
                FeaturePacket::ClipboardRequest { id } => {
                    outgoing.push_back(FeaturePacket::ClipboardError {
                        id,
                        message: "Peer clipboard is unavailable or busy".into(),
                    })
                }
                FeaturePacket::ClipboardStart { id, mime, size }
                    if pending.as_ref().is_some_and(|p| p.id == id) && size <= CLIPBOARD_LIMIT =>
                {
                    transfer = Some(Transfer {
                        id,
                        started: Instant::now(),
                        mime,
                        size,
                        bytes: Vec::new(),
                        focus: focus.clone(),
                        target,
                        route: features.route,
                    });
                }
                FeaturePacket::ClipboardChunk { id, offset, data } => {
                    if let Some(t) = &mut transfer
                        && t.id == id
                    {
                        let bytes = STANDARD.decode(data).map_err(io::Error::other)?;
                        if offset == t.bytes.len() && t.bytes.len() + bytes.len() <= t.size {
                            t.bytes.extend_from_slice(&bytes);
                        } else {
                            transfer = None;
                            pending = None;
                            log_error(&log, "clipboard_cancelled", "Invalid transfer ordering");
                        }
                    }
                }
                FeaturePacket::ClipboardEnd { id } => {
                    if let Some(t) = transfer.take()
                        && t.id == id
                        && t.bytes.len() == t.size
                        && t.route == features.route
                        && t.focus == focus
                        && t.target == target
                        && t.started.elapsed() < Duration::from_secs(20)
                        && clipboard
                            .try_send(ClipboardJob::Write(
                                id,
                                Payload {
                                    mime: t.mime,
                                    bytes: t.bytes,
                                },
                            ))
                            .is_err()
                    {
                        pending = None;
                        log_error(&log, "clipboard_cancelled", "Clipboard is busy");
                    }
                }
                FeaturePacket::ClipboardError { id, message }
                    if pending.as_ref().is_some_and(|p| p.id == id) =>
                {
                    pending = None;
                    transfer = None;
                    let detail = match message.as_str() {
                        "File clipboard transfer is not supported yet"
                        | "Clipboard transfer exceeds 8 MiB"
                        | "Clipboard is busy" => message.as_str(),
                        _ => "Peer could not provide a supported clipboard format",
                    };
                    log_error(&log, "clipboard_peer_error", detail);
                }
                _ => (),
            }
            ack = id;
        }
        let hotkey = platform.drain()?;
        if hotkey && focused && target != 0 && pending.is_none() && paste.is_none() {
            next_id = next_id
                .checked_add(1)
                .ok_or_else(|| io::Error::other("Clipboard request counter exhausted"))?;
            pending = Some(Pending {
                id: next_id,
                started: Instant::now(),
                focus: focus.clone(),
                target,
                route: features.route,
            });
            outgoing.push_back(FeaturePacket::ClipboardRequest { id: next_id });
            log_error(
                &log,
                "clipboard_requested",
                "Explicit shortcut; clipboard contents excluded from logs",
            );
        }
        #[cfg(target_os = "linux")]
        let (position, key) = platform.edge_state(preferences.edge_modifier)?;
        #[cfg(windows)]
        let (position, key) = (
            platform.position()?,
            platform.modifier(preferences.edge_modifier)?,
        );
        let now = Instant::now();
        let context = (generation, features.route, reply.status.settings.role);
        if edge.observe(position, &preferences, focused, key) && edge_request.is_none() {
            edge_request = Some(EdgeRequest::new(now, context, &preferences));
        }
        if let Some(request) = &mut edge_request {
            let progress = request.progress(now, context, &preferences, focused, position, key);
            match progress {
                EdgeProgress::Send => {
                    if !outgoing
                        .iter()
                        .any(|packet| matches!(packet, FeaturePacket::Switch { .. }))
                    {
                        outgoing.insert(
                            usize::from(!outgoing.is_empty()),
                            FeaturePacket::Switch {
                                from: context.2,
                                route: context.1,
                            },
                        );
                        request.sent(now);
                        log_error(
                            &log,
                            if request.attempts == 1 {
                                "edge_switch_requested"
                            } else {
                                "edge_switch_retry"
                            },
                            format!(
                                "attempt={}; elapsed_ms={}",
                                request.attempts,
                                now.duration_since(request.started).as_millis()
                            ),
                        );
                    }
                }
                EdgeProgress::Cancelled | EdgeProgress::Expired => {
                    let completed = reply.status.phase == "Connected"
                        && matches!(
                            (request.context.2, reply.status.route.as_str()),
                            (ConfiguredRole::Client, "Host") | (ConfiguredRole::Host, "Client")
                        );
                    log_error(
                        &log,
                        if completed {
                            "edge_switch_completed"
                        } else {
                            "edge_switch_stopped"
                        },
                        format!(
                            "attempts={}; elapsed_ms={}; reason={progress:?}",
                            request.attempts,
                            now.duration_since(request.started).as_millis()
                        ),
                    );
                    edge_request = None;
                }
                EdgeProgress::Waiting => (),
            }
        }
        if let Some(p) = &paste {
            if !focused
                || p.focus != focus
                || p.route != features.route
                || p.target != target
                || p.started.elapsed() > Duration::from_secs(20)
            {
                paste = None;
            } else if platform.keys_released()? {
                outgoing.insert(
                    usize::from(!outgoing.is_empty()),
                    FeaturePacket::Paste {
                        from: reply.status.settings.role,
                        route: p.route,
                    },
                );
                log_error(
                    &log,
                    "clipboard_paste_requested",
                    "Balanced Ctrl+V through the existing input service",
                );
                paste = None;
            }
        }
        if serving.is_some_and(|s| s.2) && outgoing.is_empty() {
            serving = None;
        }
        std::thread::sleep(Duration::from_millis(if outgoing.is_empty() {
            20
        } else {
            1
        }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn skipped_edge_request_retries_without_another_keypress_or_edge_entry() {
        let now = Instant::now();
        let prefs = Preferences {
            edge_enabled: true,
            edge_allow_held_key: true,
            ..Default::default()
        };
        let context = (1, 7, ConfiguredRole::Client);
        let middle = Position {
            x: 50,
            y: 50,
            width: 100,
            height: 100,
            ..Default::default()
        };
        let at_edge = Position { x: 0, ..middle };
        let mut trigger = EdgeTrigger::default();
        assert!(!trigger.observe(middle, &prefs, true, true));
        assert!(trigger.observe(at_edge, &prefs, true, true));
        let mut request = EdgeRequest::new(now, context, &prefs);
        assert_eq!(
            request.progress(now, context, &prefs, true, at_edge, true),
            EdgeProgress::Send
        );
        request.sent(now); // Mailbox accepted it; busy source skipped the action.
        assert!(!trigger.observe(at_edge, &prefs, true, true));
        assert_eq!(
            request.progress(
                now + Duration::from_millis(99),
                context,
                &prefs,
                true,
                at_edge,
                true
            ),
            EdgeProgress::Waiting
        );
        let retry = now + Duration::from_millis(100);
        assert_eq!(
            request.progress(retry, context, &prefs, true, at_edge, true),
            EdgeProgress::Send
        );
        request.sent(retry);
        // Focus changed after the retry succeeded. Even stale queued requests
        // keep their original role/epoch and cannot toggle the new focus back.
        assert_eq!(
            request.progress(
                retry,
                (1, 0, ConfiguredRole::Client),
                &prefs,
                false,
                at_edge,
                true
            ),
            EdgeProgress::Cancelled
        );
        assert_eq!(request.attempts, 2);
    }
    #[test]
    fn edge_retry_expires_and_cancels_on_departure_release_reconnect_or_settings_change() {
        let now = Instant::now();
        let prefs = Preferences {
            edge_enabled: true,
            edge_allow_held_key: true,
            ..Default::default()
        };
        let context = (1, 7, ConfiguredRole::Client);
        let p = Position {
            x: 0,
            y: 50,
            width: 100,
            height: 100,
            ..Default::default()
        };
        let request = EdgeRequest::new(now, context, &prefs);
        assert_eq!(
            request.progress(now + Duration::from_secs(1), context, &prefs, true, p, true),
            EdgeProgress::Expired
        );
        for next in [
            (2, 7, ConfiguredRole::Client),
            (1, 8, ConfiguredRole::Client),
            (1, 7, ConfiguredRole::Host),
        ] {
            assert_eq!(
                request.progress(now, next, &prefs, true, p, true),
                EdgeProgress::Cancelled
            );
        }
        assert_eq!(
            request.progress(now, context, &prefs, true, Position { x: 50, ..p }, true),
            EdgeProgress::Cancelled
        );
        assert_eq!(
            request.progress(now, context, &prefs, true, p, false),
            EdgeProgress::Cancelled
        );
        let changed = Preferences {
            edge: Edge::Right,
            ..prefs.clone()
        };
        assert_eq!(
            request.progress(now, context, &changed, true, p, true),
            EdgeProgress::Cancelled
        );
    }
    #[test]
    fn edge_requires_departure_then_modifier_and_cannot_bounce_on_focus_change() {
        let prefs = Preferences {
            edge_enabled: true,
            ..Default::default()
        };
        let mut edge = EdgeTrigger::default();
        let middle = Position {
            x: 50,
            y: 50,
            width: 100,
            height: 100,
            ..Default::default()
        };
        let left = Position { x: 0, ..middle };
        assert!(!edge.observe(left, &prefs, true, true));
        assert!(!edge.observe(middle, &prefs, true, true));
        assert!(!edge.observe(left, &prefs, true, false));
        assert!(edge.observe(left, &prefs, true, true));
        assert!(!edge.observe(left, &prefs, true, true));
        assert!(!edge.observe(left, &prefs, false, true));
        assert!(!edge.observe(left, &prefs, true, true));
    }
    #[test]
    fn held_key_arrival_is_optional_and_requires_departure_to_rearm() {
        let middle = Position {
            x: 50,
            y: 50,
            width: 100,
            height: 100,
            ..Default::default()
        };
        let corner = Position {
            x: 0,
            y: 0,
            ..middle
        };
        for allow in [false, true] {
            let prefs = Preferences {
                edge_enabled: true,
                edge: Edge::TopLeft,
                edge_allow_held_key: allow,
                ..Default::default()
            };
            let mut edge = EdgeTrigger::default();
            assert!(!edge.observe(corner, &prefs, true, true));
            assert!(!edge.observe(middle, &prefs, true, false));
            assert!(!edge.observe(middle, &prefs, true, true));
            assert_eq!(edge.observe(corner, &prefs, true, true), allow);
            if !allow {
                assert!(!edge.observe(corner, &prefs, true, false));
                assert!(edge.observe(corner, &prefs, true, true));
            }
            assert!(!edge.observe(corner, &prefs, true, true));
            assert!(!edge.observe(corner, &prefs, true, false));
            assert!(!edge.observe(corner, &prefs, true, true));
            assert!(!edge.observe(corner, &prefs, false, true));
            assert!(!edge.observe(corner, &prefs, true, true));
        }
    }
    #[test]
    fn no_key_switches_on_arrival_regardless_of_held_key_option() {
        let prefs = Preferences {
            edge_enabled: true,
            edge_modifier: Modifier::None,
            ..Default::default()
        };
        let mut edge = EdgeTrigger::default();
        let middle = Position {
            x: 50,
            y: 50,
            width: 100,
            height: 100,
            ..Default::default()
        };
        assert!(!edge.observe(middle, &prefs, true, true));
        assert!(edge.observe(Position { x: 0, ..middle }, &prefs, true, true));
    }
    #[test]
    fn corner_is_not_the_entire_edge() {
        let p = Position {
            x: 0,
            y: 50,
            width: 100,
            height: 100,
            ..Default::default()
        };
        assert!(!p.near(Edge::TopLeft, 2));
        assert!(Position { y: 0, ..p }.near(Edge::TopLeft, 2));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod native_tests {
    use super::*;
    use x11rb::{
        connection::Connection,
        protocol::{xproto::*, xtest::ConnectionExt as _},
    };
    #[test]
    #[ignore = "Requires isolated Xvfb and YALIS_ISOLATED_X11=1; moves only that display's pointer"]
    fn native_isolated_edge_with_held_modifier_and_pointer_grab() {
        assert_eq!(std::env::var("YALIS_ISOLATED_X11").as_deref(), Ok("1"));
        let desktop = platform::Desktop::new().unwrap();
        let (connection, screen) = x11rb::connect(None).unwrap();
        let root = connection.setup().roots[screen].root;
        let size = connection.get_geometry(root).unwrap().reply().unwrap();
        connection
            .xtest_fake_input(KEY_PRESS_EVENT, 37, x11rb::CURRENT_TIME, root, 0, 0, 0)
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(
            connection
                .grab_pointer(
                    false,
                    root,
                    EventMask::POINTER_MOTION,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    x11rb::NONE,
                    x11rb::NONE,
                    x11rb::CURRENT_TIME
                )
                .unwrap()
                .reply()
                .unwrap()
                .status,
            GrabStatus::SUCCESS
        );
        let prefs = Preferences {
            edge_enabled: true,
            edge: Edge::Right,
            edge_allow_held_key: true,
            ..Default::default()
        };
        let mut trigger = EdgeTrigger::default();
        for (x, expected) in [
            (size.width / 2, false),
            (size.width - 1, true),
            (size.width - 1, false),
        ] {
            connection
                .warp_pointer(x11rb::NONE, root, 0, 0, 0, 0, x as i16, 50)
                .unwrap()
                .check()
                .unwrap();
            let (p, key) = desktop.edge_state(Modifier::Ctrl).unwrap();
            assert_eq!(p.x, i32::from(x));
            assert!(key);
            assert_eq!(trigger.observe(p, &prefs, true, key), expected);
        }
        connection
            .ungrab_pointer(x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
        connection
            .xtest_fake_input(KEY_RELEASE_EVENT, 37, x11rb::CURRENT_TIME, root, 0, 0, 0)
            .unwrap()
            .check()
            .unwrap();
        assert!(!desktop.edge_state(Modifier::Ctrl).unwrap().1);
    }
    #[test]
    #[ignore = "Requires isolated Xvfb and YALIS_ISOLATED_X11=1; changes only that display clipboard/input"]
    fn native_isolated_clipboard_hotkey_and_system_paste() {
        assert_eq!(std::env::var("YALIS_ISOLATED_X11").as_deref(), Ok("1"));
        let mut desktop = platform::Desktop::new().unwrap();
        desktop.shortcut(&binding("Ctrl+F12").unwrap()).unwrap();
        let (connection, screen) = x11rb::connect(None).unwrap();
        let root = connection.setup().roots[screen].root;
        let window = connection.generate_id().unwrap();
        connection
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                root,
                0,
                0,
                200,
                100,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::default()
                    .background_pixel(connection.setup().roots[screen].white_pixel)
                    .event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
            )
            .unwrap()
            .check()
            .unwrap();
        connection.map_window(window).unwrap().check().unwrap();
        // A managed surface can receive actual focus under XWayland. A popup
        // with override_redirect can lose focus as soon as the WM sees it.
        let deadline = Instant::now() + Duration::from_secs(3);
        while connection
            .get_window_attributes(window)
            .unwrap()
            .reply()
            .unwrap()
            .map_state
            != MapState::VIEWABLE
        {
            assert!(Instant::now() < deadline, "Scratch window did not map");
            std::thread::sleep(Duration::from_millis(15));
        }
        let mut owner = arboard::Clipboard::new().unwrap();
        let mut reader = arboard::Clipboard::new().unwrap();
        write_clipboard(
            &mut owner,
            Payload {
                mime: "text/plain;charset=utf-8".into(),
                bytes: "YALIS · test\nline two".as_bytes().to_vec(),
            },
        )
        .unwrap();
        assert_eq!(reader.get_text().unwrap(), "YALIS · test\nline two");
        let image = image::RgbaImage::from_pixel(3, 2, image::Rgba([12, 34, 56, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        write_clipboard(
            &mut owner,
            Payload {
                mime: "image/png".into(),
                bytes: png.into_inner(),
            },
        )
        .unwrap();
        let content = read_clipboard(&mut reader).unwrap();
        assert_eq!(content.mime, "image/png");
        assert_eq!(
            image::load_from_memory(&content.bytes)
                .unwrap()
                .into_rgba8(),
            image
        );
        // XWayland's window manager may update focus while the clipboard
        // owner is being set up. Establish the target just before the chord.
        connection
            .set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(desktop.focus_target().unwrap(), u64::from(window));
        for (kind, key) in [
            (KEY_PRESS_EVENT, 37),
            (KEY_PRESS_EVENT, 96),
            (KEY_RELEASE_EVENT, 96),
            (KEY_RELEASE_EVENT, 37),
        ] {
            connection
                .xtest_fake_input(kind, key, x11rb::CURRENT_TIME, root, 0, 0, 0)
                .unwrap()
                .check()
                .unwrap();
        }
        connection.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut pressed = false;
        while Instant::now() < deadline && !pressed {
            pressed = desktop.drain().unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(pressed, "Global Ctrl+F12 was not delivered");
        assert!(
            !desktop.drain().unwrap(),
            "Shortcut repeated without another press"
        );
        while connection.poll_for_event().unwrap().is_some() {}
        assert!(desktop.keys_released().unwrap());
        desktop.paste().unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut pasted = false;
        while Instant::now() < deadline && !pasted {
            while let Some(event) = connection.poll_for_event().unwrap() {
                if let x11rb::protocol::Event::KeyPress(event) = event
                    && event.detail == 55
                    && event.state.contains(KeyButMask::CONTROL)
                {
                    pasted = true;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            pasted,
            "System Ctrl+V was not observed by the target window"
        );
        assert_eq!(desktop.focus_target().unwrap(), u64::from(window));
    }
}
