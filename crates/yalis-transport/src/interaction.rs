//! Optional interaction streams. Failure must be handled independently of input.
use crate::{Link, Result, invalid};
use quinn::{RecvStream, SendStream};
use serde::{Serialize, de::DeserializeOwned};
use std::{marker::PhantomData, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    time::timeout,
};
use yalis_wire::interaction::{ClipboardData, INTERACTION_PACKET_LIMIT, InteractionControl};

pub trait InteractionPacket: Serialize + DeserializeOwned {
    fn validate(&self) -> std::io::Result<()>;
}
impl InteractionPacket for InteractionControl {
    fn validate(&self) -> std::io::Result<()> {
        self.validate()
    }
}
impl InteractionPacket for ClipboardData {
    fn validate(&self) -> std::io::Result<()> {
        self.validate()
    }
}
pub struct InteractionWriter<P> {
    stream: SendStream,
    packet: PhantomData<P>,
}
impl<P: InteractionPacket> InteractionWriter<P> {
    /// One dedicated writer owns this stream. On uncertain write, drop this
    /// optional lane; never replay a partial frame or close the input link.
    pub async fn send(&mut self, packet: &P) -> Result<()> {
        packet.validate()?;
        let bytes = serde_json::to_vec(packet)?;
        if bytes.len() > INTERACTION_PACKET_LIMIT {
            return Err(invalid("Interaction packet size limit"));
        }
        self.stream
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .await?;
        self.stream.write_all(&bytes).await?;
        Ok(())
    }
}
/// A cancelled receive future retains partial framing, as on the input lane.
pub struct InteractionReader<P, R = RecvStream> {
    stream: R,
    header: [u8; 4],
    header_filled: usize,
    bytes: Vec<u8>,
    filled: usize,
    packet: PhantomData<P>,
}
impl<P: InteractionPacket, R: AsyncRead + Unpin> InteractionReader<P, R> {
    fn new(stream: R) -> Self {
        Self {
            stream,
            header: [0; 4],
            header_filled: 0,
            bytes: Vec::new(),
            filled: 0,
            packet: PhantomData,
        }
    }
    pub async fn receive(&mut self) -> Result<P> {
        while self.header_filled < 4 {
            let count = self
                .stream
                .read(&mut self.header[self.header_filled..])
                .await?;
            if count == 0 {
                return Err(invalid("Interaction stream ended in header"));
            }
            self.header_filled += count;
        }
        if self.bytes.is_empty() {
            let size = u32::from_be_bytes(self.header) as usize;
            if size == 0 || size > INTERACTION_PACKET_LIMIT {
                return Err(invalid("Interaction frame size limit"));
            }
            self.bytes.resize(size, 0);
        }
        while self.filled < self.bytes.len() {
            let count = self.stream.read(&mut self.bytes[self.filled..]).await?;
            if count == 0 {
                return Err(invalid("Interaction stream ended in payload"));
            }
            self.filled += count;
        }
        // Error details are static: serde errors may contain peer field values.
        let packet: P = serde_json::from_slice(&self.bytes)
            .map_err(|_| invalid("Invalid interaction packet"))?;
        packet.validate()?;
        self.header_filled = 0;
        self.bytes.clear();
        self.filled = 0;
        Ok(packet)
    }
}
pub struct InteractionStreams {
    pub control_send: InteractionWriter<InteractionControl>,
    pub control_recv: InteractionReader<InteractionControl>,
    pub clipboard_send: InteractionWriter<ClipboardData>,
    pub clipboard_recv: InteractionReader<ClipboardData>,
}
async fn lane(
    link: &Link,
    host: bool,
    magic: &[u8; 8],
    priority: i32,
) -> Result<(SendStream, RecvStream)> {
    let (mut send, mut recv) = if host {
        link.open_auxiliary().await?
    } else {
        link.accept_auxiliary().await?
    };
    send.set_priority(priority)?;
    if host {
        send.write_all(magic).await?;
    }
    let mut remote = [0; 8];
    recv.read_exact(&mut remote).await?;
    if &remote != magic {
        return Err(invalid("Interaction stream version mismatch"));
    }
    if !host {
        send.write_all(magic).await?;
    }
    Ok((send, recv))
}
/// Call only after mutually authenticated v2 capability negotiation. UI control
/// and bulk clipboard use distinct streams/queues, both below input priority,
/// so a large transfer cannot head-of-line block the selector on that peer.
pub async fn interaction_streams(link: &Link, host: bool) -> Result<InteractionStreams> {
    timeout(Duration::from_secs(5), async {
        let (control_send, control_recv) = lane(link, host, b"YALISU02", -5).await?;
        let (clipboard_send, clipboard_recv) = lane(link, host, b"YALISC02", -10).await?;
        Ok(InteractionStreams {
            control_send: InteractionWriter {
                stream: control_send,
                packet: PhantomData,
            },
            control_recv: InteractionReader::new(control_recv),
            clipboard_send: InteractionWriter {
                stream: clipboard_send,
                packet: PhantomData,
            },
            clipboard_recv: InteractionReader::new(clipboard_recv),
        })
    })
    .await
    .map_err(|_| invalid("Interaction negotiation timeout"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncWriteExt, duplex};
    use yalis_wire::interaction::UiCapabilities;
    #[tokio::test]
    async fn cancelled_partial_ui_read_retains_header_and_payload() {
        let (mut send, recv) = duplex(512);
        let mut reader = InteractionReader::<InteractionControl, _>::new(recv);
        let packet = InteractionControl::Capabilities {
            capabilities: UiCapabilities {
                edges: None,
                selector: true,
                text: true,
                png: false,
                files: false,
                paste_shortcut: None,
            },
        };
        let bytes = serde_json::to_vec(&packet).unwrap();
        let header = (bytes.len() as u32).to_be_bytes();
        send.write_all(&header[..2]).await.unwrap();
        assert!(
            timeout(Duration::from_millis(1), reader.receive())
                .await
                .is_err()
        );
        send.write_all(&header[2..]).await.unwrap();
        send.write_all(&bytes[..5]).await.unwrap();
        assert!(
            timeout(Duration::from_millis(1), reader.receive())
                .await
                .is_err()
        );
        send.write_all(&bytes[5..]).await.unwrap();
        assert_eq!(reader.receive().await.unwrap(), packet);
    }
    #[tokio::test]
    async fn wrong_lane_or_oversize_fails_before_unbounded_allocation() {
        let (mut send, recv) = duplex(512);
        let mut reader = InteractionReader::<ClipboardData, _>::new(recv);
        let bytes = serde_json::to_vec(&InteractionControl::ClipboardCancel { id: 1 }).unwrap();
        send.write_all(&(bytes.len() as u32).to_be_bytes())
            .await
            .unwrap();
        send.write_all(&bytes).await.unwrap();
        assert!(reader.receive().await.is_err());
        let (mut send, recv) = duplex(512);
        let mut reader = InteractionReader::<InteractionControl, _>::new(recv);
        send.write_all(&((INTERACTION_PACKET_LIMIT + 1) as u32).to_be_bytes())
            .await
            .unwrap();
        assert!(reader.receive().await.is_err());
        assert!(reader.bytes.is_empty());
    }
}
