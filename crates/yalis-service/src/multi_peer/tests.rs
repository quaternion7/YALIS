use super::*;
use crate::multi_peer::{MAX_PEERS, MULTI_SETTINGS_LIMIT, TrustedPeer};
use crate::{PeerSettings, RepeatSettings, Settings, SwitchKey};
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::time::Duration;
use yalis_transport::{Credentials, PEER_NAME, PeerEndpoint};

fn id(value: u8) -> PeerId {
    format!("{value:032x}").parse().unwrap()
}
fn credentials() -> Credentials {
    let generated = rcgen::generate_simple_self_signed(vec![PEER_NAME.into()]).unwrap();
    Credentials {
        certificate: generated.cert.der().clone(),
        private_key: PrivatePkcs8KeyDer::from(generated.signing_key.serialize_der()).into(),
    }
}
fn peer(value: u8) -> TrustedPeer {
    TrustedPeer {
        id: id(value),
        label: format!("Device {value}"),
        role: ConfiguredRole::Client,
        enabled: true,
        connect_automatically: false,
        connection: PeerSettings {
            endpoint: format!("127.0.0.1:{}", 24000 + u16::from(value))
                .parse()
                .unwrap(),
            certificate_der_base64: STANDARD.encode(credentials().certificate.as_ref()),
        },
    }
}
fn settings() -> MultiPeerSettings {
    MultiPeerSettings {
        schema_version: 2,
        role: ConfiguredRole::Host,
        start_automatically: false,
        connect_automatically: true,
        repeat: RepeatSettings::System {},
        switch: vec![SwitchKey {
            page: 7,
            usage: 0x45,
        }],
        peers: vec![peer(1), peer(2), peer(3)],
        cycle_order: vec![
            Destination::Host,
            Destination::Peer(id(1)),
            Destination::Peer(id(2)),
            Destination::Peer(id(3)),
        ],
    }
}
fn model() -> (HostCoordinator, Vec<PeerSession>) {
    let mut coordinator = HostCoordinator::new(&settings()).unwrap();
    // Pure policy fixtures bypass TLS only inside this private test module.
    // Public admission is exercised separately with real mutually pinned QUIC.
    let sessions = (1..=3)
        .map(|n| {
            let key = coordinator.admit(id(n), None).unwrap();
            coordinator.set_ready(key, true).unwrap();
            key
        })
        .collect();
    (coordinator, sessions)
}
fn preparation(effects: &[Effect]) -> Preparation {
    effects
        .iter()
        .find_map(|e| {
            if let Effect::Prepare(t) = e {
                Some(*t)
            } else {
                None
            }
        })
        .unwrap()
}
fn retiring(effects: &[Effect]) -> Grant {
    effects
        .iter()
        .find_map(|e| {
            if let Effect::Retire(g) = e {
                Some(*g)
            } else {
                None
            }
        })
        .unwrap()
}
fn committing(effects: &[Effect]) -> Grant {
    effects
        .iter()
        .find_map(|e| {
            if let Effect::Commit(g) = e {
                Some(*g)
            } else {
                None
            }
        })
        .unwrap()
}
fn focus(coordinator: &mut HostCoordinator, target: Destination) -> Grant {
    let effects = coordinator.select(target).unwrap();
    let ticket = preparation(&effects);
    assert!(coordinator.focused().is_none());
    assert!(coordinator.prepared(ticket).is_empty());
    let effects = coordinator.capture_barrier(ticket.selection());
    let old = retiring(&effects);
    let effects = coordinator.retirement_confirmed(old);
    let grant = committing(&effects);
    assert!(coordinator.focused().is_none());
    assert_eq!(
        coordinator.committed(grant),
        vec![Effect::FocusChanged(grant)]
    );
    assert_eq!(coordinator.focused(), Some(grant));
    grant
}

