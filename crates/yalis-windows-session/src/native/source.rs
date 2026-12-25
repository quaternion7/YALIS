use super::{NativeHost, pilot_ui::PilotUi, uptime_ms};
use crate::{SourceReply, SourceRequest};
use std::collections::VecDeque;
use std::io;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use yalis_core::Input;
use yalis_service::multi_peer::{CaptureInstruction, CaptureState};
use yalis_service::{
    PILOT_SECONDS, PILOT_WAIT_SECONDS, SourceCommand, SourceEvent, SwitchKey, WorkerMode,
    validate_session_hello,
};

pub(super) struct NativeSource {
    ui: Option<PilotUi>,
    host: Option<NativeHost>,
    session: Option<[u8; 16]>,
    created: u64,
    started: Option<u64>,
    stopped: bool,
    title: String,
    duration_seconds: Option<u64>,
    pending_probe: Option<u64>,
    replies: crate::SourceReplies,
    coordinator: Option<CaptureState>,
    controls: VecDeque<(u64, u64, CaptureInstruction)>,
}
impl NativeSource {
    pub fn new(binding: Vec<SwitchKey>, unattended_startup_check: bool) -> io::Result<Self> {
        let binding: Vec<Input> = binding.into_iter().map(Input::from).collect();
        if binding.is_empty()
            || binding.len() > 8
            || binding
                .iter()
                .any(|key| yalis_windows_input::hid_to_windows(*key).is_none())
        {
            return Err(io::Error::other("Unsupported source switch binding"));
        }
        yalis_core::SwitchCapture::new(binding.iter().copied()).map_err(io::Error::other)?;
        let mut ui = PilotUi::open()?;
        let host = NativeHost::prepare(binding.iter().copied())?;
        if unattended_startup_check {
            // Test-only request over the protected service pipe. Fresh owner
            // confirmation and released physical input still gate activation.
            ui.request_start_for_proof();
        }
        Ok(Self {
            ui: Some(ui),
            host: Some(host),
            session: None,
            created: uptime_ms(),
            started: None,
            stopped: false,
            title: String::new(),
            duration_seconds: Some(if unattended_startup_check {
                15
            } else {
                PILOT_SECONDS
            }),
            pending_probe: None,
            replies: crate::SourceReplies::default(),
            coordinator: None,
            controls: VecDeque::new(),
        })
    }
    pub fn ready(&self) -> bool {
        self.host.as_ref().is_some_and(|h| h.usable()) && self.started.is_some() && !self.stopped
    }
    pub fn application(binding: Vec<SwitchKey>) -> io::Result<Self> {
        Self::application_mode(binding, false)
    }
    pub fn coordinated_application(binding: Vec<SwitchKey>) -> io::Result<Self> {
        Self::application_mode(binding, true)
    }
    fn application_mode(binding: Vec<SwitchKey>, coordinated: bool) -> io::Result<Self> {
        let binding = binding.into_iter().map(Input::from);
        let host = if coordinated {
            NativeHost::prepare_coordinated(binding)?
        } else {
            NativeHost::prepare(binding)?
        };
        Ok(Self {
            ui: None,
            host: Some(host),
            session: None,
            created: uptime_ms(),
            started: None,
            stopped: false,
            title: String::new(),
            duration_seconds: None,
            pending_probe: None,
            replies: crate::SourceReplies::default(),
            coordinator: coordinated.then(CaptureState::default),
            controls: VecDeque::new(),
        })
    }
    pub fn counts(&self) -> (u64, usize) {
        (
            self.host.as_ref().map_or(0, |host| host.captured_events),
            self.replies.pending(),
        )
    }
    pub fn phase(&self) -> Option<String> {
        self.host.as_ref().map(|h| format!("{:?}", h.phase()))
    }
    pub fn stopped(&self) -> bool {
        self.stopped
    }
    pub fn cycle(
        &mut self,
        requests: Vec<SourceRequest>,
        owner_confirmed: bool,
    ) -> io::Result<Vec<SourceReply>> {
        if requests.len() > 64 {
            return Err(io::Error::other("Source request batch limit"));
        }
        if let Some(ui) = &mut self.ui {
            ui.pump()?;
        }
        let expired = self.started.is_some_and(|s| {
            self.duration_seconds
                .is_some_and(|d| uptime_ms().saturating_sub(s) >= d * 1000)
        }) || self.ui.is_some()
            && self.started.is_none()
            && uptime_ms().saturating_sub(self.created) >= PILOT_WAIT_SECONDS * 1000;
        if self.ui.as_ref().is_some_and(|ui| ui.stopped()) || expired {
            self.begin_stop();
        }
        if owner_confirmed
            && !self.stopped
            && self.started.is_none()
            && self.ui.as_ref().is_none_or(|ui| ui.start_requested())
        {
            // Wait for the Start click/key to be physically released before
            // adopting capture. No six-second user reaction window is involved.
            if (1..=255).all(|vk| unsafe { GetAsyncKeyState(vk) } >= 0) {
                self.host
                    .as_mut()
                    .ok_or_else(|| io::Error::other("Prepared source is missing"))?
                    .activate()?;
                self.started = Some(uptime_ms());
            }
        }
        let mut replies = Vec::new();
        let mut frames = Vec::new();
        let mut edge = None;
        let mut paste = None;
        let mut newest_probe = None;
        let mut detached = Vec::new();
        for request in requests {
            let command = request.into_command()?;
            if self.coordinator.is_some()
                && matches!(
                    &command,
                    SourceCommand::Attach(_)
                        | SourceCommand::Detach { .. }
                        | SourceCommand::Switch { .. }
                        | SourceCommand::Paste { .. }
                )
            {
                return Err(io::Error::other(
                    "Single-peer operation on coordinated source",
                ));
            }
            match command {
                SourceCommand::Coordinate {
                    request,
                    activation,
                    instruction,
                } => {
                    if self.coordinator.is_none() || self.stopped || self.controls.len() >= 128 {
                        return Err(io::Error::other("Coordinated source command unavailable"));
                    }
                    self.controls.push_back((request, activation, instruction));
                }
                SourceCommand::Attach(hello) => {
                    if self.stopped || self.coordinator.is_some() {
                        return Err(io::Error::other("Pilot is stopping"));
                    }
                    validate_session_hello(&hello, hello.epoch(), WorkerMode::Native)
                        .map_err(io::Error::other)?;
                    let host = self
                        .host
                        .as_mut()
                        .ok_or_else(|| io::Error::other("Source is not ready"))?;
                    host.attach(hello.epoch().session)?;
                    self.pending_probe = None;
                    newest_probe = None;
                    self.session = Some(hello.epoch().session);
                    replies.push(SourceReply::from_event(SourceEvent::Attached(hello))?);
                }
                SourceCommand::Switch {
                    session,
                    from,
                    route,
                } => {
                    if self.session == Some(session) && !self.stopped {
                        edge = Some((from, route));
                    }
                }
                SourceCommand::Paste {
                    session,
                    from,
                    route,
                } => {
                    if self.session == Some(session) && !self.stopped {
                        paste = Some((from, route));
                    }
                }
                SourceCommand::Receive(frame) => {
                    if self.stopped {
                        continue;
                    }
                    if Some(frame.epoch().session) != self.session || frame.epoch().route == 0 {
                        if self.coordinator.is_some() {
                            continue;
                        }
                        return Err(io::Error::other("Source helper route mismatch"));
                    }
                    frames.push(frame);
                }
                SourceCommand::Probe { id } if !self.stopped => newest_probe = Some(id),
                SourceCommand::Probe { .. } => (),
                SourceCommand::Detach { session } => {
                    if self.session == Some(session) {
                        if let Some(host) = &mut self.host {
                            host.disconnected();
                        }
                        self.session = None;
                        self.pending_probe = None;
                        newest_probe = None;
                    } else if self.session.is_some() {
                        return Err(io::Error::other("Source detach session mismatch"));
                    }
                    detached.push(session);
                }
            }
        }
        if self.started.is_some()
            && let Some(host) = &mut self.host
        {
            for effects in host.cycle(frames)? {
                if (self.session.is_some() || self.coordinator.is_some())
                    && (!effects.control.is_empty()
                        || !effects.input.is_empty()
                        || !effects.snapshots.is_empty()
                        || effects.fault.is_some())
                {
                    replies.push(SourceReply::from_event(SourceEvent::Effects(effects))?);
                }
            }
            if let Some(state) = &mut self.coordinator {
                let (effects, reports) = host.coordinate(state, &mut self.controls)?;
                self.session = host.current_session();
                // Native activation reports precede command replies. A newer
                // physical F12 must invalidate an older service selection first.
                for report in reports {
                    replies.push(SourceReply::from_event(SourceEvent::Coordinate(report))?);
                }
                for effect in effects {
                    if !effect.control.is_empty()
                        || !effect.input.is_empty()
                        || !effect.snapshots.is_empty()
                        || effect.fault.is_some()
                    {
                        replies.push(SourceReply::from_event(SourceEvent::Effects(effect))?);
                    }
                }
            }
            if let Some((from, route)) = edge {
                let effects =
                    host.edge_switch(from == yalis_service::ConfiguredRole::Client, route);
                if !effects.control.is_empty() || effects.fault.is_some() {
                    replies.push(SourceReply::from_event(SourceEvent::Effects(effects))?);
                }
            }
            if let Some((from, route)) = paste {
                let effects = host.paste(from == yalis_service::ConfiguredRole::Client, route);
                if !effects.input.is_empty()
                    || !effects.control.is_empty()
                    || effects.fault.is_some()
                {
                    replies.push(SourceReply::from_event(SourceEvent::Effects(effects))?);
                }
            }
            // Only after the native loop completed both drains and guardian poll.
            if let Some(id) = completed_probe(
                &mut self.pending_probe,
                newest_probe,
                host.capture_drained(),
            ) {
                replies.push(SourceReply::from_event(SourceEvent::Progress { id })?);
            }
            let title = format!(
                "YALIS pilot: {} | {:?} | configured switch | {} seconds left",
                if self.session.is_some() {
                    "Linked"
                } else {
                    "Waiting for peer"
                },
                host.phase(),
                self.duration_seconds.unwrap_or_default().saturating_sub(
                    uptime_ms().saturating_sub(self.started.unwrap_or(uptime_ms())) / 1000
                )
            );
            if title != self.title && !self.stopped {
                if let Some(ui) = &self.ui {
                    ui.title(&title);
                }
                self.title = title;
            }
            if self.stopped && host.phase() == yalis_runtime::HostPhase::Local {
                self.host.take();
                if let Some(ui) = &self.ui {
                    ui.title("YALIS pilot stopped; local input restored");
                }
            }
        } else {
            if !frames.is_empty() || newest_probe.is_some() {
                return Err(io::Error::other(
                    "Source input arrived without native readiness",
                ));
            }
            if let Some(host) = &mut self.host {
                host.poll_passive()?;
            }
        }
        for session in detached {
            replies.push(SourceReply::from_event(SourceEvent::Detached {
                session,
                confirmed: true,
            })?);
        }
        self.replies.batch(replies)
    }
    fn begin_stop(&mut self) {
        if !self.stopped {
            self.stopped = true;
            self.session = None;
            if let Some(host) = &mut self.host {
                host.disconnected();
            }
            if let Some(ui) = &self.ui {
                ui.title("YALIS pilot stopping; restoring Local");
            }
        }
    }
    pub fn stop(&mut self) -> io::Result<()> {
        self.stopped = true;
        self.session = None;
        if let Some(mut host) = self.host.take() {
            host.shutdown()?;
        }
        if let Some(ui) = &self.ui {
            ui.title("YALIS pilot stopped; local input restored");
        }
        Ok(())
    }
    pub fn retire(&mut self) -> io::Result<()> {
        self.stopped = true;
        self.session = None;
        if let Some(host) = self.host.as_mut() {
            host.retire()?;
        }
        self.host.take();
        Ok(())
    }
}
impl Drop for NativeSource {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

// The service dates progress from when it sent the probe. One reply to the
// newest probe covers this drain; older probes expire on the service side.
fn completed_probe(pending: &mut Option<u64>, newest: Option<u64>, drained: bool) -> Option<u64> {
    if newest.is_some() {
        *pending = newest;
    }
    if drained { pending.take() } else { None }
}

#[cfg(test)]
mod tests {
    use super::completed_probe;

    #[test]
    fn busy_capture_acknowledges_only_the_latest_probe_after_draining() {
        let mut pending = None;
        for id in 1..=80 {
            assert_eq!(completed_probe(&mut pending, Some(id), false), None);
        }
        assert_eq!(completed_probe(&mut pending, None, true), Some(80));
        assert_eq!(completed_probe(&mut pending, None, true), None);

        assert_eq!(completed_probe(&mut pending, Some(81), false), None);
        assert_eq!(completed_probe(&mut pending, Some(82), true), Some(82));
    }
}
