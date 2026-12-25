//! Interactive multi-peer UI/clipboard agent. Never owns an input injector.
use super::*;
use crate::{
    file_paste::{Choice, Download, LocalFile, Prompt},
    popup,
};
use std::io::Read;
use yalis_service::interactions::*;

struct Receive {
    id: u64,
    scope: InteractionScope,
    target: u64,
    started: Instant,
    format: Option<ClipboardFormat>,
    size: usize,
    bytes: Vec<u8>,
    written: bool,
    installed: bool,
    ready_sent: bool,
    prompt: Option<Prompt>,
    download: Option<Download>,
    offered_size: Option<u64>,
    restore_until: Option<Instant>,
}
struct Serve {
    id: u64,
    formats: Vec<ClipboardFormat>,
    started: Instant,
    payload: Option<Payload>,
    offset: usize,
    header: bool,
    offered: Option<LocalFile>,
    copy_file: bool,
}
#[derive(Default)]
struct Agent {
    generation: u64,
    sequence_control: u64,
    sequence_data: u64,
    ack_control: u64,
    ack_data: u64,
    control: VecDeque<InteractionControl>,
    data: VecDeque<ClipboardData>,
    roster: Option<DeviceRoster>,
    receive: Option<Receive>,
    serve: Option<Serve>,
    retired: VecDeque<u64>,
    early: Option<(u64, Instant)>,
    last_error: String,
    menu_open: bool,
    edges: super::multi_edges::Edges,
    edge_settings: crate::edge_control::Settings,
    edge_request: u64,
}
fn shortcut(preferences: &Preferences) -> io::Result<PasteShortcut> {
    let keys = binding(&preferences.paste_shortcut)?;
    let mut key = 0;
    let mut modifiers = 0;
    for k in keys {
        if (0xe0..=0xe7).contains(&k.usage) {
            modifiers |= 1 << ((k.usage - 0xe0) % 4);
        } else {
            key = k.usage;
        }
    }
    let binding = PasteShortcut { key, modifiers };
    binding.validate()?;
    Ok(binding)
}
impl Agent {
    fn retire(&mut self, id: u64) {
        if !self.retired.contains(&id) {
            self.retired.push_back(id);
            if self.retired.len() > 16 {
                self.retired.pop_front();
            }
        }
    }
    fn cancel(&mut self, id: u64) {
        self.retire(id);
        if self.receive.as_ref().is_some_and(|r| r.id == id) {
            self.receive = None;
        }
        if self.serve.as_ref().is_some_and(|r| r.id == id) {
            self.serve = None;
        }
    }
    fn push(&mut self, packet: InteractionControl) {
        if self.control.len() < INTERACTION_QUEUE {
            self.control.push_back(packet);
        }
    }
    fn focused(&self) -> bool {
        self.roster
            .as_ref()
            .is_some_and(|r| r.focused.as_ref() == Some(&r.receiver))
    }
    fn poll(&self, preferences: &Preferences) -> io::Result<InteractionPoll> {
        Ok(InteractionPoll {
            generation: self.generation,
            ack_control: self.ack_control,
            ack_data: self.ack_data,
            sequence_control: self.sequence_control,
            sequence_data: self.sequence_data,
            control: self.control.front().cloned(),
            data: self.data.front().cloned(),
            capabilities: UiCapabilities {
                edges: Some(self.edge_settings.capability()?),
                selector: popup::broker().available(),
                text: true,
                png: true,
                files: true,
                paste_shortcut: Some(shortcut(preferences)?),
            },
        })
    }
    fn accept(&mut self, reply: &InteractionReply) {
        if reply.generation != self.generation {
            *self = Self {
                generation: reply.generation,
                edge_settings: self.edge_settings.clone(),
                sequence_control: reply.accepted_control.saturating_add(1),
                sequence_data: reply.accepted_data.saturating_add(1),
                ..Self::default()
            };
            popup::broker().reset();
        } else {
            if self.control.front().is_some() && reply.accepted_control == self.sequence_control {
                self.control.pop_front();
                self.sequence_control += 1;
            }
            if !self.data.is_empty() && reply.accepted_data == self.sequence_data {
                self.data.pop_front();
                self.sequence_data += 1;
            }
        }
    }
    fn control(
        &mut self,
        packet: InteractionControl,
        platform: &platform::Desktop,
        clipboard: &mpsc::SyncSender<ClipboardJob>,
        log: &Option<EventLog>,
    ) -> io::Result<bool> {
        if self.control.len() >= INTERACTION_QUEUE || self.data.len() >= INTERACTION_QUEUE {
            return Ok(false);
        }
        match packet {
            InteractionControl::SetEdges { id, enabled } => {
                if id > self.edge_request {
                    self.edge_request = id;
                    match crate::edge_control::Settings::set_enabled(enabled) {
                        Ok(state) => {
                            self.edge_settings = state;
                            if let Some(log) = log {
                                log.event(
                                    "edge_gate_changed",
                                    format!("enabled={enabled}; request={id}"),
                                );
                            }
                        }
                        Err(error) => log_error(log, "edge_toggle_save_failed", error),
                    }
                    self.edges = Default::default();
                    self.control
                        .retain(|p| !matches!(p, InteractionControl::SelectDevice { .. }));
                }
                self.push(InteractionControl::EdgesApplied {
                    id,
                    enabled: self.edge_settings.enabled,
                });
            }
            InteractionControl::Roster { roster } => {
                roster.validate()?;
                if self
                    .roster
                    .as_ref()
                    .is_some_and(|r| r.scope != roster.scope)
                {
                    if let Some(r) = self.receive.take() {
                        self.retire(r.id);
                    }
                    popup::broker().reset();
                    self.menu_open = false;
                }
                self.roster = Some(roster);
            }
            InteractionControl::Menu { id, scope, action } => {
                if !self
                    .roster
                    .as_ref()
                    .is_some_and(|r| r.scope == scope && r.focused.as_ref() == Some(&r.receiver))
                {
                    self.push(InteractionControl::MenuCancelled { id, scope });
                    return Ok(true);
                }
                match &action {
                    MenuAction::Open { .. } => self.menu_open = true,
                    MenuAction::Close => self.menu_open = false,
                    _ => (),
                }
                match popup::broker().menu(id, scope, action) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                    result => result?,
                }
            }
            InteractionControl::ClipboardRead { id, formats } => {
                let job = if formats.contains(&ClipboardFormat::File) {
                    ClipboardJob::ReadWithFiles(id)
                } else {
                    ClipboardJob::Read(id)
                };
                if self.serve.is_some() || clipboard.try_send(job).is_err() {
                    self.data.push_back(ClipboardData::Error { id });
                } else {
                    self.serve = Some(Serve {
                        id,
                        formats,
                        started: Instant::now(),
                        payload: None,
                        offset: 0,
                        header: false,
                        offered: None,
                        copy_file: false,
                    });
                }
            }
            InteractionControl::ClipboardOffer {
                transfer: id,
                scope,
                ..
            } => {
                if !self.focused() || self.roster.as_ref().is_none_or(|r| r.scope != scope) {
                    self.push(InteractionControl::ClipboardCancel { id });
                    return Ok(true);
                }
                if let Some(old) = self.receive.take() {
                    self.retire(old.id);
                }
                let target = platform.focus_target()?;
                if target == 0 {
                    self.push(InteractionControl::ClipboardCancel { id });
                    log_error(
                        log,
                        "clipboard_cancelled",
                        "Cannot verify the active window",
                    );
                    return Ok(true);
                }
                self.receive = Some(Receive {
                    id,
                    scope,
                    target,
                    started: Instant::now(),
                    format: None,
                    size: 0,
                    bytes: Vec::new(),
                    written: false,
                    installed: false,
                    ready_sent: false,
                    prompt: None,
                    download: None,
                    offered_size: None,
                    restore_until: None,
                });
                // Freeze the destination window before source capture resumes.
                self.push(InteractionControl::ClipboardAccepted { id, scope });
                log_error(
                    log,
                    "clipboard_requested",
                    "Explicit trusted-host action; contents excluded from logs",
                );
            }
            InteractionControl::FileChoice { id, copy } => {
                if let Some(s) = &mut self.serve
                    && s.id == id
                    && !s.copy_file
                    && let Some(file) = &s.offered
                {
                    s.started = Instant::now();
                    if copy && file.size <= FILE_BYTES as u64 {
                        s.copy_file = true;
                    } else if !copy {
                        s.payload = Some(Payload {
                            mime: "text/plain;charset=utf-8".into(),
                            bytes: file.text.as_bytes().to_vec(),
                        });
                        s.offered = None;
                    } else {
                        self.cancel(id);
                        self.push(InteractionControl::ClipboardCancel { id });
                    }
                }
            }
            InteractionControl::ClipboardCancel { id } => self.cancel(id),
            InteractionControl::ClipboardDone { id, scope } => {
                if self
                    .receive
                    .as_ref()
                    .is_some_and(|r| r.id == id && r.scope == scope && r.ready_sent)
                {
                    self.cancel(id);
                }
            }
            InteractionControl::PasteUnavailable { .. } => log_error(
                log,
                "clipboard_unavailable",
                "No other supported clipboard source is available",
            ),
            _ => return Err(io::Error::other("Unexpected host UI message")),
        }
        Ok(true)
    }
    fn data(
        &mut self,
        packet: ClipboardData,
        clipboard: &mpsc::SyncSender<ClipboardJob>,
    ) -> io::Result<bool> {
        if self.control.len() >= INTERACTION_QUEUE {
            return Ok(false);
        }
        let id = packet.id();
        if self.retired.contains(&id) {
            return Ok(true);
        }
        let Some(r) = &mut self.receive else {
            if matches!(
                packet,
                ClipboardData::Start { .. } | ClipboardData::FileOffer { .. }
            ) {
                if self.early.is_none_or(|(old, _)| old != id) {
                    self.early = Some((id, Instant::now()));
                }
                if self
                    .early
                    .is_some_and(|(_, since)| since.elapsed() < Duration::from_secs(1))
                {
                    return Ok(false);
                }
            }
            self.retire(id);
            self.push(InteractionControl::ClipboardCancel { id });
            return Ok(true);
        };
        if r.id != id {
            self.retire(id);
            return Ok(true);
        }
        let valid = match packet {
            ClipboardData::FileOffer { path, size, .. }
                if r.format.is_none() && r.offered_size.is_none() =>
            {
                r.prompt = Some(Prompt::open(&path, size)?);
                r.offered_size = Some(size);
                true
            }
            ClipboardData::Start { format, size, .. }
                if r.format.is_none()
                    && r.prompt.is_none()
                    && match format {
                        ClipboardFormat::File => {
                            r.download.is_some()
                                && r.offered_size == Some(size as u64)
                                && size <= FILE_BYTES
                        }
                        _ => r.download.is_none() && size <= CLIPBOARD_BYTES,
                    } =>
            {
                r.format = Some(format);
                r.size = size;
                true
            }
            ClipboardData::Chunk { offset, data, .. } if r.format.is_some() && !r.written => {
                let bytes = STANDARD
                    .decode(data)
                    .map_err(|_| io::Error::other("Invalid clipboard encoding"))?;
                let received = r.download.as_ref().map_or(r.bytes.len(), |d| d.received);
                if offset != received || bytes.len() > r.size.saturating_sub(received) {
                    false
                } else {
                    if let Some(d) = &mut r.download {
                        d.append(&bytes)?;
                    } else {
                        r.bytes.extend_from_slice(&bytes);
                    }
                    true
                }
            }
            ClipboardData::End { .. }
                if r.format == Some(ClipboardFormat::File)
                    && r.download.as_ref().is_some_and(|d| d.received == r.size) =>
            {
                r.download.take().unwrap().finish()?;
                let scope = r.scope;
                self.cancel(id);
                self.push(InteractionControl::FileSaved { id, scope });
                return Ok(true);
            }
            ClipboardData::End { .. }
                if r.format.is_some()
                    && r.format != Some(ClipboardFormat::File)
                    && r.bytes.len() == r.size
                    && !r.written =>
            {
                let payload = Payload {
                    mime: if r.format == Some(ClipboardFormat::Text) {
                        "text/plain;charset=utf-8"
                    } else {
                        "image/png"
                    }
                    .into(),
                    bytes: std::mem::take(&mut r.bytes),
                };
                r.written = true;
                clipboard.try_send(ClipboardJob::Write(id, payload)).is_ok()
            }
            ClipboardData::Error { .. } => false,
            _ => false,
        };
        if valid && r.offered_size.is_some() {
            r.started = Instant::now();
        }
        if !valid {
            self.cancel(id);
            self.push(InteractionControl::ClipboardCancel { id });
        }
        Ok(true)
    }
    fn poll_prompt(&mut self) -> io::Result<()> {
        if self.control.len() >= INTERACTION_QUEUE {
            return Ok(());
        }
        let Some(r) = &mut self.receive else {
            return Ok(());
        };
        let Some(prompt) = &mut r.prompt else {
            return Ok(());
        };
        let Some(choice) = prompt.poll()? else {
            return Ok(());
        };
        r.prompt = None;
        let id = r.id;
        r.started = Instant::now();
        match choice {
            Choice::Save(path) => {
                r.download = Some(Download::new(path)?);
                self.push(InteractionControl::FileChoice { id, copy: true });
            }
            Choice::Path => {
                r.restore_until = Some(Instant::now() + Duration::from_secs(1));
                self.push(InteractionControl::FileChoice { id, copy: false });
            }
            Choice::Cancel => {
                self.cancel(id);
                self.push(InteractionControl::ClipboardCancel { id });
            }
        }
        Ok(())
    }
    fn finish_receive(&mut self, window: u64, keys_released: bool) {
        if self.control.len() >= INTERACTION_QUEUE {
            return;
        }
        let Some(r) = self.receive.as_ref().filter(|r| r.installed) else {
            return;
        };
        let (id, scope, target) = (r.id, r.scope, r.target);
        if window == target
            && self.focused()
            && self.roster.as_ref().is_some_and(|s| s.scope == scope)
        {
            if keys_released && !r.ready_sent {
                self.push(InteractionControl::ClipboardReady { id, scope });
                self.receive.as_mut().unwrap().ready_sent = true;
            }
        } else if r.restore_until.is_none_or(|t| Instant::now() >= t) {
            self.cancel(id);
            self.push(InteractionControl::ClipboardCancel { id });
        }
    }
    fn results(&mut self, results: &mpsc::Receiver<ClipboardResult>, log: &Option<EventLog>) {
        while self.control.len() < INTERACTION_QUEUE && self.data.len() < INTERACTION_QUEUE {
            let Ok(result) = results.try_recv() else {
                break;
            };
            match result {
                ClipboardResult::File(id, file) => {
                    if let Some(s) = &mut self.serve
                        && s.id == id
                        && s.formats.contains(&ClipboardFormat::File)
                    {
                        self.data.push_back(ClipboardData::FileOffer {
                            id,
                            path: file.text.clone(),
                            size: file.size,
                        });
                        s.offered = Some(file);
                        s.started = Instant::now();
                    }
                }
                ClipboardResult::Read(id, result) => {
                    if self.serve.as_ref().is_none_or(|s| s.id != id) {
                        continue;
                    }
                    let format = result.as_ref().ok().map(|p| {
                        if p.mime == "image/png" {
                            ClipboardFormat::Png
                        } else {
                            ClipboardFormat::Text
                        }
                    });
                    if let Ok(payload) = result
                        && self
                            .serve
                            .as_ref()
                            .is_some_and(|s| format.is_some_and(|f| s.formats.contains(&f)))
                    {
                        self.serve.as_mut().unwrap().payload = Some(payload);
                    } else {
                        self.serve = None;
                        self.data.push_back(ClipboardData::Error { id });
                        log_error(
                            log,
                            "clipboard_read_failed",
                            "Clipboard format unavailable, unsupported or busy",
                        );
                    }
                }
                ClipboardResult::Written(id, result) => {
                    if self.receive.as_ref().is_none_or(|r| r.id != id) {
                        continue;
                    }
                    if result.is_err() {
                        self.cancel(id);
                        self.push(InteractionControl::ClipboardCancel { id });
                        log_error(
                            log,
                            "clipboard_write_failed",
                            "Clipboard write failed; no paste queued",
                        );
                    } else if let Some(r) = &mut self.receive {
                        r.installed = true;
                        log_error(
                            log,
                            "clipboard_installed",
                            format!("transfer={id}; waiting for unchanged window and key release"),
                        );
                    }
                }
            }
        }
        if self.data.is_empty()
            && let Some(s) = &mut self.serve
            && s.copy_file
            && let Some(file) = &mut s.offered
        {
            let size = file.size as usize;
            let id = s.id;
            let packet = if !s.header {
                s.header = true;
                ClipboardData::Start {
                    id,
                    format: ClipboardFormat::File,
                    size,
                }
            } else if s.offset < size {
                let offset = s.offset;
                let mut bytes = vec![0; CLIPBOARD_PART_BYTES.min(size - offset)];
                if file.file.read_exact(&mut bytes).is_err() {
                    ClipboardData::Error { id }
                } else {
                    s.offset += bytes.len();
                    ClipboardData::Chunk {
                        id,
                        offset,
                        data: STANDARD.encode(bytes),
                    }
                }
            } else {
                ClipboardData::End { id }
            };
            s.started = Instant::now();
            if matches!(
                packet,
                ClipboardData::End { .. } | ClipboardData::Error { .. }
            ) {
                self.serve = None;
            }
            self.data.push_back(packet);
        }
        if self.data.is_empty()
            && let Some(s) = &mut self.serve
            && let Some(payload) = &s.payload
        {
            let packet = if !s.header {
                s.header = true;
                ClipboardData::Start {
                    id: s.id,
                    format: if payload.mime == "image/png" {
                        ClipboardFormat::Png
                    } else {
                        ClipboardFormat::Text
                    },
                    size: payload.bytes.len(),
                }
            } else if s.offset < payload.bytes.len() {
                let offset = s.offset;
                let end = (offset + CLIPBOARD_PART_BYTES).min(payload.bytes.len());
                s.offset = end;
                ClipboardData::Chunk {
                    id: s.id,
                    offset,
                    data: STANDARD.encode(&payload.bytes[offset..end]),
                }
            } else {
                ClipboardData::End { id: s.id }
            };
            if matches!(packet, ClipboardData::End { .. }) {
                self.serve = None;
            }
            self.data.push_back(packet);
        }
    }
}

