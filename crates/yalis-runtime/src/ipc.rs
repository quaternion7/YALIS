use std::io;
use yalis_wire::{Frame, MAX_FRAME, decode, encode};

/// Development-only sink identity; ordinary service paths must reject it.
pub const WORKER_MODEL_CAPABILITY: u64 = 1 << 63;

/// Optional Linux worker-to-service telemetry. A one-byte body is too short
/// for any wire frame. Never sent to a peer or used to authorize input.
pub const WORKER_MODIFIERS_ENV: &str = "YALIS_WORKER_MODIFIERS";
pub const MODIFIER_PACKET_LEN: usize = 1;

/// Bounded length-prefixed frames for a private inherited worker pipe. This
/// framing grants no public local-user authorization or remote authentication.
#[derive(Default)]
pub struct WorkerInbox {
    buffer: Vec<u8>,
}

impl WorkerInbox {
    pub fn push(&mut self, bytes: &[u8]) -> io::Result<Vec<Frame>> {
        if self.buffer.len() + bytes.len() > MAX_FRAME * 2 + 8 {
            return Err(io::Error::other("Worker input buffer limit"));
        }
        self.buffer.extend_from_slice(bytes);
        let mut frames = Vec::new();
        let mut used = 0;
        while self.buffer.len() - used >= 4 {
            let count =
                u32::from_be_bytes(self.buffer[used..used + 4].try_into().expect("four bytes"))
                    as usize;
            if count == 0 || count > MAX_FRAME {
                return Err(io::Error::other("Worker frame length limit"));
            }
            if self.buffer.len() - used - 4 < count {
                break;
            }
            let frame =
                decode(&self.buffer[used + 4..used + 4 + count]).map_err(io::Error::other)?;
            frames.push(frame);
            used += 4 + count;
        }
        self.buffer.drain(..used);
        Ok(frames)
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }
}

pub fn worker_frame(frame: &Frame) -> io::Result<Vec<u8>> {
    let bytes = encode(frame).map_err(io::Error::other)?;
    let mut output = Vec::with_capacity(bytes.len() + 4);
    output.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    output.extend_from_slice(&bytes);
    Ok(output)
}
