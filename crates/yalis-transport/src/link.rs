use quinn::Connection;
use yalis_core::{DATAGRAM_CAP, Epoch, Snapshot};
use yalis_wire::{Frame, REQUIRED_CAPABILITIES, decode, encode, fragment};

use crate::{FrameReader, FrameWriter, Lane, Result, invalid};

/// Independent channel handles share only QUIC congestion control.
/// Transport possession is not input authority: route/lease checks stay in core.
#[derive(Clone)]
pub struct Link {
    connection: Connection,
}

impl Link {
    pub fn remote_address(&self) -> std::net::SocketAddr {
        self.connection.remote_address()
    }
    pub(crate) fn new(connection: Connection) -> Self {
        Self { connection }
    }

    /// Certificate presented by the peer on the completed, authenticated TLS
    /// connection. Multi-peer policy must still check the expected device/role.
    pub fn peer_certificate(&self) -> Result<rustls::pki_types::CertificateDer<'static>> {
        self.connection
            .peer_identity()
            .and_then(|id| {
                id.downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>()
                    .ok()
            })
            .and_then(|certificates| certificates.first().cloned())
            .ok_or_else(|| invalid("TLS peer certificate unavailable"))
    }

    pub fn is_closed(&self) -> bool {
        self.connection.close_reason().is_some()
    }

    pub async fn open_control(&self) -> Result<(FrameWriter, FrameReader)> {
        let (send, recv) = self.connection.open_bi().await?;
        Ok((
            FrameWriter::new(send, Lane::Control),
            FrameReader::new(recv, Lane::Control),
        ))
    }

    pub async fn accept_control(&self) -> Result<(FrameWriter, FrameReader)> {
        let (send, recv) = self.connection.accept_bi().await?;
        Ok((
            FrameWriter::new(send, Lane::Control),
            FrameReader::new(recv, Lane::Control),
        ))
    }

    /// Second bidirectional stream, reserved for optional desktop features.
    pub async fn open_auxiliary(&self) -> Result<(quinn::SendStream, quinn::RecvStream)> {
        let (send, recv) = self.connection.open_bi().await?;
        send.set_priority(-10)?;
        Ok((send, recv))
    }
    pub async fn accept_auxiliary(&self) -> Result<(quinn::SendStream, quinn::RecvStream)> {
        let (send, recv) = self.connection.accept_bi().await?;
        send.set_priority(-10)?;
        Ok((send, recv))
    }

    pub async fn open_input(&self) -> Result<FrameWriter> {
        Ok(FrameWriter::new(
            self.connection.open_uni().await?,
            Lane::Input,
        ))
    }

    pub async fn accept_input(&self) -> Result<FrameReader> {
        Ok(FrameReader::new(
            self.connection.accept_uni().await?,
            Lane::Input,
        ))
    }

    pub fn datagram_limit(&self) -> Result<usize> {
        Ok(self
            .connection
            .max_datagram_size()
            .ok_or_else(|| invalid("DATAGRAM unavailable"))?
            .min(DATAGRAM_CAP))
    }

    /// Quinn discards older unsent datagrams under queue pressure. Intentionally
    /// use send_datagram, never send_datagram_wait behind obsolete state.
    pub fn send_datagram(&self, frame: &Frame) -> Result<()> {
        if frame.is_control() {
            return Err(invalid("control frame on datagram lane"));
        }
        let bytes = encode(frame)?;
        if bytes.len() > self.datagram_limit()? {
            return Err(invalid("datagram length limit"));
        }
        self.connection.send_datagram(bytes.into())?;
        Ok(())
    }

    pub fn send_snapshot(&self, snapshot: &Snapshot) -> Result<()> {
        for part in fragment(snapshot, self.datagram_limit()?)? {
            self.send_datagram(&part)?;
        }
        Ok(())
    }

    pub async fn receive_datagram(&self) -> Result<Frame> {
        let bytes = self.connection.read_datagram().await?;
        if bytes.len() > DATAGRAM_CAP {
            return Err(invalid("datagram length limit"));
        }
        let frame = decode(&bytes)?;
        if frame.is_control() {
            return Err(invalid("control frame on datagram lane"));
        }
        Ok(frame)
    }

    pub fn close(&self) {
        self.connection.close(0_u32.into(), b"YALIS closed");
    }
    pub fn diagnostics(&self) -> String {
        let stats = self.connection.stats();
        format!(
            "rtt_us={}; udp_sent={}; udp_received={}; lost_packets={}",
            self.connection.rtt().as_micros(),
            stats.udp_tx.datagrams,
            stats.udp_rx.datagrams,
            stats.path.lost_packets
        )
    }
    pub fn rtt(&self) -> std::time::Duration {
        self.connection.rtt()
    }
    pub fn stats(&self) -> quinn::ConnectionStats {
        self.connection.stats()
    }

    pub async fn closed(&self) -> crate::Error {
        self.connection.closed().await.into()
    }

    pub fn validate_hello(frame: &Frame, epoch: Epoch) -> Result<()> {
        match frame {
            Frame::Hello {
                epoch: e,
                capabilities,
            } if *e == epoch && capabilities & REQUIRED_CAPABILITIES == REQUIRED_CAPABILITIES => {
                Ok(())
            }
            _ => Err(invalid("incompatible YALIS hello")),
        }
    }
}