pub(super) fn run(
    directory: &std::path::Path,
    stop: &AtomicBool,
    platform: &mut platform::Desktop,
    clipboard: &mpsc::SyncSender<ClipboardJob>,
    results: &mpsc::Receiver<ClipboardResult>,
    log: &Option<EventLog>,
) -> io::Result<()> {
    platform.disable_shortcut()?;
    platform.focused(false);
    let mut state = Agent {
        edge_settings: crate::edge_control::Settings::load().unwrap_or_default(),
        ..Default::default()
    };
    let mut preferences = Preferences::default();
    let mut refresh = Instant::now();
    let mut edge_refresh = Instant::now();
    while !stop.load(Ordering::Acquire) {
        if Instant::now() >= refresh {
            if let Ok(p) = Preferences::load(&crate::preferences::path()) {
                preferences = p;
            }
            refresh = Instant::now() + Duration::from_secs(1);
        }
        if Instant::now() >= edge_refresh {
            if let Ok(settings) = crate::edge_control::Settings::load() {
                state.edge_settings = settings;
            }
            edge_refresh = Instant::now() + Duration::from_millis(100);
        }
        let reply = match desktop_request(
            directory,
            &DesktopRequest::Interactions {
                poll: state.poll(&preferences)?,
            },
        ) {
            Ok(reply) => reply,
            Err(error) => {
                #[cfg(target_os = "linux")]
                platform.update_seat(None);
                if state.last_error != error.to_string() {
                    log_error(
                        log,
                        "interaction_control_unavailable",
                        "Optional UI control is unavailable",
                    );
                    state.last_error = error.to_string();
                }
                popup::broker().reset();
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
        };
        if reply.status.multi.is_none() {
            popup::broker().reset();
            return Ok(());
        }
        let Some(extra) = reply.interactions else {
            popup::broker().reset();
            std::thread::sleep(Duration::from_millis(250));
            continue;
        };
        #[cfg(target_os = "linux")]
        platform.update_seat(Some(&reply.status));
        state.accept(&extra);
        if state.generation == 0 {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        if let Some((sequence, packet)) = extra.control
            && sequence > state.ack_control
        {
            match state.control(packet, platform, clipboard, log) {
                Ok(true) => state.ack_control = sequence,
                Ok(false) => (),
                Err(_) => {
                    state.ack_control = sequence;
                    popup::broker().reset();
                    state.menu_open = false;
                    log_error(
                        log,
                        "interaction_packet_rejected",
                        "Invalid or stale optional UI action",
                    );
                }
            }
        }
        if let Some(r) = &state.receive
            && state.control.len() < INTERACTION_QUEUE
            && (r.started.elapsed()
                > if r.prompt.is_some() {
                    Duration::from_millis(FILE_CHOICE_MS)
                } else {
                    Duration::from_secs(20)
                }
                || (r.prompt.is_none()
                    && r.download.is_none()
                    && r.restore_until.is_none_or(|t| Instant::now() >= t)
                    && platform.focus_target()? != r.target)
                || !state.focused()
                || state.roster.as_ref().is_none_or(|s| s.scope != r.scope))
        {
            let id = r.id;
            state.cancel(id);
            state.push(InteractionControl::ClipboardCancel { id });
            log_error(
                log,
                "clipboard_cancelled",
                "Focus changed or transfer timed out",
            );
        }
        if state.poll_prompt().is_err()
            && let Some(r) = state.receive.take()
        {
            state.retire(r.id);
            state.push(InteractionControl::ClipboardCancel { id: r.id });
            log_error(
                log,
                "clipboard_file_dialog_failed",
                "Could not choose or open the destination",
            );
        }
        if let Some((sequence, packet)) = extra.data
            && sequence > state.ack_data
        {
            match state.data(packet, clipboard) {
                Ok(true) => state.ack_data = sequence,
                Ok(false) => (),
                Err(_) => {
                    state.ack_data = sequence;
                    if let Some(r) = state.receive.take() {
                        state.retire(r.id);
                        state.push(InteractionControl::ClipboardCancel { id: r.id });
                    }
                    log_error(
                        log,
                        "clipboard_packet_rejected",
                        "Invalid clipboard ordering or encoding",
                    );
                }
            }
        }
        if state.control.len() < INTERACTION_QUEUE
            && state.serve.as_ref().is_some_and(|s| {
                s.started.elapsed()
                    > if s.offered.is_some() && !s.copy_file {
                        Duration::from_millis(FILE_CHOICE_MS)
                    } else {
                        Duration::from_secs(20)
                    }
            })
        {
            let id = state.serve.as_ref().unwrap().id;
            state.cancel(id);
            state.push(InteractionControl::ClipboardCancel { id });
        }
        state.results(results, log);
        if state.receive.as_ref().is_some_and(|r| r.installed) {
            let previous = state.receive.as_ref().map(|r| (r.id, r.ready_sent));
            state.finish_receive(platform.focus_target()?, platform.keys_released()?);
            if let Some((id, false)) = previous
                && state
                    .receive
                    .as_ref()
                    .is_some_and(|r| r.id == id && r.ready_sent)
            {
                log_error(
                    log,
                    "clipboard_ready",
                    format!("transfer={id}; guarded paste requested"),
                );
            }
        }

        while state.control.len() < INTERACTION_QUEUE {
            let Some(packet) = popup::broker().reply() else {
                break;
            };
            if matches!(
                &packet,
                InteractionControl::MenuSelected { .. } | InteractionControl::MenuCancelled { .. }
            ) {
                state.menu_open = false;
            }
            state.control.push_back(packet);
        }
        if !state.edge_settings.enabled {
            state
                .control
                .retain(|p| !matches!(p, InteractionControl::SelectDevice { .. }));
        }
        state.edges.tick(
            state.roster.as_ref(),
            &preferences,
            !state.menu_open && state.receive.is_none() && state.edge_settings.enabled,
            platform,
            &mut state.control,
            log,
        )?;
        std::thread::sleep(Duration::from_millis(
            if state.receive.is_some()
                || state.serve.is_some()
                || !state.data.is_empty()
                || !state.control.is_empty()
            {
                1
            } else {
                16
            },
        ));
    }
    popup::broker().reset();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receiving() -> Agent {
        let scope = InteractionScope {
            run: [1; 16],
            revision: 1,
            selection: 0,
        };
        Agent {
            generation: 1,
            sequence_control: 1,
            sequence_data: 1,
            roster: Some(DeviceRoster {
                scope,
                receiver: DeviceTarget::Host,
                focused: Some(DeviceTarget::Host),
                entries: vec![],
            }),
            receive: Some(Receive {
                id: 10,
                scope,
                target: 7,
                started: Instant::now(),
                format: None,
                size: 0,
                bytes: vec![],
                written: false,
                installed: false,
                ready_sent: false,
                prompt: None,
                download: None,
                offered_size: None,
                restore_until: None,
            }),
            ..Default::default()
        }
    }
    fn ack(control: u64, data: u64) -> InteractionReply {
        InteractionReply {
            generation: 1,
            accepted_control: control,
            accepted_data: data,
            control: None,
            data: None,
        }
    }
    #[test]
    fn selected_file_streams_to_disk_without_writing_clipboard_or_queuing_paste() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.bin");
        let destination = directory.path().join("renamed.bin");
        let contents = (0..CLIPBOARD_BYTES + 3)
            .map(|i| (i % 251) as u8)
            .collect::<Vec<_>>();
        std::fs::write(&source, &contents).unwrap();
        let file = LocalFile::from_text(source.to_str().unwrap()).unwrap();
        let mut sender = Agent {
            serve: Some(Serve {
                id: 10,
                formats: vec![ClipboardFormat::File],
                started: Instant::now(),
                payload: None,
                offset: 0,
                header: false,
                offered: Some(file),
                copy_file: false,
            }),
            ..Default::default()
        };
        let (_tx, results) = mpsc::sync_channel(1);
        let (jobs, worker) = mpsc::sync_channel(1);
        sender.results(&results, &None);
        assert!(sender.data.is_empty());
        sender.serve.as_mut().unwrap().copy_file = true;
        let mut receiver = receiving();
        let receive = receiver.receive.as_mut().unwrap();
        receive.offered_size = Some(contents.len() as u64);
        receive.download = Some(Download::new(destination.clone()).unwrap());
        while sender.serve.is_some() {
            sender.results(&results, &None);
            let packet = sender.data.pop_front().unwrap();
            packet.validate().unwrap();
            assert!(receiver.data(packet, &jobs).unwrap());
            assert!(receiver.receive.as_ref().is_none_or(|r| r.bytes.is_empty()));
        }
        assert_eq!(std::fs::read(destination).unwrap(), contents);
        assert!(worker.try_recv().is_err());
        assert!(matches!(
            receiver.control.pop_front(),
            Some(InteractionControl::FileSaved { id: 10, .. })
        ));
        assert!(receiver.control.is_empty());
    }
    #[test]
    fn receive_waits_for_install_and_key_release_and_emits_one_receipt() {
        let mut a = receiving();
        let (jobs, worker) = mpsc::sync_channel(1);
        let (done, results) = mpsc::sync_channel(1);
        assert!(
            a.data(
                ClipboardData::Start {
                    id: 10,
                    format: ClipboardFormat::Text,
                    size: 3
                },
                &jobs
            )
            .unwrap()
        );
        assert!(
            a.data(
                ClipboardData::Chunk {
                    id: 10,
                    offset: 0,
                    data: STANDARD.encode(b"abc")
                },
                &jobs
            )
            .unwrap()
        );
        assert!(a.data(ClipboardData::End { id: 10 }, &jobs).unwrap());
        assert!(
            matches!(worker.try_recv().unwrap(), ClipboardJob::Write(10, Payload { bytes, .. }) if bytes == b"abc")
        );
        a.finish_receive(7, true);
        assert!(a.control.is_empty());
        done.send(ClipboardResult::Written(10, Ok(()))).unwrap();
        a.results(&results, &None);
        a.finish_receive(7, false);
        assert!(a.control.is_empty());
        // Queue saturation must defer the receipt, not consume it silently.
        for id in 0..INTERACTION_QUEUE {
            a.push(InteractionControl::ClipboardCancel { id: id as u64 + 20 });
        }
        a.finish_receive(7, true);
        assert!(a.receive.is_some());
        a.control.clear();
        a.finish_receive(7, true);
        a.finish_receive(7, true);
        assert_eq!(a.control.len(), 1);
        assert!(matches!(
            a.control.front(),
            Some(InteractionControl::ClipboardReady { id: 10, .. })
        ));
        assert!(a.receive.as_ref().unwrap().ready_sent);
        a.control.clear();
        a.finish_receive(8, true);
        assert!(a.receive.is_none());
        assert!(matches!(
            a.control.front(),
            Some(InteractionControl::ClipboardCancel { id: 10 })
        ));
    }
    #[test]
    fn focus_change_and_late_write_completion_never_authorize_paste() {
        let mut a = receiving();
        a.receive.as_mut().unwrap().installed = true;
        a.finish_receive(8, true);
        assert!(matches!(
            a.control.pop_front(),
            Some(InteractionControl::ClipboardCancel { id: 10 })
        ));
        let (done, results) = mpsc::sync_channel(1);
        done.send(ClipboardResult::Written(10, Ok(()))).unwrap();
        a.results(&results, &None);
        a.finish_receive(7, true);
        assert!(a.control.is_empty());
    }
    #[test]
    fn cancellation_keeps_the_uncertain_outbound_frame_until_acknowledged() {
        let mut a = receiving();
        a.serve = Some(Serve {
            id: 10,
            formats: vec![ClipboardFormat::Text],
            started: Instant::now(),
            payload: None,
            offset: 0,
            header: false,
            offered: None,
            copy_file: false,
        });
        a.data.push_back(ClipboardData::Chunk {
            id: 10,
            offset: 0,
            data: STANDARD.encode(b"abc"),
        });
        a.cancel(10);
        a.data.push_back(ClipboardData::Error { id: 11 });
        a.accept(&ack(0, 0));
        assert!(matches!(
            a.poll(&Preferences::default()).unwrap().data,
            Some(ClipboardData::Chunk { id: 10, .. })
        ));
        a.accept(&ack(0, 1));
        assert_eq!(a.sequence_data, 2);
        assert!(matches!(
            a.data.front(),
            Some(ClipboardData::Error { id: 11 })
        ));
    }
    #[test]
    fn stream_start_can_arrive_before_offer_but_invalid_offsets_cancel() {
        let mut a = Agent::default();
        let (jobs, _worker) = mpsc::sync_channel(1);
        let start = ClipboardData::Start {
            id: 10,
            format: ClipboardFormat::Text,
            size: 3,
        };
        assert!(!a.data(start.clone(), &jobs).unwrap());
        a.receive = receiving().receive;
        assert!(a.data(start, &jobs).unwrap());
        assert!(
            a.data(
                ClipboardData::Chunk {
                    id: 10,
                    offset: 1,
                    data: STANDARD.encode(b"abc")
                },
                &jobs
            )
            .unwrap()
        );
        assert!(a.receive.is_none());
        assert!(matches!(
            a.control.front(),
            Some(InteractionControl::ClipboardCancel { id: 10 })
        ));
        assert!(a.data(ClipboardData::End { id: 10 }, &jobs).unwrap());
        assert_eq!(a.control.len(), 1);
    }
}