#[test]
fn legacy_import_is_pure_preserves_preferences_and_round_trips_both_roles() {
    for role in [ConfiguredRole::Host, ConfiguredRole::Client] {
        let mut legacy = Settings::initial(role);
        legacy.start_automatically = false;
        legacy.connect_automatically = true;
        legacy.repeat = RepeatSettings::Custom {
            delay_ms: 250,
            rate_hz: 30,
        };
        legacy.switch = vec![SwitchKey {
            page: 7,
            usage: 0x44,
        }];
        legacy.peer = Some(peer(1).connection);
        let original = legacy.encode().unwrap();
        let migrated = MultiPeerSettings::from_legacy(&legacy, id(1), "Existing device").unwrap();
        assert_eq!(legacy.encode().unwrap(), original);
        assert_eq!(
            migrated,
            MultiPeerSettings::from_legacy(&legacy, id(1), "Existing device").unwrap()
        );
        assert_eq!(migrated.switch, legacy.switch);
        assert_eq!(migrated.repeat, legacy.repeat);
        assert!(!migrated.start_automatically);
        assert!(migrated.connect_automatically);
        assert_eq!(migrated.peers[0].connection, legacy.peer.unwrap());
        assert!(migrated.peers[0].enabled && migrated.peers[0].connect_automatically);
        assert_ne!(migrated.peers[0].role, role);
        let encoded = migrated.encode().unwrap();
        assert!(!encoded.contains('\r'));
        assert_eq!(MultiPeerSettings::parse(&encoded).unwrap(), migrated);
        // The live v1 loader does not silently adopt or rewrite v2.
        assert!(Settings::parse(&encoded).is_err());
        if role == ConfiguredRole::Client {
            assert!(migrated.cycle_order.is_empty());
            assert!(HostCoordinator::new(&migrated).is_err());
        } else {
            assert_eq!(
                migrated.cycle_order,
                vec![Destination::Host, Destination::Peer(id(1))]
            );
        }
    }
    let empty =
        MultiPeerSettings::from_legacy(&Settings::initial(ConfiguredRole::Host), id(1), "unused")
            .unwrap();
    assert!(empty.peers.is_empty());
    assert_eq!(empty.cycle_order, vec![Destination::Host]);
}

#[test]
fn configuration_rejects_ambiguous_identity_order_role_and_unbounded_input() {
    let valid = settings();
    valid.validate().unwrap();
    let mut invalids = Vec::new();
    let mut c = valid.clone();
    c.peers[1].id = c.peers[0].id;
    invalids.push(c);
    let mut c = valid.clone();
    c.peers[1].connection.certificate_der_base64 =
        c.peers[0].connection.certificate_der_base64.clone();
    invalids.push(c);
    let mut c = valid.clone();
    c.cycle_order.remove(0);
    invalids.push(c);
    let mut c = valid.clone();
    c.cycle_order[1] = Destination::Host;
    invalids.push(c);
    let mut c = valid.clone();
    c.cycle_order[1] = Destination::Peer(id(99));
    invalids.push(c);
    let mut c = valid.clone();
    c.peers[0].role = ConfiguredRole::Host;
    invalids.push(c);
    let mut c = valid.clone();
    c.peers[0].label = "\nsecret".into();
    invalids.push(c);
    let mut c = valid.clone();
    c.peers[0].connection.endpoint = "0.0.0.0:0".parse().unwrap();
    invalids.push(c);
    let mut c = valid.clone();
    c.peers = vec![peer(1); MAX_PEERS + 1];
    invalids.push(c);
    for config in invalids {
        assert!(config.validate().is_err());
    }
    let text = valid.encode().unwrap();
    assert!(MultiPeerSettings::parse(&format!("unsupported = true\n{text}")).is_err());
    assert!(MultiPeerSettings::parse(&"x".repeat(MULTI_SETTINGS_LIMIT + 1)).is_err());
    for value in [
        "0".repeat(32),
        "A".repeat(32),
        "1".repeat(31),
        "é".repeat(16),
    ] {
        assert!(value.parse::<PeerId>().is_err());
    }
}

