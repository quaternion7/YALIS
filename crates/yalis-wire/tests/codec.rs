use yalis_core::*;
use yalis_wire::*;

const E: Epoch = Epoch {
    session: [0; 16],
    route: 1,
};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn snapshot() -> Snapshot {
    Snapshot {
        epoch: E,
        state_seq: 1,
        event_cut: 4,
        source_tick: 5,
        probe: 6,
        held: [
            (Input::key(4), 1),
            (Input::key(225), 2),
            (
                Input::Key {
                    page: 12,
                    usage: 233,
                },
                3,
            ),
            (Input::Button(1), 4),
        ]
        .into(),
        recent: vec![],
    }
}

#[test]
fn frozen_probe_vector() {
    let bytes = encode(&Frame::Probe { epoch: E, id: 300 }).unwrap();
    assert_eq!(
        hex(&bytes),
        "594c49530001080000000000000000000000000000000001ac02"
    );
    assert_eq!(decode(&bytes).unwrap(), Frame::Probe { epoch: E, id: 300 });
}

#[test]
fn frozen_keydown_vector() {
    let r = Record {
        seq: 1,
        source_tick: 2,
        change: Change::Down {
            input: Input::key(4),
            press: 1,
        },
    };
    let frame = Frame::Records {
        epoch: E,
        records: vec![r],
    };
    let bytes = encode(&frame).unwrap();
    assert_eq!(
        hex(&bytes),
        "594c495300010600000000000000000000000000000000010101020000070401"
    );
    assert_eq!(decode(&bytes).unwrap(), frame);
}

#[test]
fn frozen_compact_held_state_vector() {
    let bytes = encode_snapshot(&snapshot()).unwrap();
    assert_eq!(
        hex(&bytes),
        "1000000000000000000000000000000000000000000000000000000002000000010202000ce9010301010400"
    );
    let frames = fragment(&snapshot(), 1000).unwrap();
    let Frame::SnapshotPart(part) = &frames[0] else {
        panic!()
    };
    assert_eq!(decode_snapshot(part, &bytes).unwrap(), snapshot());
}

#[test]
fn every_frame_kind_and_signed_extremes_round_trip() {
    let mut frames = vec![
        Frame::Hello {
            epoch: E,
            capabilities: REQUIRED_CAPABILITIES,
        },
        Frame::Prepare(E),
        Frame::Ready(E),
        Frame::Commit(E),
        Frame::Close {
            epoch: E,
            final_seq: 900,
        },
        Frame::Fault {
            epoch: E,
            code: 65535,
        },
        Frame::AppliedAck {
            epoch: E,
            history_seq: 300,
        },
    ];
    let records = vec![
        Record {
            seq: 1,
            source_tick: u64::MAX,
            change: Change::Down {
                input: Input::Button(65535),
                press: 1,
            },
        },
        Record {
            seq: 2,
            source_tick: u64::MAX,
            change: Change::Up {
                input: Input::Button(65535),
                press: 1,
            },
        },
        Record {
            seq: 3,
            source_tick: u64::MAX,
            change: Change::Motion {
                x: i32::MIN,
                y: i32::MAX,
            },
        },
        Record {
            seq: 4,
            source_tick: u64::MAX,
            change: Change::Wheel {
                horizontal: i32::MAX,
                vertical: i32::MIN,
            },
        },
    ];
    frames.push(Frame::Records { epoch: E, records });
    frames.extend(fragment(&snapshot(), 1000).unwrap());
    for frame in frames {
        assert_eq!(decode(&encode(&frame).unwrap()).unwrap(), frame);
    }
}

#[test]
fn truncated_trailing_unknown_and_noncanonical_frames_are_rejected() {
    let bytes = encode(&Frame::Probe { epoch: E, id: 300 }).unwrap();
    for end in 0..bytes.len() {
        assert!(decode(&bytes[..end]).is_err());
    }
    let mut changed = bytes.clone();
    changed.push(0);
    assert_eq!(decode(&changed), Err(WireError::Malformed));
    let mut changed = bytes.clone();
    changed[6] = 255;
    assert_eq!(decode(&changed), Err(WireError::Malformed));
    let mut changed = bytes.clone();
    changed[5] = 2;
    assert_eq!(decode(&changed), Err(WireError::Version));
    let mut changed = bytes[..24].to_vec();
    changed.extend_from_slice(&[0x80, 0]);
    assert_eq!(decode(&changed), Err(WireError::Malformed));
    let mut changed = bytes[..24].to_vec();
    changed.extend_from_slice(&[0xff; 10]);
    assert_eq!(decode(&changed), Err(WireError::Malformed));
    assert_eq!(decode(&vec![0; MAX_FRAME + 1]), Err(WireError::Limit));
}

