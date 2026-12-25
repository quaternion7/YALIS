//! Shared source-helper bridge, used by native capture and the model fixture.
//! Commands are accepted only over the existing authenticated owner channel.
use crate::Result;
use serde::{Deserialize, Serialize};
use yalis_core::Backend;
use yalis_runtime::{HostEffects, HostPhase, HostWorker};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", deny_unknown_fields)]
pub enum CaptureInstruction {
    Barrier,
    SelectorReady {
        gesture: u64,
    },
    SelectorRetry {
        gesture: u64,
    },
    OpenModal {
        grant: u64,
    },
    PasteShortcut {
        grant: u64,
        shortcut: Option<yalis_wire::interaction::PasteShortcut>,
        #[serde(default)]
        edge_shortcut: Option<yalis_wire::interaction::PasteShortcut>,
    },
    EndModal {
        grant: u64,
        gesture: u64,
    },
    Retire {
        grant: u64,
    },
    Activate {
        session: Option<[u8; 16]>,
        #[serde(default)]
        paste_shortcut: Option<yalis_wire::interaction::PasteShortcut>,
        #[serde(default)]
        edge_shortcut: Option<yalis_wire::interaction::PasteShortcut>,
    },
    Resume {
        grant: u64,
    },
    Paste {
        grant: u64,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "report", deny_unknown_fields)]