#[test]
fn cycles_saved_order_and_skips_unavailable_without_connection_focus_stealing() {
    let mut config = settings();
    config.cycle_order = vec![
        Destination::Peer(id(2)),
        Destination::Host,
        Destination::Peer(id(3)),
        Destination::Peer(id(1)),
    ];
    let mut c = HostCoordinator::new(&config).unwrap();
    let host = c.focused().unwrap();
    let b = c.admit(id(2), None).unwrap();
    c.set_ready(b, true).unwrap();
    let a = c.admit(id(1), None).unwrap();
    assert!(c.admit(id(1), None).is_err());
    assert_eq!(c.focused(), Some(host));
    assert_eq!(
        preparation(&c.cycle(1).unwrap()).target(),
        Destination::Peer(id(2))
    );
    assert!(c.cycle(1).unwrap().is_empty());
    assert!(c.cycle(0).is_err());
    // Unready A and disconnected C were skipped. A second press is based on
    // requested B, so it returns to Host while B preparation is still pending.
    assert!(
        c.cycle(2)
            .unwrap()
            .iter()
            .any(|e| matches!(e, Effect::Resume(g) if *g == host))
    );
    c.set_ready(a, true).unwrap();
    assert_eq!(
        preparation(&c.cycle(3).unwrap()).target(),
        Destination::Peer(id(1))
    );
    assert_eq!(
        preparation(&c.cycle(4).unwrap()).target(),
        Destination::Peer(id(2))
    );
    assert!(c.cycle(3).unwrap().is_empty());
    assert_eq!(c.cycle_order(), config.cycle_order);
}

#[test]
fn handoff_requires_barrier_ready_cleanup_and_commit_ack_and_discards_duplicates() {
    let (mut c, _) = model();
    let host = c.focused().unwrap();
    let ticket = preparation(&c.cycle(1).unwrap());
    assert!(c.capture_barrier(ticket.selection()).is_empty());
    let effects = c.prepared(ticket);
    assert_eq!(effects, vec![Effect::Retire(host)]);
    assert!(c.focused().is_none());
    assert_eq!(c.authority(), Some(host));
    assert!(c.prepared(ticket).is_empty());
    c.retirement_unconfirmed(host);
    assert_eq!(c.phase(), CoordinatorPhase::Blocked);
    assert!(c.prepared(ticket).is_empty());
    assert!(c.focused().is_none());
    let next = committing(&c.retirement_confirmed(host));
    assert_eq!(c.phase(), CoordinatorPhase::Committing);
    assert!(c.retirement_confirmed(host).is_empty());
    assert_eq!(c.committed(next), vec![Effect::FocusChanged(next)]);
    assert!(c.committed(next).is_empty());
    assert_eq!(c.focused(), Some(next));
}

#[test]
fn peer_to_peer_has_no_intermediate_host_and_late_prepare_cannot_commit() {
    let (mut c, _) = model();
    let a = focus(&mut c, Destination::Peer(id(1)));
    let stale = preparation(&c.cycle(1).unwrap());
    let b = preparation(&c.cycle(2).unwrap());
    assert_eq!(b.target(), Destination::Peer(id(3)));
    assert!(c.prepared(stale).is_empty());
    assert!(c.capture_barrier(stale.selection()).is_empty());
    assert!(c.prepared(b).is_empty());
    assert_eq!(c.capture_barrier(b.selection()), vec![Effect::Retire(a)]);
    let grant = committing(&c.retirement_confirmed(a));
    assert_eq!(grant.target(), Destination::Peer(id(3)));
    c.committed(grant);
    assert_eq!(c.focused(), Some(grant));
}