fn large() -> Snapshot {
    let mut s = snapshot();
    s.held = (1..=600)
        .map(|usage| (Input::Key { page: 12, usage }, usage as u64))
        .collect();
    s.event_cut = 600;
    s
}

#[test]
fn all_extension_usages_survive_reordered_fragmentation() {
    let s = large();
    let mut assembler = Assembler::new(E);
    let frames = fragment(&s, 300).unwrap();
    assert!(frames.len() > 1);
    for (n, frame) in frames.iter().rev().enumerate() {
        let bytes = encode(frame).unwrap();
        assert!(bytes.len() <= 300);
        let Frame::SnapshotPart(part) = decode(&bytes).unwrap() else {
            panic!()
        };
        let output = assembler.push(part.clone(), 0).unwrap();
        if n + 1 == frames.len() {
            assert_eq!(output, Some(s.clone()));
        } else {
            assert!(output.is_none());
        }
        assert!(assembler.push(part, 0).unwrap().is_none());
    }
    assert_eq!(assembler.buffered_bytes(), 0);
}

#[test]
fn missing_fragment_never_exposes_partial_held_state() {
    let frames = fragment(&large(), 300).unwrap();
    let mut assembler = Assembler::new(E);
    for frame in frames.into_iter().skip(1) {
        let Frame::SnapshotPart(part) = frame else {
            panic!()
        };
        assert!(assembler.push(part, 0).unwrap().is_none());
    }
    assert_eq!(assembler.incomplete_count(), 1);
}

#[test]
fn assemblies_are_bounded_and_conflicts_are_rejected() {
    let mut assembler = Assembler::new(E);
    for seq in 1..=20 {
        let mut s = large();
        s.state_seq = seq;
        let Frame::SnapshotPart(part) = fragment(&s, 300).unwrap().remove(0) else {
            panic!()
        };
        assert!(assembler.push(part, 0).unwrap().is_none());
        assert!(assembler.incomplete_count() <= MAX_ASSEMBLIES);
        assert!(assembler.buffered_bytes() <= MAX_ASSEMBLIES * MAX_SNAPSHOT_BYTES);
    }
    let mut s = large();
    s.state_seq = 21;
    let Frame::SnapshotPart(mut part) = fragment(&s, 300).unwrap().remove(0) else {
        panic!()
    };
    assembler.push(part.clone(), 0).unwrap();
    part.payload[0] ^= 1;
    assert_eq!(assembler.push(part, 0), Err(WireError::Conflict));
}

#[test]
fn small_mtu_or_overlarge_state_is_an_explicit_error() {
    assert_eq!(fragment(&large(), 32), Err(WireError::Limit));
    let mut s = large();
    s.held = (1..=1025)
        .map(|usage| (Input::Key { page: 12, usage }, 1))
        .collect();
    assert_eq!(encode_snapshot(&s), Err(WireError::Malformed));
}

#[test]
fn optional_tail_is_trimmed_before_fragmenting_a_small_state() {
    let mut sender = Sender::new(E);
    for tick in 0..32 {
        sender.motion(i32::MAX, i32::MIN, tick).unwrap();
    }
    let s = sender.snapshot(1, 32).unwrap();
    let mut assembler = Assembler::new(E);
    let frames = fragment(&s, 120).unwrap();
    assert_eq!(frames.len(), 1);
    let Frame::SnapshotPart(part) = frames[0].clone() else {
        panic!()
    };
    let decoded = assembler.push(part, 0).unwrap().unwrap();
    assert_eq!(decoded.held, s.held);
    assert_eq!(decoded.event_cut, 32);
    assert!(decoded.recent.len() < s.recent.len());
    assert_eq!(decoded.recent.last(), s.recent.last());
}

#[test]
fn malformed_input_corpus_is_bounded_and_never_panics() {
    let mut random = 0x59514c4953_u64;
    for length in 0..4096 {
        let mut bytes = Vec::with_capacity(length);
        for _ in 0..length {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            bytes.push(random as u8);
        }
        if length >= 6 {
            bytes[..6].copy_from_slice(b"YLIS\0\x01");
        }
        if let Ok(frame) = decode(&bytes) {
            assert_eq!(encode(&frame).unwrap(), bytes);
        }
    }
}
