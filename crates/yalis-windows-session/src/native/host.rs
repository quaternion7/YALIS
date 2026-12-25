use super::{WindowsCapture, uptime_ms};
use crate::{GuardedSink, ProcessLink, local_mouse::LocalMouseSink};
use std::io;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use yalis_core::Input;
use yalis_runtime::{HostEffects, HostPhase, HostWorker};
use yalis_service::multi_peer::{CaptureInstruction, CaptureReport, CaptureState};
use yalis_windows_input::{
    MonotonicClock, RepeatSettings, Win32Sink, WindowsBackend, destination_repeat,
};
use yalis_wire::Frame;

type Backend = WindowsBackend<LocalMouseSink<GuardedSink<ProcessLink, Win32Sink>>>;

/// Package-owned source helper. The transport owner consumes effects on its own
/// bounded lanes. No network/UI operation is called by the capture callbacks.
pub struct NativeHost {
    capture: WindowsCapture,
    actor: HostWorker<Backend>,
    armed: bool,
    pub(super) captured_events: u64,
}
impl NativeHost {
    pub fn open(binding: impl IntoIterator<Item = Input>) -> io::Result<Self> {
        let mut host = Self::prepare(binding)?;
        host.activate()?;
        Ok(host)
    }
    pub fn prepare(binding: impl IntoIterator<Item = Input>) -> io::Result<Self> {
        Self::prepare_mode(binding, false)
    }
    pub fn prepare_coordinated(binding: impl IntoIterator<Item = Input>) -> io::Result<Self> {
        Self::prepare_mode(binding, true)
    }
    fn prepare_mode(
        binding: impl IntoIterator<Item = Input>,
        coordinated: bool,
    ) -> io::Result<Self> {
        let binding: Vec<_> = binding.into_iter().collect();
        let mut capture = WindowsCapture::open()?;
        capture.switch_binding(
            binding
                .iter()
                .copied()
                .map(|input| {
                    yalis_windows_input::hid_to_windows(input)
                        .ok_or_else(|| io::Error::other("Unsupported source switch binding"))
                })
                .collect::<io::Result<Vec<_>>>()?,
        );
        let timing = destination_repeat(RepeatSettings::System {})?;
        let (link, hello) = ProcessLink::spawn(&std::env::current_exe()?, false)?;
        let backend = WindowsBackend::new(
            LocalMouseSink::new(GuardedSink::new(link, Win32Sink, hello)?),
            MonotonicClock::default(),
            timing,
        );
        let mut actor = if coordinated {
            HostWorker::new_coordinated(backend, binding)
        } else {
            HostWorker::new(backend, binding)
        }
        .map_err(io::Error::other)?;
        if coordinated {
            actor.enable_selector().map_err(io::Error::other)?;
        }
        // These events were still delivered locally. Never reinject them.
        capture.pump()?;
        Ok(Self {
            capture,
            actor,
            armed: false,
            captured_events: 0,
        })
    }
    pub fn activate(&mut self) -> io::Result<()> {
        if self.armed || (1..=255).any(|vk| unsafe { GetAsyncKeyState(vk) } < 0) {
            return Err(io::Error::other(
                "Release physical input before activating source",
            ));
        }
        self.capture.pump()?;
        self.capture.suppress_for_cycle()?;
        self.capture.local_mouse(true);
        self.armed = true;
        Ok(())
    }
    pub fn poll_passive(&mut self) -> io::Result<()> {
        if self.armed {
            return Err(io::Error::other("Source already active"));
        }
        self.capture.pump()?;
        self.actor.poll_backend(uptime_ms());
        if !self.actor.usable() {
            return Err(io::Error::other("Prepared source failed"));
        }
        Ok(())
    }
    pub fn phase(&self) -> HostPhase {
        self.actor.phase()
    }
    pub fn usable(&self) -> bool {
        self.actor.usable()
    }
    pub fn capture_drained(&self) -> bool {
        self.capture.drained()
    }
    pub fn current_session(&self) -> Option<[u8; 16]> {
        self.actor.current_session()
    }
    /// The caller has just run cycle: fresh capture and guarded-backend progress
    /// are prerequisites. Commands wait across busy drains rather than vanish.
    pub fn coordinate(
        &mut self,
        state: &mut CaptureState,
        commands: &mut std::collections::VecDeque<(u64, u64, CaptureInstruction)>,
    ) -> io::Result<(Vec<HostEffects>, Vec<CaptureReport>)> {
        let drained = self.capture.drained();
        let mut reports = state
            .poll(&mut self.actor, drained)
            .map_err(io::Error::other)?;
        let mut effects = Vec::new();
        if drained {
            while let Some((request, activation, instruction)) = commands.pop_front() {
                let (actions, replies) = state
                    .apply(
                        &mut self.actor,
                        request,
                        activation,
                        instruction,
                        uptime_ms(),
                    )
                    .map_err(io::Error::other)?;
                effects.extend(actions);
                reports.extend(replies);
            }
            // cycle() already polled the native guardian after both capture
            // drains. A second blocking RPC here doubled steady-state work
            // for coordinated hosts, including when there were no commands.
            reports.extend(
                state
                    .poll(&mut self.actor, true)
                    .map_err(io::Error::other)?,
            );
        }
        self.refresh_local_mouse();
        Ok((effects, reports))
    }
    fn refresh_local_mouse(&mut self) {
        self.capture
            .local_mouse(self.actor.phase() == HostPhase::Local && !self.actor.capture_held());
    }
    pub fn shutdown(&mut self) -> io::Result<()> {
        self.disconnected();
        let until = uptime_ms().saturating_add(yalis_core::LEASE_MS + yalis_core::CLEANUP_MS + 20);
        while self.phase() != HostPhase::Local && uptime_ms() < until {
            self.cycle(Vec::new())?;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if self.phase() != HostPhase::Local {
            return Err(io::Error::other("Source Local recovery did not finish"));
        }
        self.capture.local_delivery();
        self.actor.backend().sink().preserve_native_on_shutdown();
        Ok(())
    }
    /// Retire even after capture/backend failure: confirm injector death, then
    /// release its mirrored ownership without attempting another capture cycle.
    pub fn retire(&mut self) -> io::Result<()> {
        self.capture.local_delivery();
        let sink = self.actor.backend_mut().sink_mut();
        sink.preserve_native_on_shutdown();
        sink.inner_mut().shutdown()
    }
    pub fn attach(&mut self, session: [u8; 16]) -> io::Result<()> {
        self.actor.attach(session).map_err(io::Error::other)
    }
    pub fn disconnected(&mut self) -> HostEffects {
        self.actor.disconnected(uptime_ms())
    }
    pub fn cycle(&mut self, frames: Vec<Frame>) -> io::Result<Vec<HostEffects>> {
        if !self.armed {
            return Err(io::Error::other("Source capture is not active"));
        }
        if frames.len() > 64 {
            return Err(io::Error::other("Source network drain limit"));
        }
        self.captured_events = 0;
        let mut effects = Vec::new();
        for event in self.capture.pump()? {
            self.captured_events += 1;
            if matches!(
                event.input,
                yalis_runtime::PhysicalInput::Down(Input::Key { .. })
            ) {
                self.actor
                    .backend_mut()
                    .set_timing(destination_repeat(RepeatSettings::System {})?);
            }
            crate::push_physical_effect(&mut effects, self.physical(event)?);
        }
        for frame in frames {
            effects.push(self.actor.receive(frame, uptime_ms()));
        }
        // Probe echoes require a physical drain AFTER observing the request.
        for event in self.capture.pump()? {
            self.captured_events += 1;
            if matches!(
                event.input,
                yalis_runtime::PhysicalInput::Down(Input::Key { .. })
            ) {
                self.actor
                    .backend_mut()
                    .set_timing(destination_repeat(RepeatSettings::System {})?);
            }
            crate::push_physical_effect(&mut effects, self.physical(event)?);
        }
        if self.capture.drained() {
            effects.push(self.actor.complete_capture_cycle(uptime_ms()));
        }
        effects.push(self.actor.poll_backend(uptime_ms()));
        if !self.actor.usable() {
            self.capture.local_delivery();
            return Err(io::Error::other(format!(
                "Native host failed; backend={}; fault={:?}; route revoked",
                self.actor.backend().failure_reason().unwrap_or("none"),
                effects.iter().find_map(|effect| effect.fault),
            )));
        }
        self.capture.suppress_for_cycle()?;
        self.refresh_local_mouse();
        Ok(effects)
    }
    pub fn edge_switch(&mut self, remote_focused: bool, route: u64) -> HostEffects {
        if route
            != if remote_focused {
                self.actor.epoch().map_or(0, |e| e.route)
            } else {
                0
            }
            || !self.capture.begin_edge()
        {
            return HostEffects::default();
        }
        let effects = self.actor.edge_switch(remote_focused, uptime_ms());
        self.refresh_local_mouse();
        effects
    }
    pub fn paste(&mut self, remote_focused: bool, route: u64) -> HostEffects {
        if !self.capture.drained() {
            return HostEffects::default();
        }
        self.actor.paste(remote_focused, route, uptime_ms())
    }
    fn physical(&mut self, event: crate::Captured) -> io::Result<HostEffects> {
        if event.delivered_locally && self.actor.phase() != HostPhase::Local {
            return Err(io::Error::other(
                "Native Local mouse crossed a route boundary",
            ));
        }
        self.actor.backend().sink().observe(event.delivered_locally);
        let effect = self.actor.physical(event.device, event.input, uptime_ms());
        self.actor.backend().sink().observe(false);
        Ok(effect)
    }
}
impl Drop for NativeHost {
    fn drop(&mut self) {
        // Release before Capture's aggregate log/file cleanup can block.
        let _ = self.retire();
    }
}