#[test]
fn superseding_unacknowledged_commit_retires_possible_owner_before_next_grant() {
    let (mut c, _) = model();
    let old = c.focused().unwrap();
    let a = preparation(&c.cycle(1).unwrap());
    c.prepared(a);
    assert_eq!(c.capture_barrier(a.selection()), vec![Effect::Retire(old)]);
    let possible = committing(&c.retirement_confirmed(old));
    let effects = c.cycle(2).unwrap();
    assert!(effects.contains(&Effect::Retire(possible)));
    let b = preparation(&effects);
    assert!(c.committed(possible).is_empty());
    c.prepared(b);
    assert!(c.capture_barrier(b.selection()).is_empty());
    assert!(c.focused().is_none());
    assert_eq!(c.authority(), Some(possible));
    let grant = committing(&c.retirement_confirmed(possible));
    assert_eq!(grant.target(), Destination::Peer(id(2)));
    c.committed(grant);
    assert_eq!(c.focused(), Some(grant));
}

#[test]
fn standby_loss_is_isolated_active_loss_waits_for_cleanup_and_reconnect_is_standby() {
    let (mut c, s) = model();
    let a = focus(&mut c, Destination::Peer(id(1)));
    assert!(c.disconnected(s[1]).unwrap().is_empty());
    assert_eq!(c.focused(), Some(a));
    let effects = c.disconnected(s[0]).unwrap();
    assert!(effects.contains(&Effect::Retire(a)));
    let host = preparation(&effects);
    assert_eq!(host.target(), Destination::Host);
    let replacement = c.admit(id(1), None).unwrap();
    c.set_ready(replacement, true).unwrap();
    assert!(c.disconnected(s[0]).unwrap().is_empty());
    c.prepared(host);
    c.capture_barrier(host.selection());
    assert!(c.focused().is_none());
    let grant = committing(&c.retirement_confirmed(a));
    c.committed(grant);
    assert_eq!(c.focused().unwrap().target(), Destination::Host);
    assert!(c.set_ready(s[0], false).unwrap().is_empty());
    assert!(c.selectable(Destination::Peer(id(1))));
}

#[test]
fn reconnect_during_retirement_cannot_reuse_the_old_session_or_cleanup_ack() {
    let (mut c, s) = model();
    let old = focus(&mut c, Destination::Peer(id(1)));
    c.disconnected(s[0]).unwrap();
    let new = c.admit(id(1), None).unwrap();
    c.set_ready(new, true).unwrap();
    let ticket = preparation(&c.select(Destination::Peer(id(1))).unwrap());
    assert_eq!(ticket.session(), Some(new));
    assert_ne!(new, s[0]);
    c.prepared(ticket);
    c.capture_barrier(ticket.selection());
    let grant = committing(&c.retirement_confirmed(old));
    assert_eq!(grant.session(), Some(new));
    assert!(c.retirement_confirmed(old).is_empty());
    c.committed(grant);
    assert_eq!(c.focused(), Some(grant));
}

#[test]
fn preparation_failure_resumes_valid_current_owner_but_failure_after_revoke_returns_host() {
    let (mut c, _) = model();
    let a = focus(&mut c, Destination::Peer(id(1)));
    let b = preparation(&c.select(Destination::Peer(id(2))).unwrap());
    let effects = c.preparation_failed(b).unwrap();
    assert!(effects.contains(&Effect::Resume(a)));
    assert_eq!(c.focused(), Some(a));
    let b = preparation(&c.select(Destination::Peer(id(2))).unwrap());
    c.prepared(b);
    c.capture_barrier(b.selection());
    let host = preparation(&c.preparation_failed(b).unwrap());
    c.prepared(host);
    c.capture_barrier(host.selection());
    let grant = committing(&c.retirement_confirmed(a));
    assert_eq!(grant.target(), Destination::Host);
}

