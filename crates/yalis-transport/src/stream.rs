use quinn::{RecvStream, SendStream};
use tokio::io::{AsyncRead, AsyncReadExt};
use yalis_wire::{Frame, MAX_FRAME, decode, encode};

use crate::{Result, invalid};

#[derive(Clone, Copy)]
pub enum Lane {
    Control,
    Input,
}

impl Lane {
    fn permits(self, frame: &Frame) -> bool {
        match self {
            Self::Control => frame.is_control(),
            Self::Input => matches!(frame, Frame::Records { .. }),
        }
    }
}

pub struct FrameWriter {
    stream: SendStream,
    lane: Lane,
}
impl FrameWriter {
    pub(crate) fn new(stream: SendStream, lane: Lane) -> Self {
        Self { stream, lane }
    }

    /// Drive from a dedicated writer task. If cancelled mid-write, terminate
    /// the connection/epoch; a partial frame must never be retried in place.
    pub async fn send(&mut self, frame: &Frame) -> Result<()> {
        if !self.lane.permits(frame) {
            return Err(invalid("frame on wrong stream"));
        }
        let bytes = encode(frame)?;
        self.stream
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .await?;
        self.stream.write_all(&bytes).await?;
        Ok(())
    }

    pub fn finish(&mut self) -> Result<()> {
        Ok(self.stream.finish()?)
    }
}

/// Partial read progress belongs to the reader, not an individual future.
/// Cancellation while awaiting more bytes cannot lose framing progress.
pub struct FrameReader<R = RecvStream> {
    stream: R,
    lane: Lane,
    header: [u8; 4],
    header_filled: usize,
    payload: Vec<u8>,
    filled: usize,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    pub(crate) fn new(stream: R, lane: Lane) -> Self {
        Self {
            stream,
            lane,
            header: [0; 4],
            header_filled: 0,
            payload: Vec::new(),
            filled: 0,
        }
    }

    pub async fn receive(&mut self) -> Result<Frame> {
        while self.header_filled < 4 {
            let n = self
                .stream
                .read(&mut self.header[self.header_filled..])
                .await?;
            if n == 0 {
                return Err(invalid("stream ended inside frame header"));
            }
            self.header_filled += n;
        }
        if self.payload.is_empty() {
            let length = u32::from_be_bytes(self.header) as usize;
            if length == 0 || length > MAX_FRAME {
                return Err(invalid("frame length limit"));
            }
            self.payload.resize(length, 0);
        }
        while self.filled < self.payload.len() {
            let n = self.stream.read(&mut self.payload[self.filled..]).await?;
            if n == 0 {
                return Err(invalid("stream ended inside frame payload"));
            }
            self.filled += n;
        }
        let frame = decode(&self.payload)?;
        if !self.lane.permits(&frame) {
            return Err(invalid("frame on wrong stream"));
        }
        self.header_filled = 0;
        self.payload.clear();
        self.filled = 0;
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncWriteExt, duplex};
    use yalis_core::Epoch;

    #[tokio::test]
    async fn cancellation_preserves_partial_header_and_payload() {
        let (mut send, recv) = duplex(128);
        let mut reader = FrameReader::new(recv, Lane::Input);
        let frame = Frame::Records {
            epoch: Epoch {
                session: [0; 16],
                route: 1,
            },
            records: vec![],
        };
        let payload = encode(&frame).unwrap();
        let header = (payload.len() as u32).to_be_bytes();
        send.write_all(&header[..2]).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(2), reader.receive())
                .await
                .is_err()
        );
        assert_eq!(reader.header_filled, 2);
        send.write_all(&header[2..]).await.unwrap();
        send.write_all(&payload[..7]).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(2), reader.receive())
                .await
                .is_err()
        );
        assert_eq!(reader.filled, 7);
        send.write_all(&payload[7..]).await.unwrap();
        assert_eq!(reader.receive().await.unwrap(), frame);
    }

    #[tokio::test]
    async fn oversized_length_is_rejected_before_payload_allocation() {
        let (mut send, recv) = duplex(128);
        let mut reader = FrameReader::new(recv, Lane::Input);
        send.write_all(&((MAX_FRAME + 1) as u32).to_be_bytes())
            .await
            .unwrap();
        assert!(reader.receive().await.is_err());
        assert!(reader.payload.is_empty());
    }

    #[tokio::test]
    async fn truncated_payload_or_wrong_lane_is_an_error() {
        for truncate in [false, true] {
            let (mut send, recv) = duplex(128);
            let mut reader = FrameReader::new(recv, Lane::Input);
            let frame = Frame::Prepare(Epoch {
                session: [0; 16],
                route: 1,
            });
            let payload = encode(&frame).unwrap();
            send.write_all(&(payload.len() as u32).to_be_bytes())
                .await
                .unwrap();
            send.write_all(if truncate { &payload[..3] } else { &payload })
                .await
                .unwrap();
            send.shutdown().await.unwrap();
            assert!(reader.receive().await.is_err());
        }
    }
}