pub enum CaptureReport {
    PasteShortcutConfigured {
        request: u64,
    },
    ModalOpened {
        request: u64,
        gesture: Option<u64>,
    },
    PasteQueued {
        request: u64,
        queued: bool,
    },
    Selector {
        activation: u64,
        gesture: u64,
        action: yalis_wire::interaction::SelectorAction,
    },
    Cycle {
        activation: u64,
        cancelled_capture: usize,
    },
    Barrier {
        request: u64,
    },
    Retired {
        request: u64,
        grant: u64,
    },
    Activated {
        request: u64,
        session: Option<[u8; 16]>,
        route: u64,
    },
    Rejected {
        request: u64,
        no_authority: bool,
    },
}
#[derive(Default)]
pub struct CaptureState {
    last_request: u64,
    reported_activation: u64,
    grant: u64,
    retired: bool,
    retiring: Option<u64>,
    activating: Option<u64>,
    rejected_grant: Option<u64>,
}
impl CaptureState {
    /// Execute only after a healthy drain; effects still use the ordinary
    /// guarded backend, accepted history, freshness and close handshake.
    pub fn apply<B: Backend>(
        &mut self,
        worker: &mut HostWorker<B>,
        request: u64,
        activation: u64,
        instruction: CaptureInstruction,
        now: u64,
    ) -> Result<(Vec<HostEffects>, Vec<CaptureReport>)> {
        if !worker.coordinated() || !worker.usable() {
            return Err(failure("Coordinated capture is unavailable"));
        }
        if request == 0 {
            return Err(failure("Zero capture request"));
        }
        if request <= self.last_request {
            return Ok((Vec::new(), Vec::new()));
        }
        self.last_request = request;
        let mut effects = Vec::new();
        let mut reports = Vec::new();
        if !matches!(instruction, CaptureInstruction::Retire { .. })
            && activation != worker.switch_activation()
        {
            let no_authority = matches!(instruction, CaptureInstruction::Activate { .. });
            if no_authority {
                if !self.retired || worker.phase() != HostPhase::Local || !worker.capture_held() {
                    return Err(failure("Rejected activation still has possible authority"));
                }
                self.rejected_grant = Some(request);
            }
            reports.push(CaptureReport::Rejected {
                request,
                no_authority,
            });
            return Ok((effects, reports));
        }
        match instruction {
            CaptureInstruction::SelectorReady { gesture } => {
                if self.retired
                    || self.retiring.is_some()
                    || self.activating.is_some()
                    || gesture != worker.selector_gesture()
                    || !worker.selector_ready(activation)
                {
                    reports.push(CaptureReport::Rejected {
                        request,
                        no_authority: false,
                    });
                }
            }
            CaptureInstruction::SelectorRetry { gesture } => {
                if gesture != worker.selector_gesture() || !worker.selector_retry(activation, now) {
                    reports.push(CaptureReport::Rejected {
                        request,
                        no_authority: false,
                    });
                }
            }
            CaptureInstruction::Barrier => {
                effects.push(worker.coordinated_barrier(activation, now));
                reports.push(CaptureReport::Barrier { request });
            }
            CaptureInstruction::Retire { grant } => {
                if self.rejected_grant == Some(grant) {
                    self.rejected_grant = None;
                    reports.push(CaptureReport::Retired { request, grant });
                } else if grant == self.grant {
                    effects.push(worker.coordinated_retire(now));
                    self.activating = None;
                    self.retiring = Some(request);
                } else {
                    return Err(failure("Capture retirement grant mismatch"));
                }
            }
            CaptureInstruction::Activate {
                session,
                paste_shortcut,
                edge_shortcut,
            } => {
                if !self.retired || worker.phase() != HostPhase::Local || !worker.capture_held() {
                    return Err(failure("Capture activation before old retirement"));
                }
                effects.push(worker.coordinated_activate(session, now));
                worker.configure_paste_shortcut(paste_shortcut);
                worker.configure_edge_shortcut(edge_shortcut);
                self.grant = request;
                self.retired = false;
                self.activating = Some(request);
            }
            CaptureInstruction::OpenModal { grant } => {
                if grant != self.grant
                    || self.retired
                    || self.retiring.is_some()
                    || self.activating.is_some()
                {
                    reports.push(CaptureReport::Rejected {
                        request,
                        no_authority: false,
                    });
                } else {
                    let (actions, gesture) = worker.coordinated_modal(now);
                    effects.push(actions);
                    reports.push(CaptureReport::ModalOpened { request, gesture });
                }
            }
            CaptureInstruction::PasteShortcut {
                grant,
                shortcut,
                edge_shortcut,
            } => {
                if grant != self.grant
                    || self.retired
                    || self.retiring.is_some()
                    || !worker.configure_paste_shortcut(shortcut)
                    || !worker.configure_edge_shortcut(edge_shortcut)
                {
                    reports.push(CaptureReport::Rejected {
                        request,
                        no_authority: false,
                    });
                } else {
                    reports.push(CaptureReport::PasteShortcutConfigured { request });
                }
            }
            CaptureInstruction::EndModal { grant, gesture } => {
                if grant != self.grant
                    || self.retired
                    || self.retiring.is_some()
                    || gesture != worker.selector_gesture()
                {
                    reports.push(CaptureReport::Rejected {
                        request,
                        no_authority: false,
                    });
                } else {
                    effects.push(worker.coordinated_resume(now));
                }
            }
            CaptureInstruction::Paste { grant } => {
                let remote = worker.phase() == HostPhase::Remote;
                let route = worker.epoch().map_or(0, |e| e.route);
                if grant != self.grant || self.retired || self.retiring.is_some() {
                    reports.push(CaptureReport::Rejected {
                        request,
                        no_authority: false,
                    });
                } else if !worker.can_paste(remote, route) {
                    reports.push(CaptureReport::PasteQueued {
                        request,
                        queued: false,
                    });
                } else {
                    let action = worker.paste(remote, route, now);
                    let queued = action.fault.is_none() && worker.can_paste(remote, route);
                    effects.push(action);
                    reports.push(CaptureReport::PasteQueued { request, queued });
                }
            }
            CaptureInstruction::Resume { grant } => {
                if grant != self.grant || self.retired || self.retiring.is_some() {
                    return Err(failure("Capture resume grant mismatch"));
                }
                effects.push(worker.coordinated_resume(now));
            }
        }
        if effects.iter().any(|e| {
            e.fault
                .is_some_and(|f| !yalis_runtime::recoverable_route_fault(f))
        }) {
            return Err(failure("Coordinated native action failed"));
        }
        Ok((effects, reports))
    }
    /// Call after native polling and a fresh physical drain. Never synthesize
    /// these confirmations from a transport timeout or cached source status.
    pub fn poll<B: Backend>(
        &mut self,
        worker: &mut HostWorker<B>,
        drained: bool,
    ) -> Result<Vec<CaptureReport>> {
        if !worker.usable() {
            return Err(failure("Capture backend failed"));
        }
        let mut reports = Vec::new();
        let activation = worker.switch_activation();
        if worker.selector_enabled() {
            for intent in worker.take_selector_intents() {
                reports.push(CaptureReport::Selector {
                    activation: intent.activation,
                    gesture: intent.gesture,
                    action: intent.action,
                });
            }
            self.reported_activation = activation;
        } else if activation != self.reported_activation {
            if activation < self.reported_activation || activation - self.reported_activation > 64 {
                return Err(failure("Capture activation batch limit"));
            }
            self.reported_activation = activation;
            reports.push(CaptureReport::Cycle {
                activation,
                cancelled_capture: worker.take_cancelled_capture(),
            });
        }
        if !drained {
            return Ok(reports);
        }
        if let Some(request) = self.retiring
            && worker.phase() == HostPhase::Local
            && worker.capture_held()
        {
            self.retiring = None;
            self.retired = true;
            reports.push(CaptureReport::Retired {
                request,
                grant: self.grant,
            });
        }
        if let Some(request) = self.activating
            && !worker.capture_held()
            && matches!(worker.phase(), HostPhase::Local | HostPhase::Remote)
        {
            self.activating = None;
            reports.push(CaptureReport::Activated {
                request,
                session: worker.epoch().map(|e| e.session),
                route: worker.epoch().map_or(0, |e| e.route),
            });
        }
        Ok(reports)
    }
}
fn failure(message: &str) -> Box<dyn std::error::Error + Send + Sync> {
    std::io::Error::other(message).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, VecDeque};
    use yalis_core::{Change, Input};
    use yalis_runtime::{ClientWorker, PhysicalInput};
    use yalis_wire::{Frame, fragment};

    #[derive(Default)]
    struct Trace {
        held: BTreeMap<Input, u64>,
        changes: Vec<Change>,
    }
    impl Backend for Trace {
        type Error = ();
        fn apply(&mut self, changes: &[Change]) -> std::result::Result<(), ()> {
            for change in changes {
                match *change {
                    Change::Down { input, press } => {
                        assert!(self.held.insert(input, press).is_none())
                    }
                    Change::Up { input, press } => {
                        assert_eq!(self.held.remove(&input), Some(press))
                    }
                    _ => (),
                }
                self.changes.push(change.clone());
            }
            Ok(())
        }
        fn release_all(&mut self) -> std::result::Result<(), ()> {
            for (input, press) in std::mem::take(&mut self.held) {
                self.changes.push(Change::Up { input, press });
            }
            Ok(())
        }
    }
    fn host() -> HostWorker<Trace> {
        HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap()
    }
    fn switch(host: &mut HostWorker<Trace>, now: u64) {
        host.physical(1, PhysicalInput::Down(Input::key(0x45)), now);
        host.physical(1, PhysicalInput::Up(Input::key(0x45)), now);
    }
    fn tap(host: &mut HostWorker<Trace>, now: u64) {
        host.physical(1, PhysicalInput::Down(Input::key(4)), now);
        host.physical(1, PhysicalInput::Up(Input::key(4)), now);
    }
    fn drive(
        host: &mut HostWorker<Trace>,
        client: &mut ClientWorker<Trace>,
        initial: Vec<HostEffects>,
        now: &mut u64,
    ) {
        let mut queue: VecDeque<_> = initial.into();
        while let Some(effects) = queue.pop_front() {
            assert!(effects.fault.is_none(), "{:?}", effects.fault);
            let mut frames = effects.control;
            frames.extend(effects.input);
            for snapshot in effects.snapshots {
                frames.extend(fragment(&snapshot, 1000).unwrap());
            }
            for frame in frames {
                *now += 1;
                for reply in client.receive(frame, *now) {
                    *now += 1;
                    queue.push_back(host.receive(reply, *now));
                    queue.push_back(host.complete_capture_cycle(*now));
                }
            }
        }
    }
    fn action(
        state: &mut CaptureState,
        host: &mut HostWorker<Trace>,
        request: u64,
        instruction: CaptureInstruction,
        now: u64,
    ) -> Vec<HostEffects> {
        let activation = host.switch_activation();
        state
            .apply(host, request, activation, instruction, now)
            .unwrap()
            .0
    }
    #[test]
    fn external_modals_have_distinct_tokens_without_invalidating_physical_activations() {
        let mut h = host();
        h.enable_selector().unwrap();
        let mut state = CaptureState::default();
        let (_, r) = state
            .apply(&mut h, 1, 0, CaptureInstruction::OpenModal { grant: 0 }, 1)
            .unwrap();
        let first = match r.as_slice() {
            [
                CaptureReport::ModalOpened {
                    gesture: Some(g), ..
                },
            ] => *g,
            _ => panic!("Expected modal token"),
        };
        state
            .apply(
                &mut h,
                2,
                0,
                CaptureInstruction::EndModal {
                    grant: 0,
                    gesture: first,
                },
                2,
            )
            .unwrap();
        let (_, r) = state
            .apply(&mut h, 3, 0, CaptureInstruction::OpenModal { grant: 0 }, 3)
            .unwrap();
        let second = match r.as_slice() {
            [
                CaptureReport::ModalOpened {
                    gesture: Some(g), ..
                },
            ] => *g,
            _ => panic!("Expected new modal token"),
        };
        assert!(second > first);
        assert_eq!(h.switch_activation(), 0);
        let (_, r) = state
            .apply(
                &mut h,
                4,
                0,
                CaptureInstruction::SelectorReady { gesture: first },
                4,
            )
            .unwrap();
        assert!(matches!(r.as_slice(), [CaptureReport::Rejected { .. }]));
        let (_, r) = state
            .apply(
                &mut h,
                5,
                0,
                CaptureInstruction::EndModal {
                    grant: 0,
                    gesture: first,
                },
                5,
            )
            .unwrap();
        assert!(matches!(r.as_slice(), [CaptureReport::Rejected { .. }]));
        assert!(h.capture_held());
        state
            .apply(
                &mut h,
                6,
                0,
                CaptureInstruction::EndModal {
                    grant: 0,
                    gesture: second,
                },
                6,
            )
            .unwrap();
        assert!(!h.capture_held());
        assert!(h.backend().changes.is_empty());
    }
    #[test]
    fn guarded_paste_waits_for_release_and_wrong_grants_or_duplicate_requests_are_inert() {
        let mut h = host();
        let mut state = CaptureState::default();
        h.physical(1, PhysicalInput::Down(Input::key(4)), 1);
        let (_, r) = state
            .apply(&mut h, 1, 0, CaptureInstruction::Paste { grant: 0 }, 1)
            .unwrap();
        assert!(matches!(
            r.as_slice(),
            [CaptureReport::PasteQueued {
                request: 1,
                queued: false
            }]
        ));
        assert_eq!(h.backend().changes.len(), 1);
        h.physical(1, PhysicalInput::Up(Input::key(4)), 2);
        let (_, r) = state
            .apply(&mut h, 2, 0, CaptureInstruction::Paste { grant: 9 }, 2)
            .unwrap();
        assert!(matches!(
            r.as_slice(),
            [CaptureReport::Rejected { request: 2, .. }]
        ));
        let (_, r) = state
            .apply(&mut h, 3, 0, CaptureInstruction::Paste { grant: 0 }, 3)
            .unwrap();
        assert!(matches!(
            r.as_slice(),
            [CaptureReport::PasteQueued {
                request: 3,
                queued: true
            }]
        ));
        assert_eq!(h.backend().changes.len(), 6);
        assert!(h.backend().held.is_empty());
        let (effects, reports) = state
            .apply(&mut h, 3, 0, CaptureInstruction::Paste { grant: 0 }, 4)
            .unwrap();
        assert!(effects.is_empty() && reports.is_empty());
        assert_eq!(h.backend().changes.len(), 6);
    }
    #[test]
    fn selector_generation_rejects_old_commands_and_late_ui_readiness_without_failure() {
        let mut h = host();
        let mut state = CaptureState::default();
        h.enable_selector().unwrap();
        h.physical(1, PhysicalInput::Down(Input::key(0x45)), 1);
        let (_, reports) = state
            .apply(&mut h, 1, 0, CaptureInstruction::Barrier, 1)
            .unwrap();
        assert!(matches!(
            reports.as_slice(),
            [CaptureReport::Rejected {
                request: 1,
                no_authority: false
            }]
        ));
        assert!(state.poll(&mut h, true).unwrap().is_empty());
        h.physical(1, PhysicalInput::Up(Input::key(0x45)), 2);
        assert!(matches!(
            state.poll(&mut h, true).unwrap().as_slice(),
            [CaptureReport::Selector {
                activation: 1,
                action: yalis_wire::interaction::SelectorAction::TogglePrevious,
                ..
            }]
        ));
        // No menu exists for a tap; a delayed UI reply is inert, not fatal.
        let (_, reports) = state
            .apply(
                &mut h,
                2,
                1,
                CaptureInstruction::SelectorReady { gesture: 1 },
                2,
            )
            .unwrap();
        assert!(matches!(
            reports.as_slice(),
            [CaptureReport::Rejected {
                request: 2,
                no_authority: false
            }]
        ));
        action(
            &mut state,
            &mut h,
            3,
            CaptureInstruction::Resume { grant: 0 },
            3,
        );
        assert!(!h.capture_held());
        assert!(h.usable());
        assert!(h.backend().changes.is_empty());
    }
    #[test]
    fn menu_route_failure_never_moves_host_pointer_and_resume_reopens_the_same_peer() {
        let mut h = host();
        h.enable_selector().unwrap();
        let mut state = CaptureState::default();
        let mut now = 1;
        let mut client = ClientWorker::new([1; 16], Trace::default()).unwrap();
        action(
            &mut state,
            &mut h,
            1,
            CaptureInstruction::Retire { grant: 0 },
            now,
        );
        state.poll(&mut h, true).unwrap();
        let effects = action(
            &mut state,
            &mut h,
            2,
            CaptureInstruction::Activate {
                edge_shortcut: None,
                session: Some([1; 16]),
                paste_shortcut: None,
            },
            now,
        );
        drive(&mut h, &mut client, effects, &mut now);
        state.poll(&mut h, true).unwrap();
        let old = h.epoch().unwrap();
        now += 1;
        h.physical(1, PhysicalInput::Down(Input::key(0x45)), now);
        now += 300;
        h.tick(now);
        assert!(matches!(
            state.poll(&mut h, true).unwrap().as_slice(),
            [CaptureReport::Selector {
                action: yalis_wire::interaction::SelectorAction::Open,
                ..
            }]
        ));
        action(
            &mut state,
            &mut h,
            3,
            CaptureInstruction::SelectorReady { gesture: 1 },
            now,
        );
        now += 1;
        let failed = h.receive(
            Frame::Fault {
                epoch: old,
                code: yalis_runtime::fault_code(yalis_core::Fault::PendingExpired),
            },
            now,
        );
        for frame in failed.control {
            client.receive(frame, now);
        }
        now += 1;
        h.physical(1, PhysicalInput::Motion { x: 50, y: 50 }, now);
        assert!(state.poll(&mut h, true).unwrap().iter().any(|r| matches!(
            r,
            CaptureReport::Selector {
                action: yalis_wire::interaction::SelectorAction::Cancel,
                ..
            }
        )));
        now += yalis_core::LEASE_MS + yalis_core::CLEANUP_MS + 1;
        h.tick(now);
        assert_eq!(h.phase(), HostPhase::Local);
        assert!(h.capture_held());
        assert!(!h.selector_ready(1));
        now += 1;
        h.physical(1, PhysicalInput::Motion { x: 50, y: 50 }, now);
        assert!(
            h.backend().changes.is_empty(),
            "A peer menu must never inject motion into Host after route loss"
        );
        now += 1;
        h.physical(1, PhysicalInput::Up(Input::key(0x45)), now);
        let effects = action(
            &mut state,
            &mut h,
            4,
            CaptureInstruction::Resume { grant: 2 },
            now,
        );
        drive(&mut h, &mut client, effects, &mut now);
        assert_eq!(h.phase(), HostPhase::Remote);
        assert_eq!(h.current_session(), Some([1; 16]));
        assert!(h.epoch().unwrap().route > old.route);
        assert!(h.backend().changes.is_empty());
    }
    #[test]
    fn handoff_preserves_new_tap_without_delivering_it_to_host_or_old_peer() {
        let mut h = host();
        let mut state = CaptureState::default();
        let mut now = 1;
        let mut a = ClientWorker::new([1; 16], Trace::default()).unwrap();
        let mut b = ClientWorker::new([2; 16], Trace::default()).unwrap();
        switch(&mut h, now);
        action(&mut state, &mut h, 1, CaptureInstruction::Barrier, now);
        action(
            &mut state,
            &mut h,
            2,
            CaptureInstruction::Retire { grant: 0 },
            now,
        );
        assert!(
            state
                .poll(&mut h, true)
                .unwrap()
                .iter()
                .any(|r| matches!(r, CaptureReport::Retired { grant: 0, .. }))
        );
        let effects = action(
            &mut state,
            &mut h,
            3,
            CaptureInstruction::Activate {
                edge_shortcut: None,
                session: Some([1; 16]),
                paste_shortcut: None,
            },
            now,
        );
        drive(&mut h, &mut a, effects, &mut now);
        assert_eq!(h.phase(), HostPhase::Remote);
        let first_route = h.epoch().unwrap().route;
        assert!(
            state
                .poll(&mut h, true)
                .unwrap()
                .iter()
                .any(|r| matches!(r, CaptureReport::Activated { request: 3, .. }))
        );
        switch(&mut h, now);
        tap(&mut h, now);
        // A fresh post-F12 hold must retain its later release after activation.
        h.physical(1, PhysicalInput::Down(Input::key(5)), now);
        assert_eq!(h.pending_len(), 3);
        action(&mut state, &mut h, 4, CaptureInstruction::Barrier, now);
        let close = action(
            &mut state,
            &mut h,
            5,
            CaptureInstruction::Retire { grant: 3 },
            now,
        );
        drive(&mut h, &mut a, close, &mut now);
        assert_eq!(h.phase(), HostPhase::Local);
        assert!(h.capture_held());
        assert_eq!(h.pending_len(), 3);
        assert!(h.backend().changes.is_empty());
        assert!(a.backend().changes.is_empty());
        assert!(
            state
                .poll(&mut h, true)
                .unwrap()
                .iter()
                .any(|r| matches!(r, CaptureReport::Retired { grant: 3, .. }))
        );
        let effects = action(
            &mut state,
            &mut h,
            6,
            CaptureInstruction::Activate {
                edge_shortcut: None,
                session: Some([2; 16]),
                paste_shortcut: None,
            },
            now,
        );
        drive(&mut h, &mut b, effects, &mut now);
        assert_eq!(h.phase(), HostPhase::Remote);
        assert!(h.epoch().unwrap().route > first_route);
        assert_eq!(b.backend().changes.len(), 3);
        assert_eq!(b.backend().held.len(), 1);
        let release = h.physical(1, PhysicalInput::Up(Input::key(5)), now);
        drive(&mut h, &mut b, vec![release], &mut now);
        assert_eq!(b.backend().changes.len(), 4);
        assert!(b.backend().held.is_empty());
        assert!(h.backend().changes.is_empty());
    }
    #[test]
    fn stale_activation_has_positive_no_authority_proof_and_duplicate_is_inert() {
        let mut h = host();
        let mut s = CaptureState::default();
        switch(&mut h, 1);
        action(&mut s, &mut h, 1, CaptureInstruction::Barrier, 1);
        action(
            &mut s,
            &mut h,
            2,
            CaptureInstruction::Retire { grant: 0 },
            1,
        );
        s.poll(&mut h, true).unwrap();
        switch(&mut h, 2);
        let (_, reports) = s
            .apply(
                &mut h,
                3,
                1,
                CaptureInstruction::Activate {
                    edge_shortcut: None,
                    session: Some([1; 16]),
                    paste_shortcut: None,
                },
                2,
            )
            .unwrap();
        assert!(matches!(
            reports.as_slice(),
            [CaptureReport::Rejected {
                request: 3,
                no_authority: true
            }]
        ));
        assert!(
            s.apply(
                &mut h,
                3,
                2,
                CaptureInstruction::Activate {
                    edge_shortcut: None,
                    session: Some([1; 16]),
                    paste_shortcut: None
                },
                2
            )
            .unwrap()
            .0
            .is_empty()
        );
        assert_eq!(h.current_session(), None);
        let (_, reports) = s
            .apply(&mut h, 4, 2, CaptureInstruction::Retire { grant: 3 }, 2)
            .unwrap();
        assert!(matches!(
            reports.as_slice(),
            [CaptureReport::Retired {
                request: 4,
                grant: 3
            }]
        ));
        assert_eq!(h.phase(), HostPhase::Local);
        assert!(h.capture_held());
    }
    #[test]
    fn delayed_old_commit_cannot_flush_capture_from_a_new_selection() {
        let mut h = host();
        let mut s = CaptureState::default();
        switch(&mut h, 1);
        action(
            &mut s,
            &mut h,
            1,
            CaptureInstruction::Retire { grant: 0 },
            1,
        );
        s.poll(&mut h, true).unwrap();
        let effects = action(
            &mut s,
            &mut h,
            2,
            CaptureInstruction::Activate {
                edge_shortcut: None,
                session: Some([1; 16]),
                paste_shortcut: None,
            },
            1,
        );
        let epoch = effects[0].control[0].epoch();
        // The destination's delayed commit echo arrives after the next F12.
        h.receive(Frame::Ready(epoch), 2);
        switch(&mut h, 3);
        tap(&mut h, 3);
        let effects = h.receive(Frame::Commit(epoch), 4);
        assert!(effects.input.is_empty());
        assert_eq!(h.pending_len(), 2);
        assert!(h.capture_held());
        assert!(h.backend().changes.is_empty());
    }
}
