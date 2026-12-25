use super::{AuthorizedPeer, Destination, MultiPeerSettings, PeerId, TrustRegistry};
use crate::{ConfiguredRole, Result};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
};
use yalis_transport::Link;

/// Admission/selection rejection must not abort another active destination.
/// IdentityExhausted requires shutdown; shutdown itself allocates no IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoordinatorError {
    NotHost,
    Stopped,
    UntrustedClient,
    AlreadyConnected,
    InvalidActivation,
    NoDestination,
    DestinationUnavailable,
    IdentityExhausted,
}
impl fmt::Display for CoordinatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotHost => "Coordinator requires host settings",
            Self::Stopped => "Coordinator is stopped",
            Self::UntrustedClient => "Unknown or disabled client",
            Self::AlreadyConnected => "Peer already has a connected session",
            Self::InvalidActivation => "Switch activation must be nonzero",
            Self::NoDestination => "No available destination",
            Self::DestinationUnavailable => "Destination is not ready",
            Self::IdentityExhausted => "Coordinator identity exhausted; shutdown required",
        })
    }
}
impl std::error::Error for CoordinatorError {}

/// Tokens are local, opaque capabilities, never deserialized from a peer.
/// A random run identity rejects callbacks from a retired coordinator instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionId {
    run: [u8; 16],
    serial: u64,
}
impl SelectionId {
    pub fn serial(self) -> u64 {
        self.serial
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerSession {
    peer: PeerId,
    id: SelectionId,
}
impl PeerSession {
    pub fn peer(self) -> PeerId {
        self.peer
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preparation {
    selection: SelectionId,
    target: Destination,
    session: Option<PeerSession>,
}
impl Preparation {
    pub fn selection(self) -> SelectionId {
        self.selection
    }
    pub fn target(self) -> Destination {
        self.target
    }
    pub fn session(self) -> Option<PeerSession> {
        self.session
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant(Preparation);
impl Grant {
    pub fn selection(self) -> SelectionId {
        self.0.selection
    }
    pub fn target(self) -> Destination {
        self.0.target
    }
    pub fn session(self) -> Option<PeerSession> {
        self.0.session
    }
}

/// Effects must be executed by the single trusted owner in order. Preparing
/// grants no input authority. Commit may already have taken effect even if its
/// acknowledgement is lost, so cancelling it always requires retirement proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    CaptureBarrier(SelectionId),
    Prepare(Preparation),
    CancelPreparation(Preparation),
    Retire(Grant),
    Commit(Grant),
    Resume(Grant),
    FocusChanged(Grant),
    CloseSession(PeerSession),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoordinatorPhase {
    Stable,
    Preparing,
    Retiring,
    Committing,
    Blocked,
    Stopped,
}

#[derive(Clone, Copy)]
enum Authority {
    Stable(Grant),
    Retiring(Grant),
    Committing(Grant),
    Vacant,
}
impl Authority {
    fn grant(self) -> Option<Grant> {
        match self {
            Self::Stable(g) | Self::Retiring(g) | Self::Committing(g) => Some(g),
            Self::Vacant => None,
        }
    }
}
struct Session {
    key: PeerSession,
    ready: bool,
    link: Option<Link>,
}
struct Pending {
    ticket: Preparation,
    barrier: bool,
    ready: bool,
}

/// Policy/state-machine foundation, not a native input runner. It assumes a
/// confirmed Host-local startup. The adapter must buffer input at the capture
/// barrier, preserve history/quarantine, and supply genuine backend cleanup
/// evidence. Elapsed time, TLS closure and an ordinary peer message are not
/// retirement evidence. Native adapters execute effects through the source port.
pub struct HostCoordinator {
    registry: TrustRegistry,
    order: Vec<Destination>,
    run: [u8; 16],
    serial: u64,
    selection: SelectionId,
    last_activation: u64,
    last_committed: Destination,
    history: VecDeque<Destination>,
    requested: Destination,
    sessions: BTreeMap<PeerId, Session>,
    authority: Authority,
    pending: Option<Pending>,
    blocked: bool,
    stopped: bool,
}
impl HostCoordinator {
    pub fn new(settings: &MultiPeerSettings) -> Result<Self> {
        settings.validate()?;
        if settings.role != ConfiguredRole::Host {
            return Err(CoordinatorError::NotHost.into());
        }
        let mut run = [0; 16];
        getrandom::fill(&mut run)?;
        let selection = SelectionId { run, serial: 0 };
        Ok(Self {
            registry: TrustRegistry::new(&settings.peers)?,
            order: settings.cycle_order.clone(),
            run,
            serial: 0,
            selection,
            last_activation: 0,
            last_committed: Destination::Host,
            history: VecDeque::new(),
            requested: Destination::Host,
            sessions: BTreeMap::new(),
            authority: Authority::Stable(Grant(Preparation {
                selection,
                target: Destination::Host,
                session: None,
            })),
            pending: None,
            blocked: false,
            stopped: false,
        })
    }
    pub(super) fn replace_registry(&mut self, registry: TrustRegistry, order: Vec<Destination>) {
        self.history.retain(|d| order.contains(d));
        self.registry = registry;
        self.order = order;
    }
    pub fn registry(&self) -> &TrustRegistry {
        &self.registry
    }
    pub fn selection(&self) -> SelectionId {
        self.selection
    }
    pub fn requested(&self) -> Destination {
        self.requested
    }
    pub fn cycle_order(&self) -> &[Destination] {
        &self.order
    }
    /// Possible native authority, including a commit awaiting acknowledgement
    /// or a revoked owner whose retirement has not yet been confirmed.
    pub fn authority(&self) -> Option<Grant> {
        self.authority.grant()
    }
    pub fn phase(&self) -> CoordinatorPhase {
        if self.blocked {
            return CoordinatorPhase::Blocked;
        }
        match self.authority {
            Authority::Retiring(_) => CoordinatorPhase::Retiring,
            Authority::Committing(_) => CoordinatorPhase::Committing,
            Authority::Vacant if self.stopped => CoordinatorPhase::Stopped,
            Authority::Stable(_) if self.pending.is_none() => CoordinatorPhase::Stable,
            _ => CoordinatorPhase::Preparing,
        }
    }
    /// Only this grant may receive new input. None means hold the ordered
    /// capture queue; never use Host as an implicit A-to-B intermediate route.
    pub fn focused(&self) -> Option<Grant> {
        if self.stopped || self.pending.is_some() {
            return None;
        }
        match self.authority {
            Authority::Stable(grant) if self.current(grant.0) => Some(grant),
            _ => None,
        }
    }
    pub fn connected(&mut self, peer: AuthorizedPeer) -> Result<PeerSession> {
        self.ensure_running()?;
        // A token from an older trust snapshot cannot bypass current pins.
        self.registry
            .authenticate(&peer.link, Some(peer.id), peer.role)?;
        self.admit(peer.id, Some(peer.link))
    }
    fn admit(&mut self, peer: PeerId, link: Option<Link>) -> Result<PeerSession> {
        self.ensure_running()?;
        if !self
            .registry
            .get(peer)
            .is_some_and(|p| p.enabled && p.role == ConfiguredRole::Client)
        {
            return Err(CoordinatorError::UntrustedClient.into());
        }
        if self.sessions.contains_key(&peer) {
            return Err(CoordinatorError::AlreadyConnected.into());
        }
        let key = PeerSession {
            peer,
            id: self.next_id()?,
        };
        self.sessions.insert(
            peer,
            Session {
                key,
                ready: false,
                link,
            },
        );
        Ok(key)
    }
    /// TLS connection/readiness never selects a destination or steals focus.
    pub fn set_ready(&mut self, key: PeerSession, ready: bool) -> Result<Vec<Effect>> {
        self.ensure_running()?;
        let Some(session) = self.sessions.get_mut(&key.peer).filter(|s| s.key == key) else {
            return Ok(Vec::new());
        };
        session.ready = ready;
        if ready {
            Ok(Vec::new())
        } else {
            self.unavailable(key)
        }
    }
    pub fn disconnected(&mut self, key: PeerSession) -> Result<Vec<Effect>> {
        if !self.sessions.get(&key.peer).is_some_and(|s| s.key == key) {
            return Ok(Vec::new());
        }
        self.sessions.remove(&key.peer);
        if self.stopped {
            return Ok(Vec::new());
        }
        self.unavailable(key)
    }
    pub fn revoke_peer(&mut self, peer: PeerId) -> Result<Vec<Effect>> {
        self.ensure_running()?;
        self.registry.disable(peer)?;
        let Some(session) = self.sessions.remove(&peer) else {
            return Ok(Vec::new());
        };
        let mut effects = vec![Effect::CloseSession(session.key)];
        effects.extend(self.unavailable(session.key)?);
        Ok(effects)
    }
    pub fn selectable(&self, destination: Destination) -> bool {
        match destination {
            Destination::Host => !self.stopped,
            Destination::Peer(peer) => {
                !self.stopped
                    && self.registry.get(peer).is_some_and(|p| p.enabled)
                    && self
                        .sessions
                        .get(&peer)
                        .is_some_and(|s| s.ready && s.link.as_ref().is_none_or(|l| !l.is_closed()))
            }
        }
    }
    /// One owner-numbered physical switch activation, not a repeat tick or a
    /// network retry. The service must keep this counter monotonic across
    /// capture-helper restarts. Rapid presses advance from requested focus.
    pub fn cycle(&mut self, activation: u64) -> Result<Vec<Effect>> {
        self.ensure_running()?;
        if activation == 0 {
            return Err(CoordinatorError::InvalidActivation.into());
        }
        if activation <= self.last_activation {
            return Ok(Vec::new());
        }
        let position = self
            .order
            .iter()
            .position(|d| *d == self.requested)
            .expect("validated cycle order");
        let next = (1..=self.order.len())
            .map(|n| self.order[(position + n) % self.order.len()])
            .find(|d| self.selectable(*d))
            .ok_or(CoordinatorError::NoDestination)?;
        let effects = self.select(next)?;
        self.last_activation = activation;
        Ok(effects)
    }
    /// Selector-mode tap policy. Preview, preparation and connection arrival
    /// never enter MRU history. Keep the legacy cycle entry point for old
    /// capture adapters until the coordinated selector rollout is ready.
    pub fn toggle_previous(&mut self, activation: u64) -> Result<Vec<Effect>> {
        self.ensure_running()?;
        if activation == 0 {
            return Err(CoordinatorError::InvalidActivation.into());
        }
        if activation <= self.last_activation {
            return Ok(Vec::new());
        }
        // A second tap before the first commit returns to actual focus rather
        // than treating an uncommitted preview as the previous device.
        let target = self.previous_target();
        let effects = self.select(target)?;
        self.last_activation = activation;
        Ok(effects)
    }
    pub fn previous_target(&self) -> Destination {
        (self.requested != self.last_committed && self.selectable(self.last_committed))
            .then_some(self.last_committed)
            .or_else(|| {
                self.history
                    .iter()
                    .copied()
                    .find(|d| *d != self.requested && self.selectable(*d))
            })
            .or_else(|| {
                self.order
                    .iter()
                    .copied()
                    .find(|d| *d != self.requested && self.selectable(*d))
            })
            .unwrap_or(self.requested)
    }
    /// Target policy for local controls/edge rules; no direct key bindings are
    /// implemented here. Duplicate intent is a no-op, never another toggle.
    pub fn select(&mut self, target: Destination) -> Result<Vec<Effect>> {
        self.ensure_running()?;
        if !self.selectable(target) {
            return Err(CoordinatorError::DestinationUnavailable.into());
        }
        if self.requested == target
            && (self.pending.is_some() || matches!(self.authority, Authority::Committing(_)))
        {
            return Ok(Vec::new());
        }
        if let Authority::Stable(grant) = self.authority
            && grant.target() == target
            && self.current(grant.0)
        {
            if self.pending.is_none() && self.requested == target {
                return Ok(Vec::new());
            }
            let selection = self.next_id()?;
            let mut effects = Vec::new();
            self.cancel_pending(&mut effects);
            self.selection = selection;
            self.requested = target;
            effects.push(Effect::Resume(grant));
            return Ok(effects);
        }
        let ticket = Preparation {
            selection: self.next_id()?,
            target,
            session: match target {
                Destination::Host => None,
                Destination::Peer(id) => Some(self.sessions[&id].key),
            },
        };
        let mut effects = Vec::new();
        self.cancel_pending(&mut effects);
        self.selection = ticket.selection;
        self.requested = target;
        self.pending = Some(Pending {
            ticket,
            barrier: false,
            ready: false,
        });
        // A commit is already possible native authority, even before its ACK.
        if matches!(self.authority, Authority::Committing(_)) {
            self.retire(&mut effects);
        }
        effects.push(Effect::CaptureBarrier(ticket.selection));
        effects.push(Effect::Prepare(ticket));
        Ok(effects)
    }
    /// Only the focused authenticated session may request a target, based on
    /// the current roster revision. Stale requests/retries are discarded.
    pub fn select_from_peer(
        &mut self,
        session: PeerSession,
        observed: SelectionId,
        target: Destination,
    ) -> Result<Vec<Effect>> {
        if observed != self.selection
            || !self.focused().is_some_and(|g| g.session() == Some(session))
        {
            return Ok(Vec::new());
        }
        self.select(target)
    }
    pub fn capture_barrier(&mut self, selection: SelectionId) -> Vec<Effect> {
        if let Some(pending) = &mut self.pending
            && pending.ticket.selection == selection
        {
            pending.barrier = true;
        }
        self.advance()
    }
    /// The trusted adapter validates the existing native prepare/deadline
    /// protocol first. This policy acknowledgement does not renew a lease.
    pub fn prepared(&mut self, ticket: Preparation) -> Vec<Effect> {
        if self.current(ticket)
            && let Some(pending) = &mut self.pending
            && pending.ticket == ticket
        {
            pending.ready = true;
        }
        self.advance()
    }
    pub fn preparation_failed(&mut self, ticket: Preparation) -> Result<Vec<Effect>> {
        if !self.pending.as_ref().is_some_and(|p| p.ticket == ticket) {
            return Ok(Vec::new());
        }
        let mut effects = Vec::new();
        self.cancel_pending(&mut effects);
        if ticket.target == Destination::Host {
            effects.extend(self.shutdown());
            return Ok(effects);
        }
        let fallback = match self.authority {
            Authority::Stable(grant) if self.current(grant.0) => grant.target(),
            _ => Destination::Host,
        };
        effects.extend(self.select(fallback)?);
        Ok(effects)
    }
    /// Only a trusted native/session supervisor may call this after confirmed
    /// release/death/expiry proof for this exact grant. A peer disconnect or
    /// successful transport write must never call this as a shortcut.
    pub fn retirement_confirmed(&mut self, grant: Grant) -> Vec<Effect> {
        if !matches!(self.authority, Authority::Retiring(current) if current == grant) {
            return Vec::new();
        }
        self.authority = Authority::Vacant;
        self.blocked = false;
        self.advance()
    }
    /// Keep the same owner retained; a later positive confirmation can recover.
    pub fn retirement_unconfirmed(&mut self, grant: Grant) {
        if matches!(self.authority, Authority::Retiring(current) if current == grant) {
            self.blocked = true;
        }
    }
    pub fn committed(&mut self, grant: Grant) -> Vec<Effect> {
        if !self.stopped
            && self.pending.is_none()
            && self.current(grant.0)
            && matches!(self.authority, Authority::Committing(current) if current == grant)
        {
            if self.last_committed != grant.target() {
                self.history
                    .retain(|d| *d != self.last_committed && *d != grant.target());
                self.history.push_front(self.last_committed);
                self.last_committed = grant.target();
            }
            self.authority = Authority::Stable(grant);
            return vec![Effect::FocusChanged(grant)];
        }
        Vec::new()
    }
    pub fn commit_failed(&mut self, grant: Grant) -> Result<Vec<Effect>> {
        if !matches!(self.authority, Authority::Committing(current) if current == grant) {
            return Ok(Vec::new());
        }
        if grant.target() == Destination::Host {
            return Ok(self.shutdown());
        }
        self.select(Destination::Host)
    }
    /// Always available, including counter exhaustion. No new authority is
    /// issued; retain any possible owner until its genuine retirement proof.
    pub fn shutdown(&mut self) -> Vec<Effect> {
        if self.stopped {
            return Vec::new();
        }
        self.stopped = true;
        let mut effects = Vec::new();
        self.cancel_pending(&mut effects);
        self.retire(&mut effects);
        effects.extend(self.sessions.values().map(|s| Effect::CloseSession(s.key)));
        self.sessions.clear();
        effects
    }
    fn advance(&mut self) -> Vec<Effect> {
        if self.stopped || self.blocked {
            return Vec::new();
        }
        let Some(pending) = &self.pending else {
            return Vec::new();
        };
        if !pending.barrier || !pending.ready || !self.current(pending.ticket) {
            return Vec::new();
        }
        let mut effects = Vec::new();
        match self.authority {
            Authority::Stable(_) => self.retire(&mut effects),
            Authority::Vacant => {
                let grant = Grant(self.pending.take().unwrap().ticket);
                self.authority = Authority::Committing(grant);
                effects.push(Effect::Commit(grant));
            }
            _ => (),
        }
        effects
    }
    fn retire(&mut self, effects: &mut Vec<Effect>) {
        if let Authority::Stable(grant) | Authority::Committing(grant) = self.authority {
            self.authority = Authority::Retiring(grant);
            effects.push(Effect::Retire(grant));
        }
    }
    fn unavailable(&mut self, key: PeerSession) -> Result<Vec<Effect>> {
        let mut effects = Vec::new();
        if let Some(ticket) = self
            .pending
            .as_ref()
            .filter(|p| p.ticket.session == Some(key))
            .map(|p| p.ticket)
        {
            effects.extend(self.preparation_failed(ticket)?);
        }
        if self
            .authority
            .grant()
            .is_some_and(|g| g.session() == Some(key))
        {
            if self.pending.is_none() && !self.stopped {
                effects.extend(self.select(Destination::Host)?);
            }
            self.retire(&mut effects);
            effects.extend(self.advance());
        }
        Ok(effects)
    }
    fn current(&self, ticket: Preparation) -> bool {
        match ticket.target {
            Destination::Host => !self.stopped && ticket.session.is_none(),
            Destination::Peer(peer) => {
                self.selectable(ticket.target)
                    && self
                        .sessions
                        .get(&peer)
                        .is_some_and(|s| Some(s.key) == ticket.session)
            }
        }
    }
    fn cancel_pending(&mut self, effects: &mut Vec<Effect>) {
        if let Some(pending) = self.pending.take() {
            effects.push(Effect::CancelPreparation(pending.ticket));
        }
    }
    fn next_id(&mut self) -> Result<SelectionId> {
        self.serial = self
            .serial
            .checked_add(1)
            .ok_or(CoordinatorError::IdentityExhausted)?;
        Ok(SelectionId {
            run: self.run,
            serial: self.serial,
        })
    }
    fn ensure_running(&self) -> Result<()> {
        if self.stopped {
            Err(CoordinatorError::Stopped.into())
        } else {
            Ok(())
        }
    }
}
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