#[test]
fn failed_commit_keeps_possible_owner_until_cleanup_and_failed_host_stops() {
    let (mut c, _) = model();
    let old = c.focused().unwrap();
    let a = preparation(&c.select(Destination::Peer(id(1))).unwrap());
    c.prepared(a);
    c.capture_barrier(a.selection());
    let possible = committing(&c.retirement_confirmed(old));
    let effects = c.commit_failed(possible).unwrap();
    assert!(effects.contains(&Effect::Retire(possible)));
    let host = preparation(&effects);
    c.prepared(host);
    c.capture_barrier(host.selection());
    let local = committing(&c.retirement_confirmed(possible));
    let effects = c.commit_failed(local).unwrap();
    assert_eq!(effects.first(), Some(&Effect::Retire(local)));
    assert_eq!(
        effects
            .iter()
            .filter(|e| matches!(e, Effect::CloseSession(_)))
            .count(),
        3
    );
    assert_eq!(c.authority(), Some(local));
    assert!(c.focused().is_none());
    c.retirement_confirmed(local);
    assert_eq!(c.phase(), CoordinatorPhase::Stopped);
}

#[test]
fn revocation_and_stale_client_requests_cannot_resurrect_a_route() {
    let (mut c, s) = model();
    let a = focus(&mut c, Destination::Peer(id(1)));
    let revision = c.selection();
    assert!(
        c.select_from_peer(s[1], revision, Destination::Host)
            .unwrap()
            .is_empty()
    );
    let b = preparation(
        &c.select_from_peer(s[0], revision, Destination::Peer(id(2)))
            .unwrap(),
    );
    assert!(
        c.select_from_peer(s[0], revision, Destination::Peer(id(3)))
            .unwrap()
            .is_empty()
    );
    assert_eq!(c.requested(), Destination::Peer(id(2)));
    c.preparation_failed(b).unwrap();
    assert_eq!(c.focused(), Some(a));
    let effects = c.revoke_peer(id(1)).unwrap();
    assert!(effects.contains(&Effect::CloseSession(s[0])) && effects.contains(&Effect::Retire(a)));
    assert!(!c.selectable(Destination::Peer(id(1))));
    assert!(c.admit(id(1), None).is_err());
    assert!(c.set_ready(s[0], true).unwrap().is_empty());
    let host = preparation(&effects);
    c.prepared(host);
    c.capture_barrier(host.selection());
    let grant = committing(&c.retirement_confirmed(a));
    c.committed(grant);
    assert_eq!(c.focused().unwrap().target(), Destination::Host);
}

#[test]
fn callbacks_from_other_runs_and_exhausted_counters_never_grant_new_authority() {
    let (mut first, _) = model();
    let (mut second, _) = model();
    let ticket = preparation(&first.cycle(1).unwrap());
    let host = first.focused();
    assert!(second.prepared(ticket).is_empty());
    assert!(second.capture_barrier(ticket.selection()).is_empty());
    let old = first.authority().unwrap();
    first.prepared(ticket);
    first.capture_barrier(ticket.selection());
    let grant = committing(&first.retirement_confirmed(old));
    assert!(second.committed(grant).is_empty());
    assert!(second.retirement_confirmed(grant).is_empty());
    assert!(host.is_none());
    let local = second.focused().unwrap();
    second.serial = u64::MAX;
    assert!(second.cycle(1).is_err());
    assert_eq!(second.focused(), Some(local));
    assert!(second.shutdown().contains(&Effect::Retire(local)));
    second.retirement_confirmed(local);
    assert_eq!(second.phase(), CoordinatorPhase::Stopped);
    assert!(second.cycle(2).is_err());
}

