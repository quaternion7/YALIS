//! Independent bounded local UI lanes. UI availability never renews input.
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use yalis_wire::interaction::*;
const UI_LEASE: Duration = Duration::from_secs(3);
struct Lane<T> {
    accepted: u64,
    next: u64,
    incoming: VecDeque<(u64, T)>,
    outgoing: VecDeque<T>,
}
impl<T> Default for Lane<T> {
    fn default() -> Self {
        Self {
            accepted: 0,
            next: 0,
            incoming: VecDeque::new(),
            outgoing: VecDeque::new(),
        }
    }
}
impl<T: Clone> Lane<T> {
    fn poll(&mut self, ack: u64, sequence: u64, packet: Option<T>) -> io::Result<()> {
        if ack > self.next {
            return Err(bad("UI acknowledgement exceeds delivered sequence"));
        }
        while self.incoming.front().is_some_and(|(id, _)| *id <= ack) {
            self.incoming.pop_front();
        }
        if let Some(packet) = packet
            && sequence > self.accepted
        {
            if sequence != self.accepted + 1 {
                return Err(bad("UI sequence gap"));
            }
            if self.outgoing.len() < INTERACTION_QUEUE {
                self.outgoing.push_back(packet);
                self.accepted = sequence;
            }
        }
        Ok(())
    }
    fn receive(&mut self, packet: T) -> io::Result<()> {
        if self.incoming.len() >= INTERACTION_QUEUE {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.next = self
            .next
            .checked_add(1)
            .filter(|n| *n < u64::MAX)
            .ok_or_else(|| bad("UI sequence exhausted"))?;
        self.incoming.push_back((self.next, packet));
        Ok(())
    }
}
#[derive(Default)]
struct State {
    generation: u64,
    active: bool,
    control: Lane<InteractionControl>,
    data: Lane<ClipboardData>,
    capabilities: UiCapabilities,
    polled: Option<Instant>,
    sent: Option<UiCapabilities>,
    roster: Option<DeviceRoster>,
}
impl State {
    fn capabilities(&self) -> UiCapabilities {
        if self.active && self.polled.is_some_and(|t| t.elapsed() < UI_LEASE) {
            self.capabilities
        } else {
            UiCapabilities::default()
        }
    }
    fn current(&self, generation: u64) -> io::Result<()> {
        if !self.active || self.generation != generation {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "UI attachment ended",
            ))
        } else {
            Ok(())
        }
    }
}
#[derive(Default)]
pub struct InteractionHub {
    pub audio: Arc<crate::AudioHub>,
    state: Mutex<State>,
    ready: Notify,
    space: Notify,
}
impl InteractionHub {
    pub fn roster(&self) -> Option<DeviceRoster> {
        let s = self.state.lock().unwrap();
        s.active.then(|| s.roster.clone()).flatten()
    }
    pub fn attach(self: &Arc<Self>) -> io::Result<InteractionAttachment> {
        let mut s = self.state.lock().unwrap();
        let generation = s
            .generation
            .checked_add(1)
            .filter(|n| *n < u64::MAX)
            .ok_or_else(|| bad("UI generation exhausted"))?;
        *s = State {
            generation,
            active: true,
            ..State::default()
        };
        drop(s);
        self.ready.notify_waiters();
        self.space.notify_waiters();
        Ok(InteractionAttachment(Arc::new(Attachment {
            hub: self.clone(),
            generation,
        })))
    }
    pub fn poll(&self, poll: InteractionPoll) -> io::Result<InteractionReply> {
        if let Some(p) = &poll.control {
            p.validate()?;
        }
        if let Some(p) = &poll.data {
            p.validate()?;
        }
        let mut s = self.state.lock().unwrap();
        if !s.active {
            return Ok(InteractionReply::default());
        }
        s.polled = Some(Instant::now());
        s.capabilities = poll.capabilities;
        if poll.generation == s.generation {
            s.control
                .poll(poll.ack_control, poll.sequence_control, poll.control)?;
            s.data.poll(poll.ack_data, poll.sequence_data, poll.data)?;
        }
        let reply = InteractionReply {
            generation: s.generation,
            accepted_control: s.control.accepted,
            accepted_data: s.data.accepted,
            control: s.control.incoming.front().cloned(),
            data: s.data.incoming.front().cloned(),
        };
        drop(s);
        self.ready.notify_waiters();
        self.space.notify_waiters();
        Ok(reply)
    }
}
struct Attachment {
    hub: Arc<InteractionHub>,
    generation: u64,
}
impl Drop for Attachment {
    fn drop(&mut self) {
        let mut s = self.hub.state.lock().unwrap();
        if s.generation == self.generation {
            *s = State {
                generation: s.generation,
                ..State::default()
            };
        }
        drop(s);
        self.hub.ready.notify_waiters();
        self.hub.space.notify_waiters();
    }
}
#[derive(Clone)]
pub struct InteractionAttachment(Arc<Attachment>);
impl InteractionAttachment {
    pub fn generation(&self) -> u64 {
        self.0.generation
    }
    pub fn capabilities(&self) -> UiCapabilities {
        let s = self.0.hub.state.lock().unwrap();
        if s.current(self.0.generation).is_ok() {
            s.capabilities()
        } else {
            UiCapabilities::default()
        }
    }
    pub fn try_control(&self, packet: InteractionControl) -> io::Result<()> {
        packet.validate()?;
        let mut s = self.0.hub.state.lock().unwrap();
        s.current(self.0.generation)?;
        s.control.receive(packet.clone())?;
        if let InteractionControl::Roster { roster } = packet {
            s.roster = Some(roster);
        }
        Ok(())
    }
    pub fn try_data(&self, packet: ClipboardData) -> io::Result<()> {
        packet.validate()?;
        let mut s = self.0.hub.state.lock().unwrap();
        s.current(self.0.generation)?;
        s.data.receive(packet)
    }
    pub async fn receive_control(&self, packet: InteractionControl) -> io::Result<()> {
        loop {
            let notified = self.0.hub.space.notified();
            match self.try_control(packet.clone()) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => notified.await,
                result => return result,
            }
        }
    }
    pub async fn receive_data(&self, packet: ClipboardData) -> io::Result<()> {
        loop {
            let notified = self.0.hub.space.notified();
            match self.try_data(packet.clone()) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => notified.await,
                result => return result,
            }
        }
    }
    pub async fn next_control(&self) -> io::Result<InteractionControl> {
        loop {
            let notified = self.0.hub.ready.notified();
            let until = {
                let mut s = self.0.hub.state.lock().unwrap();
                s.current(self.0.generation)?;
                let capabilities = s.capabilities();
                if s.sent != Some(capabilities) {
                    s.sent = Some(capabilities);
                    return Ok(InteractionControl::Capabilities { capabilities });
                }
                if let Some(p) = s.control.outgoing.pop_front() {
                    return Ok(p);
                }
                s.polled
                    .map(|t| t + UI_LEASE)
                    .filter(|t| *t > Instant::now())
            };
            if let Some(until) = until {
                tokio::select! {_=notified=>(),_=tokio::time::sleep_until(until.into())=>()}
            } else {
                notified.await;
            }
        }
    }
    pub async fn next_data(&self) -> io::Result<ClipboardData> {
        loop {
            let notified = self.0.hub.ready.notified();
            {
                let mut s = self.0.hub.state.lock().unwrap();
                s.current(self.0.generation)?;
                if let Some(p) = s.data.outgoing.pop_front() {
                    return Ok(p);
                }
            }
            notified.await;
        }
    }
}
fn bad(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Client-side bridge to its one interactive UI. The caller logs/contains an
/// error here as optional-feature failure; it must not close the input Link.
pub async fn serve_interaction_ui(
    link: &crate::Link,
    hub: Arc<InteractionHub>,
) -> crate::Result<()> {
    serve_interaction_ui_with_edges(link, hub, false).await
}
pub async fn serve_interaction_ui_with_edges(
    link: &crate::Link,
    hub: Arc<InteractionHub>,
    edges: bool,
) -> crate::Result<()> {
    serve_interaction_ui_with_features(link, hub, edges, false).await
}
pub async fn serve_interaction_ui_with_features(
    link: &crate::Link,
    hub: Arc<InteractionHub>,
    edges: bool,
    files: bool,
) -> crate::Result<()> {
    let streams = crate::interaction_streams(link, false).await?;
    let crate::InteractionStreams {
        mut control_send,
        mut control_recv,
        mut clipboard_send,
        mut clipboard_recv,
    } = streams;
    let attached = hub.attach()?;
    let send_control = async {
        loop {
            if let Some(packet) = attached.next_control().await?.for_features(edges, files) {
                control_send.send(&packet).await?;
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), crate::Error>(())
    };
    let send_data = async {
        loop {
            clipboard_send.send(&attached.next_data().await?).await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), crate::Error>(())
    };
    let receive_control = async {
        loop {
            let packet = control_recv.receive().await?;
            tokio::time::timeout(UI_LEASE, attached.receive_control(packet))
                .await
                .map_err(|_| bad("UI control mailbox not consumed"))??;
        }
        #[allow(unreachable_code)]
        Ok::<(), crate::Error>(())
    };
    let receive_data = async {
        loop {
            let packet = clipboard_recv.receive().await?;
            tokio::time::timeout(UI_LEASE, attached.receive_data(packet))
                .await
                .map_err(|_| bad("UI clipboard mailbox not consumed"))??;
        }
        #[allow(unreachable_code)]
        Ok::<(), crate::Error>(())
    };
    tokio::select! {result=send_control=>result,result=send_data=>result,result=receive_control=>result,result=receive_data=>result}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roster_snapshot_survives_ack_but_never_outlives_its_attachment() {
        let hub = Arc::new(InteractionHub::default());
        let a = hub.attach().unwrap();
        let roster = DeviceRoster {
            scope: InteractionScope {
                run: [1; 16],
                revision: 1,
                selection: 0,
            },
            receiver: DeviceTarget::Host,
            focused: Some(DeviceTarget::Host),
            entries: vec![DeviceEntry {
                target: DeviceTarget::Host,
                label: "Host".into(),
                ready: true,
                capabilities: UiCapabilities::default(),
            }],
        };
        a.try_control(InteractionControl::Roster {
            roster: roster.clone(),
        })
        .unwrap();
        hub.poll(InteractionPoll {
            generation: a.generation(),
            ack_control: 1,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(hub.roster(), Some(roster.clone()));
        for id in 1..=INTERACTION_QUEUE {
            a.try_control(InteractionControl::ClipboardCancel { id: id as u64 })
                .unwrap();
        }
        let mut newer = roster.clone();
        newer.scope.selection = 1;
        assert!(
            a.try_control(InteractionControl::Roster { roster: newer })
                .is_err()
        );
        assert_eq!(hub.roster(), Some(roster));
        let b = hub.attach().unwrap();
        assert!(hub.roster().is_none());
        drop(a);
        assert!(hub.roster().is_none());
        drop(b);
        assert!(hub.roster().is_none());
    }
    #[tokio::test]
    async fn duplicate_poll_is_acknowledged_once_and_old_attachment_cannot_clear_new_one() {
        let hub = Arc::new(InteractionHub::default());
        let old = hub.attach().unwrap();
        let packet = InteractionControl::ClipboardCancel { id: 7 };
        let poll = InteractionPoll {
            generation: old.generation(),
            sequence_control: 1,
            control: Some(packet.clone()),
            ..InteractionPoll::default()
        };
        assert_eq!(hub.poll(poll.clone()).unwrap().accepted_control, 1);
        assert_eq!(hub.poll(poll).unwrap().accepted_control, 1);
        assert!(matches!(
            old.next_control().await.unwrap(),
            InteractionControl::Capabilities { .. }
        ));
        assert_eq!(old.next_control().await.unwrap(), packet);
        assert!(
            tokio::time::timeout(Duration::from_millis(1), old.next_control())
                .await
                .is_err()
        );
        let new = hub.attach().unwrap();
        drop(old);
        assert_eq!(
            hub.poll(InteractionPoll::default()).unwrap().generation,
            new.generation()
        );
        new.try_control(packet).unwrap();
        assert!(
            hub.poll(InteractionPoll::default())
                .unwrap()
                .control
                .is_some()
        );
    }
    #[tokio::test]
    async fn full_clipboard_mailbox_leaves_control_capacity_and_ack_progress_independent() {
        let hub = Arc::new(InteractionHub::default());
        let a = hub.attach().unwrap();
        for id in 1..=INTERACTION_QUEUE as u64 {
            a.try_data(ClipboardData::End { id }).unwrap();
        }
        assert_eq!(
            a.try_data(ClipboardData::End { id: 99 })
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        a.try_control(InteractionControl::ClipboardCancel { id: 99 })
            .unwrap();
        let r = hub.poll(InteractionPoll::default()).unwrap();
        assert_eq!(r.control.unwrap().0, 1);
        assert!(r.data.is_some());
        let r = hub
            .poll(InteractionPoll {
                generation: a.generation(),
                ack_control: 1,
                ..InteractionPoll::default()
            })
            .unwrap();
        assert!(r.control.is_none());
        assert!(r.data.is_some());
    }
    #[tokio::test]
    async fn expired_or_absent_ui_cannot_keep_advertising_overlay_capability() {
        let hub = Arc::new(InteractionHub::default());
        let a = hub.attach().unwrap();
        let caps = UiCapabilities {
            edges: None,
            selector: true,
            text: true,
            png: false,
            files: false,
            paste_shortcut: None,
        };
        hub.poll(InteractionPoll {
            capabilities: caps,
            ..InteractionPoll::default()
        })
        .unwrap();
        assert_eq!(a.capabilities(), caps);
        hub.state.lock().unwrap().polled = Some(Instant::now() - UI_LEASE);
        assert_eq!(a.capabilities(), UiCapabilities::default());
        assert_eq!(
            a.next_control().await.unwrap(),
            InteractionControl::Capabilities {
                capabilities: UiCapabilities::default()
            }
        );
    }
    #[test]
    fn future_ack_or_sequence_gap_cannot_discard_an_incoming_request() {
        let hub = Arc::new(InteractionHub::default());
        let a = hub.attach().unwrap();
        a.try_control(InteractionControl::ClipboardCancel { id: 1 })
            .unwrap();
        assert!(
            hub.poll(InteractionPoll {
                generation: a.generation(),
                ack_control: 2,
                ..InteractionPoll::default()
            })
            .is_err()
        );
        assert!(
            hub.poll(InteractionPoll {
                generation: a.generation(),
                sequence_control: 2,
                control: Some(InteractionControl::ClipboardCancel { id: 2 }),
                ..InteractionPoll::default()
            })
            .is_err()
        );
        assert!(
            hub.poll(InteractionPoll::default())
                .unwrap()
                .control
                .is_some()
        );
    }
}
