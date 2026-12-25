//! Local per-target edge activation. Optional requests never own input capture.
use super::*;
use crate::preferences::DeviceEdge;
use yalis_service::interactions::*;

struct Pending {
    id: u64,
    scope: InteractionScope,
    rule: DeviceEdge,
    until: Instant,
    next: Instant,
}
#[derive(Default)]
pub(super) struct Edges {
    rules: Vec<(DeviceEdge, EdgeTrigger)>,
    pending: Option<Pending>,
}
impl Edges {
    pub fn tick(
        &mut self,
        roster: Option<&DeviceRoster>,
        prefs: &Preferences,
        active: bool,
        platform: &platform::Desktop,
        outgoing: &mut VecDeque<InteractionControl>,
        log: &Option<EventLog>,
    ) -> io::Result<()> {
        let requested = self.step(
            roster,
            prefs,
            active,
            Instant::now(),
            outgoing,
            |modifier| {
                #[cfg(target_os = "linux")]
                {
                    platform.edge_state(modifier)
                }
                #[cfg(windows)]
                {
                    Ok((platform.position()?, platform.modifier(modifier)?))
                }
            },
        )?;
        if requested {
            log_error(
                log,
                "edge_target_requested",
                "Local device rule; target and input contents excluded",
            );
        }
        Ok(())
    }
    fn step(
        &mut self,
        roster: Option<&DeviceRoster>,
        prefs: &Preferences,
        active: bool,
        now: Instant,
        outgoing: &mut VecDeque<InteractionControl>,
        mut sample: impl FnMut(Modifier) -> io::Result<(Position, bool)>,
    ) -> io::Result<bool> {
        if self
            .rules
            .iter()
            .map(|(r, _)| r)
            .ne(prefs.device_edges.iter())
        {
            self.rules = prefs
                .device_edges
                .iter()
                .cloned()
                .map(|r| (r, EdgeTrigger::default()))
                .collect();
            self.pending = None;
        }
        let focused = active && roster.is_some_and(|r| r.focused.as_ref() == Some(&r.receiver));
        if !focused {
            self.pending = None;
        }
        if self.pending.as_ref().is_some_and(|p| {
            roster.is_none_or(|r| {
                r.scope != p.scope
                    || !r
                        .entries
                        .iter()
                        .any(|e| e.ready && e.target == p.rule.target)
            })
        }) {
            self.pending = None;
        }
        // At most one native query per modifier, regardless of device count.
        let mut samples = [None; 5];
        let mut candidate = None;
        for (rule, trigger) in &mut self.rules {
            let ready = focused
                && roster.is_some_and(|r| {
                    r.receiver != rule.target
                        && r.entries.iter().any(|e| e.target == rule.target && e.ready)
                });
            if !ready || !rule.enabled {
                trigger.focused = false;
                trigger.armed = false;
                continue;
            }
            let slot = Modifier::ALL
                .iter()
                .position(|m| *m == rule.modifier)
                .unwrap();
            let (position, key) = match samples[slot] {
                Some(state) => state,
                None => {
                    let state = sample(rule.modifier)?;
                    samples[slot] = Some(state);
                    state
                }
            };
            if trigger.observe_device(position, rule, ready, key) {
                // A specific corner wins over an overlapping whole edge.
                if candidate
                    .as_ref()
                    .is_none_or(|old: &DeviceEdge| rule.edge.corner() && !old.edge.corner())
                {
                    candidate = Some(rule.clone());
                }
            }
            if let Some(p) = &mut self.pending
                && p.rule.target == rule.target
                && (!position.near(rule.edge, 2)
                    || (rule.allow_held_key && rule.modifier != Modifier::None && !key)
                    || now >= p.until)
            {
                self.pending = None;
            }
        }
        let mut requested = false;
        if self.pending.is_none()
            && let Some(rule) = candidate
        {
            requested = true;
            let random = yalis_service::multi_peer::PeerId::generate()
                .map_err(|_| io::Error::other("Edge request identity unavailable"))?
                .to_string();
            let id = (u64::from_str_radix(&random[..16], 16).unwrap() >> 1) + 1;
            self.pending = Some(Pending {
                id,
                scope: roster.unwrap().scope,
                rule,
                until: now + Duration::from_secs(1),
                next: now,
            });
        }
        if let Some(p) = &mut self.pending
            && now >= p.next
            && outgoing.len() < INTERACTION_QUEUE
        {
            outgoing.push_back(InteractionControl::SelectDevice {
                id: p.id,
                scope: p.scope,
                target: p.rule.target.clone(),
            });
            p.next = now + Duration::from_millis(100);
        }
        Ok(requested)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn roster() -> DeviceRoster {
        DeviceRoster {
            scope: InteractionScope {
                run: [1; 16],
                revision: 1,
                selection: 0,
            },
            receiver: DeviceTarget::Host,
            focused: Some(DeviceTarget::Host),
            entries: (0..3)
                .map(|n| DeviceEntry {
                    target: if n == 0 {
                        DeviceTarget::Host
                    } else {
                        DeviceTarget::Peer(format!("{n:032x}"))
                    },
                    label: format!("Device {n}"),
                    ready: true,
                    capabilities: UiCapabilities::default(),
                })
                .collect(),
        }
    }
    fn position(x: i32, y: i32) -> Position {
        Position {
            x,
            y,
            width: 100,
            height: 100,
            ..Default::default()
        }
    }
    #[test]
    fn master_gate_cancels_requests_without_queries_and_rearms_only_after_departure() {
        let r = roster();
        let mut prefs = Preferences::default();
        let mut rule = DeviceEdge::new(r.entries[1].target.clone());
        rule.enabled = true;
        rule.allow_held_key = true;
        prefs.device_edges.push(rule);
        let mut e = Edges::default();
        let mut out = VecDeque::new();
        let now = Instant::now();
        for x in [50, 0] {
            e.step(Some(&r), &prefs, true, now, &mut out, |_| {
                Ok((position(x, 50), true))
            })
            .unwrap();
        }
        assert!(e.pending.is_some());
        out.clear();
        e.step(Some(&r), &prefs, false, now, &mut out, |_| {
            panic!("Disabled edges must not query native input")
        })
        .unwrap();
        assert!(e.pending.is_none());
        assert!(out.is_empty());
        // Re-enable while still touching the edge: no surprise transition.
        e.step(Some(&r), &prefs, true, now, &mut out, |_| {
            Ok((position(0, 50), true))
        })
        .unwrap();
        assert!(out.is_empty());
        for x in [50, 0] {
            e.step(Some(&r), &prefs, true, now, &mut out, |_| {
                Ok((position(x, 50), true))
            })
            .unwrap();
        }
        assert_eq!(out.len(), 1);
        assert_eq!(prefs.device_edges.len(), 1);
        assert!(prefs.device_edges[0].enabled);
    }
    #[test]
    fn corner_priority_same_id_retries_and_scope_cancellation() {
        let mut engine = Edges::default();
        let mut r = roster();
        let mut prefs = Preferences::default();
        for (index, edge) in [(1, Edge::Left), (2, Edge::TopLeft)] {
            let mut rule = DeviceEdge::new(r.entries[index].target.clone());
            rule.enabled = true;
            rule.edge = edge;
            rule.allow_held_key = true;
            prefs.device_edges.push(rule);
        }
        let now = Instant::now();
        let mut out = VecDeque::new();
        let mut samples = 0;
        // Entering focus at the edge cannot bounce to another device.
        engine
            .step(Some(&r), &prefs, true, now, &mut out, |_| {
                samples += 1;
                Ok((position(0, 0), true))
            })
            .unwrap();
        assert_eq!(samples, 1);
        assert!(out.is_empty());
        engine
            .step(Some(&r), &prefs, true, now, &mut out, |_| {
                Ok((position(50, 50), true))
            })
            .unwrap();
        engine
            .step(Some(&r), &prefs, true, now, &mut out, |_| {
                Ok((position(0, 0), true))
            })
            .unwrap();
        let first = out.pop_front().unwrap();
        assert!(
            matches!(&first,InteractionControl::SelectDevice{target,..} if target==&r.entries[2].target)
        );
        engine
            .step(
                Some(&r),
                &prefs,
                true,
                now + Duration::from_millis(50),
                &mut out,
                |_| Ok((position(0, 0), true)),
            )
            .unwrap();
        assert!(out.is_empty());
        engine
            .step(
                Some(&r),
                &prefs,
                true,
                now + Duration::from_millis(100),
                &mut out,
                |_| Ok((position(0, 0), true)),
            )
            .unwrap();
        assert_eq!(out.pop_front(), Some(first));
        r.scope.selection += 1;
        engine
            .step(
                Some(&r),
                &prefs,
                true,
                now + Duration::from_millis(200),
                &mut out,
                |_| Ok((position(0, 0), true)),
            )
            .unwrap();
        assert!(out.is_empty());
        assert!(engine.pending.is_none());
    }
    #[test]
    fn fresh_key_requires_press_at_edge_and_pending_cancels_on_departure() {
        let r = roster();
        let mut prefs = Preferences::default();
        let mut rule = DeviceEdge::new(r.entries[1].target.clone());
        rule.enabled = true;
        prefs.device_edges.push(rule);
        let now = Instant::now();
        let mut out = VecDeque::new();
        let mut engine = Edges::default();
        for (x, key) in [(50, true), (0, true), (0, false)] {
            engine
                .step(Some(&r), &prefs, true, now, &mut out, |_| {
                    Ok((position(x, 50), key))
                })
                .unwrap();
        }
        assert!(out.is_empty());
        engine
            .step(Some(&r), &prefs, true, now, &mut out, |_| {
                Ok((position(0, 50), true))
            })
            .unwrap();
        assert_eq!(out.len(), 1);
        out.clear();
        engine
            .step(
                Some(&r),
                &prefs,
                true,
                now + Duration::from_millis(100),
                &mut out,
                |_| Ok((position(50, 50), false)),
            )
            .unwrap();
        assert!(out.is_empty());
        assert!(engine.pending.is_none());
    }
}