#[derive(Clone, Copy)]
enum Callback {
    Ready(Preparation),
    Barrier(SelectionId),
    Retired(Grant),
    Committed(Grant),
}
fn apply_effects(
    c: &HostCoordinator,
    effects: Vec<Effect>,
    possible: &mut Option<Grant>,
    queue: &mut Vec<Callback>,
) {
    for effect in effects {
        match effect {
            Effect::Commit(grant) => {
                assert!(
                    possible.is_none(),
                    "overlapping authority: {possible:?} then {grant:?}"
                );
                *possible = Some(grant);
                queue.push(Callback::Committed(grant));
            }
            Effect::Retire(grant) => {
                assert_eq!(*possible, Some(grant));
                queue.push(Callback::Retired(grant));
            }
            Effect::Prepare(ticket) => queue.push(Callback::Ready(ticket)),
            Effect::CaptureBarrier(selection) => queue.push(Callback::Barrier(selection)),
            Effect::Resume(grant) | Effect::FocusChanged(grant) => {
                assert_eq!(*possible, Some(grant))
            }
            _ => (),
        }
    }
    assert_eq!(c.authority(), *possible);
    if let Some(focused) = c.focused() {
        assert_eq!(Some(focused), *possible);
    }
    // Simulate bounded delivery; retain recent callbacks including stale ones.
    if queue.len() > 128 {
        queue.drain(..queue.len() - 128);
    }
}
#[test]
fn randomized_reordered_callbacks_never_fan_out_or_authorize_before_retirement() {
    let config = settings();
    for seed in 1..=24u64 {
        let mut c = HostCoordinator::new(&config).unwrap();
        for n in 1..=3 {
            let s = c.admit(id(n), None).unwrap();
            c.set_ready(s, true).unwrap();
        }
        let mut possible = c.authority();
        let mut queue = Vec::new();
        let mut rng = seed;
        let mut activation = 0;
        for _ in 0..1500 {
            // Test-only deterministic generator, never used for identity/crypto.
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            let effects = match (rng >> 32) % 5 {
                0 | 1 => {
                    activation += 1;
                    c.cycle(activation).unwrap()
                }
                2 if !queue.is_empty() => {
                    let event = queue.swap_remove((rng as usize) % queue.len());
                    // Occasionally retain a duplicate for a later delivery.
                    if rng & 7 == 0 {
                        queue.push(event);
                    }
                    match event {
                        Callback::Ready(t) => c.prepared(t),
                        Callback::Barrier(s) => c.capture_barrier(s),
                        Callback::Retired(g) => {
                            if matches!(c.authority, Authority::Retiring(current) if current == g) {
                                possible = None;
                            }
                            c.retirement_confirmed(g)
                        }
                        Callback::Committed(g) => c.committed(g),
                    }
                }
                3 => {
                    let peer = id(((rng >> 16) % 3 + 1) as u8);
                    if let Some(s) = c.sessions.get(&peer) {
                        c.disconnected(s.key).unwrap()
                    } else {
                        let s = c.admit(peer, None).unwrap();
                        c.set_ready(s, true).unwrap()
                    }
                }
                _ => c.cycle(activation.max(1)).unwrap(),
            };
            apply_effects(&c, effects, &mut possible, &mut queue);
        }
        let effects = c.shutdown();
        apply_effects(&c, effects, &mut possible, &mut queue);
        if let Some(owner) = c.authority() {
            possible = None;
            let effects = c.retirement_confirmed(owner);
            apply_effects(&c, effects, &mut possible, &mut queue);
        }
        assert_eq!(c.phase(), CoordinatorPhase::Stopped);
    }
}

