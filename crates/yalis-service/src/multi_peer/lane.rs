use crate::Result;
use std::collections::VecDeque;
use tokio::sync::mpsc;
use yalis_core::{MAX_BUFFER_BYTES, MAX_RECORDS};
use yalis_wire::Frame;

/// The supervisor must never await a peer writer. A brief full channel keeps
/// ordered accepted frames here; byte/frame limits remain explicit failures.
pub(super) struct Outbox {
    sender: mpsc::Sender<Frame>,
    pending: VecDeque<(Frame, usize)>,
    bytes: usize,
}
impl Outbox {
    pub fn new(sender: mpsc::Sender<Frame>) -> Self {
        Self {
            sender,
            pending: VecDeque::new(),
            bytes: 0,
        }
    }
    pub fn push(&mut self, frame: Frame) -> Result<()> {
        let frame = if self.pending.is_empty() {
            match self.sender.try_send(frame) {
                Ok(()) => return Ok(()),
                Err(mpsc::error::TrySendError::Full(frame)) => frame,
                Err(_) => return Err(std::io::Error::other("Peer writer closed").into()),
            }
        } else {
            frame
        };
        let count = yalis_wire::encode(&frame)?.len();
        if self.pending.len() >= MAX_RECORDS || count > MAX_BUFFER_BYTES.saturating_sub(self.bytes)
        {
            return Err(std::io::Error::other("Peer writer backlog limit").into());
        }
        self.bytes += count;
        self.pending.push_back((frame, count));
        Ok(())
    }
    pub fn flush(&mut self) -> Result<()> {
        while let Some((frame, count)) = self.pending.pop_front() {
            match self.sender.try_send(frame) {
                Ok(()) => self.bytes -= count,
                Err(mpsc::error::TrySendError::Full(frame)) => {
                    self.pending.push_front((frame, count));
                    break;
                }
                Err(_) => return Err(std::io::Error::other("Peer writer closed").into()),
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn full_writer_keeps_order_without_blocking_or_losing_a_burst() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut lane = Outbox::new(tx);
        let frame = |id| Frame::Probe {
            epoch: yalis_core::Epoch {
                session: [1; 16],
                route: 1,
            },
            id,
        };
        for id in 1..=128 {
            lane.push(frame(id)).unwrap();
        }
        lane.flush().unwrap();
        assert_eq!(lane.pending.len(), 127);
        for id in 1..=128 {
            assert_eq!(rx.recv().await.unwrap(), frame(id));
            lane.flush().unwrap();
        }
        assert!(lane.pending.is_empty());
        assert_eq!(lane.bytes, 0);
    }
}
