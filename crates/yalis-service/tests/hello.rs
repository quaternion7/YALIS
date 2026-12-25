use yalis_core::Epoch;
use yalis_service::*;
use yalis_wire::Frame;

#[test]
fn model_peers_cannot_be_accepted_as_native_or_without_phase_ack_capability() {
    for mode in [WorkerMode::Native, WorkerMode::ModelOnly] {
        let hello = new_session_hello(mode).unwrap();
        let epoch = hello.epoch();
        validate_session_hello(&hello, epoch, mode).unwrap();
        let other = if mode == WorkerMode::Native {
            WorkerMode::ModelOnly
        } else {
            WorkerMode::Native
        };
        assert!(validate_session_hello(&hello, epoch, other).is_err());
    }
    let epoch = Epoch {
        session: [1; 16],
        route: 0,
    };
    assert!(
        validate_session_hello(
            &Frame::Hello {
                epoch,
                capabilities: 0b111
            },
            epoch,
            WorkerMode::Native
        )
        .is_err()
    );
}