struct Pair {
    host: PeerEndpoint,
    client: PeerEndpoint,
    accepted: Link,
    _dialed: Link,
}
impl Drop for Pair {
    fn drop(&mut self) {
        self.host.close();
        self.client.close();
    }
}
async fn pair(host: Credentials, client: Credentials) -> Pair {
    let hp = host.certificate.clone();
    let cp = client.certificate.clone();
    let host = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), host, cp).unwrap();
    let client = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), client, hp).unwrap();
    let (accepted, dialed) =
        tokio::join!(host.accept(), client.connect(host.local_addr().unwrap()));
    Pair {
        host,
        client,
        accepted: accepted.unwrap(),
        _dialed: dialed.unwrap(),
    }
}
#[tokio::test]
async fn actual_tls_identity_controls_admission_and_rejects_wrong_known_peer_role_and_stale_trust()
{
    tokio::time::timeout(Duration::from_secs(5), async {
        let ca = credentials();
        let cb = credentials();
        let unknown = credentials();
        let mut config = settings();
        config.peers.truncate(2);
        config.cycle_order.truncate(3);
        config.peers[0].connection.certificate_der_base64 =
            STANDARD.encode(ca.certificate.as_ref());
        config.peers[1].connection.certificate_der_base64 =
            STANDARD.encode(cb.certificate.as_ref());
        let host = credentials();
        let copy_host = || Credentials {
            certificate: host.certificate.clone(),
            private_key: host.private_key.clone_key(),
        };
        let (a, b, outsider) = tokio::join!(
            pair(copy_host(), ca),
            pair(copy_host(), cb),
            pair(copy_host(), unknown)
        );
        let registry = TrustRegistry::new(&config.peers).unwrap();
        let stale = registry
            .authenticate(&a.accepted, None, ConfiguredRole::Client)
            .unwrap();
        let mut changed = config.clone();
        changed.peers[0].connection.certificate_der_base64 =
            STANDARD.encode(outsider.accepted.peer_certificate().unwrap().as_ref());
        assert!(
            HostCoordinator::new(&changed)
                .unwrap()
                .connected(stale)
                .is_err()
        );
        assert!(
            registry
                .authenticate(&b.accepted, Some(id(1)), ConfiguredRole::Client)
                .is_err()
        );
        assert!(
            registry
                .authenticate(&a.accepted, None, ConfiguredRole::Host)
                .is_err()
        );
        assert!(
            registry
                .authenticate(&outsider.accepted, None, ConfiguredRole::Client)
                .is_err()
        );
        let token_a = registry
            .authenticate(&a.accepted, Some(id(1)), ConfiguredRole::Client)
            .unwrap();
        let token_b = registry
            .authenticate(&b.accepted, None, ConfiguredRole::Client)
            .unwrap();
        let mut c = HostCoordinator::new(&config).unwrap();
        let sb = c.connected(token_b).unwrap();
        let sa = c.connected(token_a).unwrap();
        assert!(
            c.connected(
                registry
                    .authenticate(&a.accepted, None, ConfiguredRole::Client)
                    .unwrap()
            )
            .is_err()
        );
        assert!(c.set_ready(sb, true).unwrap().is_empty());
        assert!(c.set_ready(sa, true).unwrap().is_empty());
        assert_eq!(c.focused().unwrap().target(), Destination::Host);
        assert_eq!(
            preparation(&c.cycle(1).unwrap()).target(),
            Destination::Peer(id(1))
        );
        let old = registry
            .authenticate(&a.accepted, None, ConfiguredRole::Client)
            .unwrap();
        c.revoke_peer(id(1)).unwrap();
        assert!(c.connected(old).is_err());
        a.accepted.close();
        assert!(
            registry
                .authenticate(&a.accepted, None, ConfiguredRole::Client)
                .is_err()
        );
    })
    .await
    .unwrap();
}

#[test]
fn only_host_available_is_noop_and_shutdown_never_creates_replacement_authority() {
    let mut c = HostCoordinator::new(&settings()).unwrap();
    let initial = c.focused().unwrap();
    assert!(c.cycle(1).unwrap().is_empty());
    let session = c.admit(id(1), None).unwrap();
    assert!(c.cycle(2).unwrap().is_empty()); // connected is not backend readiness
    c.set_ready(session, true).unwrap();
    let ticket = preparation(&c.cycle(3).unwrap());
    c.prepared(ticket);
    c.capture_barrier(ticket.selection());
    let possible = committing(&c.retirement_confirmed(initial));
    assert!(c.shutdown().contains(&Effect::Retire(possible)));
    assert!(c.committed(possible).is_empty());
    assert!(c.prepared(ticket).is_empty());
    assert!(c.retirement_confirmed(possible).is_empty());
    assert_eq!(c.phase(), CoordinatorPhase::Stopped);
    assert!(c.authority().is_none());
}

