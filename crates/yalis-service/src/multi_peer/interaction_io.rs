//! Optional surface I/O. Each lane has its own bounded queue. Failures retire
//! these streams only; none of these tasks can close the input connection.
use super::*;
use std::{collections::VecDeque, io, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, mpsc},
    task::JoinSet,
};
use yalis_transport::{InteractionAttachment, InteractionHub, Link};
use yalis_wire::interaction::*;

pub(super) enum ControlEvent {
    Attached {
        origin: InteractionOrigin,
        generation: u64,
        control: mpsc::Sender<InteractionControl>,
        data: mpsc::Sender<ClipboardData>,
    },
    Packet {
        origin: InteractionOrigin,
        generation: u64,
        packet: InteractionControl,
    },
    Lost {
        origin: InteractionOrigin,
        generation: u64,
    },
}
pub(super) struct DataEvent {
    pub origin: InteractionOrigin,
    pub generation: u64,
    pub packet: ClipboardData,
}
pub(super) struct Outbox<P> {
    sender: mpsc::Sender<P>,
    pending: VecDeque<P>,
}
impl<P> Outbox<P> {
    pub fn new(sender: mpsc::Sender<P>) -> Self {
        Self {
            sender,
            pending: VecDeque::new(),
        }
    }
    pub fn space(&self) -> bool {
        self.pending.len() < INTERACTION_QUEUE
    }
    pub fn push(&mut self, packet: P) -> io::Result<()> {
        if !self.space() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.pending.push_back(packet);
        self.flush()
    }
    pub fn flush(&mut self) -> io::Result<()> {
        while let Some(packet) = self.pending.pop_front() {
            match self.sender.try_send(packet) {
                Ok(()) => (),
                Err(mpsc::error::TrySendError::Full(packet)) => {
                    self.pending.push_front(packet);
                    break;
                }
                Err(_) => return Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
        Ok(())
    }
}
impl Outbox<InteractionControl> {
    pub fn push_control(&mut self, packet: InteractionControl) -> io::Result<()> {
        // Standby peers can become UI-ready together. Unsent adjacent roster
        // revisions supersede one another; menu/clipboard commands never do.
        if matches!(packet, InteractionControl::Roster { .. })
            && self
                .pending
                .back()
                .is_some_and(|p| matches!(p, InteractionControl::Roster { .. }))
        {
            *self.pending.back_mut().unwrap() = packet;
            return self.flush();
        }
        self.push(packet)
    }
}

#[derive(Clone)]
pub(super) struct Events {
    pub control: mpsc::Sender<ControlEvent>,
    pub data: mpsc::Sender<DataEvent>,
    pub writable: Arc<Notify>,
}
impl Events {
    async fn attach(
        &self,
        origin: InteractionOrigin,
        generation: u64,
    ) -> io::Result<(
        mpsc::Receiver<InteractionControl>,
        mpsc::Receiver<ClipboardData>,
    )> {
        let (control, controls) = mpsc::channel(INTERACTION_QUEUE);
        let (data, packets) = mpsc::channel(INTERACTION_QUEUE);
        self.control
            .send(ControlEvent::Attached {
                origin,
                generation,
                control,
                data,
            })
            .await
            .map_err(|_| stopped())?;
        Ok((controls, packets))
    }
    async fn control(
        &self,
        origin: &InteractionOrigin,
        generation: u64,
        packet: InteractionControl,
    ) -> io::Result<()> {
        self.control
            .send(ControlEvent::Packet {
                origin: origin.clone(),
                generation,
                packet,
            })
            .await
            .map_err(|_| stopped())
    }
    async fn data(
        &self,
        origin: &InteractionOrigin,
        generation: u64,
        packet: ClipboardData,
    ) -> io::Result<()> {
        self.data
            .send(DataEvent {
                origin: origin.clone(),
                generation,
                packet,
            })
            .await
            .map_err(|_| stopped())
    }
}
fn stopped() -> io::Error {
    io::Error::other("Optional UI owner stopped")
}

async fn local_once(
    attachment: &InteractionAttachment,
    origin: &InteractionOrigin,
    generation: u64,
    events: &Events,
) -> io::Result<()> {
    let (mut controls, mut packets) = events.attach(origin.clone(), generation).await?;
    let outgoing_control = async {
        loop {
            let packet = controls.recv().await.ok_or_else(stopped)?;
            events.writable.notify_one();
            tokio::time::timeout(Duration::from_secs(3), attachment.receive_control(packet))
                .await
                .map_err(|_| stopped())??;
        }
        #[allow(unreachable_code)]
        Ok::<(), io::Error>(())
    };
    let outgoing_data = async {
        loop {
            let packet = packets.recv().await.ok_or_else(stopped)?;
            events.writable.notify_one();
            tokio::time::timeout(Duration::from_secs(3), attachment.receive_data(packet))
                .await
                .map_err(|_| stopped())??;
        }
        #[allow(unreachable_code)]
        Ok::<(), io::Error>(())
    };
    let incoming_control = async {
        loop {
            events
                .control(origin, generation, attachment.next_control().await?)
                .await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), io::Error>(())
    };
    let incoming_data = async {
        loop {
            events
                .data(origin, generation, attachment.next_data().await?)
                .await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), io::Error>(())
    };
    tokio::select! { r=outgoing_control=>r, r=outgoing_data=>r, r=incoming_control=>r, r=incoming_data=>r }
}
pub(super) fn spawn_local(
    tasks: &mut JoinSet<()>,
    hub: Arc<InteractionHub>,
    origin: InteractionOrigin,
    events: Events,
) {
    tasks.spawn(async move {
        for generation in 1..u64::MAX {
            let result = match hub.attach() {
                Ok(attachment) => local_once(&attachment, &origin, generation, &events).await,
                Err(error) => Err(error),
            };
            if events
                .control
                .send(ControlEvent::Lost {
                    origin: origin.clone(),
                    generation,
                })
                .await
                .is_err()
            {
                return;
            }
            if result.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(750)).await;
        }
    });
}
async fn peer_once(
    link: &Link,
    origin: &InteractionOrigin,
    generation: u64,
    events: &Events,
    edges: bool,
    files: bool,
) -> yalis_transport::Result<()> {
    let yalis_transport::InteractionStreams {
        mut control_send,
        mut control_recv,
        mut clipboard_send,
        mut clipboard_recv,
    } = yalis_transport::interaction_streams(link, true).await?;
    let (mut controls, mut packets) = events.attach(origin.clone(), generation).await?;
    let outgoing_control = async {
        loop {
            let packet = controls.recv().await.ok_or_else(stopped)?;
            events.writable.notify_one();
            if let Some(packet) = packet.for_features(edges, files) {
                control_send.send(&packet).await?;
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), yalis_transport::Error>(())
    };
    let outgoing_data = async {
        loop {
            let packet = packets.recv().await.ok_or_else(stopped)?;
            events.writable.notify_one();
            clipboard_send.send(&packet).await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), yalis_transport::Error>(())
    };
    let incoming_control = async {
        loop {
            events
                .control(origin, generation, control_recv.receive().await?)
                .await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), yalis_transport::Error>(())
    };
    let incoming_data = async {
        loop {
            events
                .data(origin, generation, clipboard_recv.receive().await?)
                .await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), yalis_transport::Error>(())
    };
    tokio::select! { r=outgoing_control=>r, r=outgoing_data=>r, r=incoming_control=>r, r=incoming_data=>r }
}
pub(super) fn spawn_peer(
    tasks: &mut JoinSet<()>,
    link: Link,
    origin: InteractionOrigin,
    events: Events,
    edges: bool,
    files: bool,
) {
    tasks.spawn(async move {
        for generation in 1..u64::MAX {
            let result = tokio::select! { r=peer_once(&link, &origin, generation, &events,edges,files)=>r, _=link.closed()=>return };
            if events.control.send(ControlEvent::Lost { origin: origin.clone(), generation }).await.is_err() { return; }
            if result.is_ok() { return; }
            tokio::select! { _=tokio::time::sleep(Duration::from_millis(750))=>(), _=link.closed()=>return }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn blocked_clipboard_outbox_keeps_order_and_does_not_block_control() {
        let (send, mut receive) = mpsc::channel(1);
        let mut bulk = Outbox::new(send);
        for n in 0..=INTERACTION_QUEUE {
            bulk.push(n).unwrap();
        }
        assert!(!bulk.space());
        assert_eq!(bulk.push(99).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        let (control, mut controls) = mpsc::channel(1);
        Outbox::new(control).push(42).unwrap();
        assert_eq!(controls.recv().await, Some(42));
        for n in 0..=INTERACTION_QUEUE {
            assert_eq!(receive.recv().await, Some(n));
            bulk.flush().unwrap();
        }
        assert!(bulk.pending.is_empty());
    }
    #[tokio::test]
    async fn peer_surface_failure_leaves_primary_control_and_link_alive() {
        use rustls::pki_types::PrivatePkcs8KeyDer;
        use yalis_transport::{Credentials, PEER_NAME, PeerEndpoint};
        use yalis_wire::Frame;
        let credentials = || {
            let c = rcgen::generate_simple_self_signed(vec![PEER_NAME.into()]).unwrap();
            Credentials {
                certificate: c.cert.der().clone(),
                private_key: PrivatePkcs8KeyDer::from(c.signing_key.serialize_der()).into(),
            }
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            let h = credentials(); let c = credentials(); let hp = h.certificate.clone(); let cp = c.certificate.clone();
            let he = PeerEndpoint::bind_registry("127.0.0.1:0".parse().unwrap(), h, vec![cp]).unwrap();
            let ce = PeerEndpoint::bind_registry("127.0.0.1:0".parse().unwrap(), c, vec![hp]).unwrap();
            let (h, c) = tokio::join!(he.accept(), ce.connect(he.local_addr().unwrap()));
            let (h, c) = (h.unwrap(), c.unwrap());
            let (mut hs, mut hr) = h.open_control().await.unwrap();
            let hello = Frame::Hello { epoch: yalis_core::Epoch { session: [2; 16], route: 0 }, capabilities: yalis_wire::REQUIRED_CAPABILITIES | INTERACTION_CAPABILITY };
            hs.send(&hello).await.unwrap();
            let (mut cs, mut cr) = c.accept_control().await.unwrap();
            assert_eq!(cr.receive().await.unwrap(), hello);
            let hub = Arc::new(InteractionHub::default());
            let client_hub = hub.clone(); let client_link = c.clone();
            let client = tokio::spawn(async move { yalis_transport::serve_interaction_ui(&client_link, client_hub).await });
            let (control, mut controls) = mpsc::channel(8); let (data, _packets) = mpsc::channel(8);
            let mut tasks = JoinSet::new();
            let origin = InteractionOrigin { target: DeviceTarget::Peer(format!("{:032x}", 1)), connection: [2; 16] };
            spawn_peer(&mut tasks, h.clone(), origin.clone(), Events { control, data, writable: Arc::new(Notify::new()) }, false,false);
            let ControlEvent::Attached { origin: attached, generation, control: _surface_control, data: _surface_data } = controls.recv().await.unwrap() else { panic!("Expected attachment"); };
            assert_eq!(attached, origin);
            loop {
                let r = hub.poll(InteractionPoll { capabilities: UiCapabilities { selector: true, ..Default::default() }, ..Default::default() }).unwrap();
                if r.generation != 0 { break; }
                tokio::task::yield_now().await;
            }
            loop {
                if matches!(controls.recv().await.unwrap(), ControlEvent::Packet { packet: InteractionControl::Capabilities { capabilities: UiCapabilities { selector: true, .. } }, .. }) { break; }
            }
            client.abort(); let _ = client.await;
            loop {
                if matches!(controls.recv().await.unwrap(), ControlEvent::Lost { generation: g, .. } if g == generation) { break; }
            }
            assert!(!h.is_closed()); assert!(!c.is_closed());
            cs.send(&hello).await.unwrap();
            assert_eq!(hr.receive().await.unwrap(), hello);
            tasks.abort_all();
            h.close(); c.close();
        }).await.unwrap();
    }
}
