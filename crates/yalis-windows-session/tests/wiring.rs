use yalis_core::{Epoch, Input, Sender};
use yalis_runtime::HostEffects;
use yalis_service::{SourceCommand, SourceEvent, WorkerMode, new_session_hello};
use yalis_windows_session::*;
use yalis_wire::Frame;

#[test]
fn protected_source_codec_preserves_history_and_fragmented_snapshot() {
    let epoch = Epoch {
        session: [9; 16],
        route: 1,
    };
    let mut sender = Sender::new(epoch);
    sender.down(Input::key(4), 1).unwrap();
    sender.up(Input::key(4), 2).unwrap();
    let snapshot = sender.snapshot(1, 3).unwrap();
    let effects = HostEffects {
        control: vec![Frame::Prepare(epoch)],
        input: vec![Frame::Records {
            epoch,
            records: sender.journal().iter().cloned().collect(),
        }],
        snapshots: vec![snapshot.clone()],
        ..Default::default()
    };
    let reply = SourceReply::from_event(SourceEvent::Effects(effects)).unwrap();
    let bytes = packet(&reply).unwrap();
    let SourceEvent::Effects(decoded) = read_packet::<SourceReply>(&mut bytes.as_slice())
        .unwrap()
        .into_event()
        .unwrap()
    else {
        panic!("Wrong source event")
    };
    assert_eq!(decoded.snapshots, vec![snapshot]);
    let Frame::Records { records, .. } = &decoded.input[0] else {
        panic!("Missing reliable history")
    };
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].seq, 1);
    assert_eq!(records[1].seq, 2);
    let command = SourceRequest::from_command(SourceCommand::Attach(
        new_session_hello(WorkerMode::Native).unwrap(),
    ))
    .unwrap();
    assert!(matches!(
        command.into_command().unwrap(),
        SourceCommand::Attach(_)
    ));
}
#[test]
fn malformed_private_payload_cannot_create_commands_or_repair_missing_parts() {
    assert!(
        serde_json::from_str::<SourceRequest>(r#"{"kind":"Execute","path":"bad.exe"}"#).is_err()
    );
    assert!(SourceRequest::Probe { id: 0 }.into_command().is_err());
    assert!(
        SourceReply::Effects {
            control: vec![],
            input: vec![],
            snapshots: vec![vec![]],
            fault: None
        }
        .into_event()
        .is_err()
    );
    assert!(
        SourceRequest::Receive {
            frame: vec![0; 4097]
        }
        .into_command()
        .is_err()
    );
}

#[test]
fn protected_source_codec_preserves_the_actual_route_fault() {
    for code in 1..=16 {
        let expected = yalis_runtime::fault_from_code(code).unwrap();
        let reply = SourceReply::from_event(SourceEvent::Effects(HostEffects {
            fault: Some(expected),
            ..Default::default()
        }))
        .unwrap();
        let bytes = packet(&reply).unwrap();
        let SourceEvent::Effects(decoded) = read_packet::<SourceReply>(&mut bytes.as_slice())
            .unwrap()
            .into_event()
            .unwrap()
        else {
            panic!("Expected source effects")
        };
        assert_eq!(decoded.fault, Some(expected));
    }
    assert!(
        SourceReply::Effects {
            control: vec![],
            input: vec![],
            snapshots: vec![],
            fault: Some(17)
        }
        .into_event()
        .is_err()
    );
}
#[test]
fn owner_challenges_expire_from_issue_and_unarmed_start_discards_old_echoes() {
    let mut lease = OwnerLease::new(0);
    assert_eq!(lease.receive(1, 70).unwrap(), 2);
    assert!(lease.check(yalis_core::OWNER_STALL_MS).is_err());
    let mut lease = OwnerLease::new(0);
    let challenge = lease.rebase_unarmed(500).unwrap();
    assert!(lease.receive(1, 501).is_err());
    assert_eq!(lease.receive(challenge, 501).unwrap(), challenge);
    assert!(lease.check(500 + yalis_core::OWNER_STALL_MS).is_err());
}

#[test]
fn owner_cadence_survives_busy_cpu_without_arrival_based_renewal() {
    let mut lease = OwnerLease::new(0);
    let mut echo = 1;
    for now in [250, 500, 900, 1400] {
        echo = lease.receive(echo, now).unwrap();
    }
    // Latest echo was issued at 1400; consuming it near expiry does not grant
    // another full lease from arrival. Only a newly issued challenge can do so.
    assert!(lease.receive(echo, 1999).is_ok());
    assert!(lease.check(3400).is_err());
}

#[test]
fn coordinated_source_and_configuration_round_trip_on_the_private_channel() {
    use yalis_service::multi_peer::{CaptureInstruction, CaptureReport};
    let requests = [
        CaptureInstruction::Barrier,
        CaptureInstruction::Retire { grant: 0 },
        CaptureInstruction::Activate {
            edge_shortcut: None,
            session: Some([8; 16]),
            paste_shortcut: None,
        },
        CaptureInstruction::Resume { grant: 3 },
    ];
    for (i, instruction) in requests.into_iter().enumerate() {
        let request = SourceRequest::from_command(SourceCommand::Coordinate {
            request: i as u64 + 1,
            activation: 7,
            instruction,
        })
        .unwrap();
        let bytes = packet(&request).unwrap();
        let decoded = read_packet::<SourceRequest>(&mut bytes.as_slice())
            .unwrap()
            .into_command()
            .unwrap();
        assert!(matches!(
            decoded,
            SourceCommand::Coordinate { activation: 7, .. }
        ));
    }
    assert!(
        SourceRequest::Coordinate {
            request: 0,
            activation: 0,
            instruction: CaptureInstruction::Barrier
        }
        .into_command()
        .is_err()
    );
    let reply = SourceReply::from_event(SourceEvent::Coordinate(CaptureReport::Retired {
        request: 8,
        grant: 3,
    }))
    .unwrap();
    let bytes = packet(&reply).unwrap();
    assert!(matches!(
        read_packet::<SourceReply>(&mut bytes.as_slice())
            .unwrap()
            .into_event()
            .unwrap(),
        SourceEvent::Coordinate(CaptureReport::Retired {
            request: 8,
            grant: 3
        })
    ));
    let command = SessionCommand::ConfigureCoordinatedHost {
        sequence: 2,
        echo: 5,
        binding: vec![yalis_service::SwitchKey {
            page: 7,
            usage: 0x45,
        }],
    };
    let bytes = packet(&command).unwrap();
    let decoded = read_packet::<SessionCommand>(&mut bytes.as_slice()).unwrap();
    assert!(matches!(
        decoded,
        SessionCommand::ConfigureCoordinatedHost { .. }
    ));
    assert_eq!((decoded.sequence(), decoded.echo()), (2, 5));
}