#[test]
fn losing_active_backend_readiness_retires_it_and_unconfirmed_proof_stays_blocked() {
    let (mut c, sessions) = model();
    let owner = focus(&mut c, Destination::Peer(id(1)));
    let effects = c.set_ready(sessions[0], false).unwrap();
    assert!(effects.contains(&Effect::Retire(owner)));
    let host = preparation(&effects);
    c.prepared(host);
    c.capture_barrier(host.selection());
    c.retirement_unconfirmed(owner);
    let another = preparation(&c.select(Destination::Peer(id(2))).unwrap());
    c.prepared(another);
    assert!(c.capture_barrier(another.selection()).is_empty());
    assert_eq!(c.phase(), CoordinatorPhase::Blocked);
    assert_eq!(c.authority(), Some(owner));
    assert!(c.focused().is_none());
    let grant = committing(&c.retirement_confirmed(owner));
    assert_eq!(grant.target(), Destination::Peer(id(2)));
}

#[test]
fn revoked_registry_snapshot_preserves_cycle_order_and_stays_disabled_after_reload() {
    let mut config = settings();
    let mut c = HostCoordinator::new(&config).unwrap();
    c.revoke_peer(id(2)).unwrap();
    // Explicit prospective persistence, never an automatic live migration.
    config.peers = c.registry().peers().cloned().collect();
    let restored = MultiPeerSettings::parse(&config.encode().unwrap()).unwrap();
    let mut next = HostCoordinator::new(&restored).unwrap();
    assert_eq!(next.cycle_order(), c.cycle_order());
    assert!(next.admit(id(2), None).is_err());
    assert!(!next.registry().get(id(2)).unwrap().enabled);
}

#[test]
fn selection_and_duplicate_admission_errors_preserve_active_authority() {
    let (mut c, _) = model();
    let active = focus(&mut c, Destination::Peer(id(1)));
    let revision = c.selection();
    let failed = c.select(Destination::Peer(id(99))).unwrap_err();
    assert_eq!(
        failed.downcast_ref::<CoordinatorError>(),
        Some(&CoordinatorError::DestinationUnavailable)
    );
    let duplicate = c.admit(id(1), None).unwrap_err();
    assert_eq!(
        duplicate.downcast_ref::<CoordinatorError>(),
        Some(&CoordinatorError::AlreadyConnected)
    );
    assert_eq!(c.focused(), Some(active));
    assert_eq!(c.authority(), Some(active));
    assert_eq!(c.selection(), revision);
    assert_eq!(c.requested(), active.target());
}

#[test]
fn previous_device_tracks_only_committed_focus_and_skips_unavailable() {
    let (mut c, sessions) = model();
    focus(&mut c, Destination::Peer(id(1)));
    focus(&mut c, Destination::Peer(id(2)));
    assert_eq!(
        preparation(&c.toggle_previous(1).unwrap()).target(),
        Destination::Peer(id(1))
    );
    assert!(c.toggle_previous(1).unwrap().is_empty());
    assert!(c.toggle_previous(0).is_err());
    // Cancel the unfinished target: another tap returns to actual focus.
    assert!(
        c.toggle_previous(2)
            .unwrap()
            .iter()
            .any(|effect| matches!(effect, Effect::Resume(_)))
    );
    assert_eq!(c.focused().unwrap().target(), Destination::Peer(id(2)));
    c.set_ready(sessions[0], false).unwrap();
    assert_eq!(
        preparation(&c.toggle_previous(3).unwrap()).target(),
        Destination::Host
    );
}
#[test]
fn previous_device_does_not_advance_on_readiness_or_failed_preview() {
    let (mut c, _) = model();
    let first = preparation(&c.toggle_previous(1).unwrap());
    assert_eq!(first.target(), Destination::Peer(id(1)));
    c.preparation_failed(first).unwrap();
    assert_eq!(c.focused().unwrap().target(), Destination::Host);
    assert_eq!(
        preparation(&c.toggle_previous(2).unwrap()).target(),
        Destination::Peer(id(1))
    );
}
