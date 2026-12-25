# Input protocol and reconciliation

Version: 0.1. This is a normative logical protocol specification, not runtime
code. Byte-level codec vectors must be fixed and tested before OS integration.
The transport is QUIC through Quinn; no custom reliable UDP transport is added.

## 1. Guarantees and limits

- Within a live routing epoch, apply accepted input records once, in source
  order, except that a snapshot may advance a matching key/button release.
- A snapshot never erases an unseen tap or authorizes an unordered new down.
- After an early release, delayed records cannot reopen the same press.
- Preserve discrete input history while recovery remains inside the configured
  protocol budgets. Beyond those budgets, fail explicitly rather than silently
  dropping input or replaying an arbitrarily old backlog.
- Repeat remains destination-local (OS or app, following REQ-008), outside
  protocol history and freshness authority. Already generated
  repeat characters cannot be retracted. Exactly-once delivery across a process
  crash is not claimed: OS injection and durable application bookkeeping are
  not an atomic transaction. A new session never replays the previous session.

## 2. Connection and channels

Use one mutually authenticated QUIC connection for a configured pair. Trust is
configured explicitly through the local app; credentials are service-owned.
Require DATAGRAM support and disable input/control in 0-RTT. Version or required
capability mismatches fail before capture is redirected.

| Channel | Messages | Delivery |
| --- | --- | --- |
| Control bidirectional stream | Hello/capabilities, route preparation/commit/close, fault | Reliable, ordered within this stream |
| Input unidirectional stream | InputRecord batches | Reliable, ordered history from host to client |
| QUIC datagrams | StateSnapshot parts, RecentRecords, FreshnessProbe, AppliedAck | Unreliable, unordered; explicit application sequences |

Stream and datagram readers must run independently. A stalled stream reader
must not prevent snapshot/probe processing. Datagram scheduling must prefer
new state over queued obsolete state; do not use an API mode that waits behind
old datagrams solely to preserve them. QUIC congestion control and the physical
network are still shared: this is ordering independence, not a separate network.

The opt-in multi-peer extension uses one connection per client with separate
`yalis/2` ALPN, an explicit role/backend-mode preface and one host capture owner.
It retains the existing core record/snapshot codec and freshness rules. See
[MULTI_PEER.md](MULTI_PEER.md) for handshake bytes, per-peer isolation, native
handoff and deployment boundaries. Installed single-pair peers retain `yalis/1`.

Transport ACKs do not prove OS injection. AppliedAck acknowledges application
progress after the input backend accepts the corresponding operations; end-user
application behavior is verified separately by the OS tests.

## 3. Common identities

| Field | Meaning |
| --- | --- |
| protocol_version | Explicit negotiated version; never infer Rust enum layout |
| session_id | Fresh random 128-bit connection/session identity |
| route_epoch | Monotonically increasing u64 routing generation, never reused within the session |
| event_seq | Contiguous u64 record sequence starting at 1 for each remote epoch |
| state_seq | Strictly increasing u64 snapshot sequence, including unchanged heartbeats |
| event_cut | Highest event_seq incorporated into a snapshot's state |
| source_tick | Monotonic source time; shared by records and snapshots, not wall-clock time |
| press_id | The event_seq of a particular key/button down, scoped by session and epoch |

Counter exhaustion requires a clean new session; wrapping is not allowed.
Every input, snapshot, recent-record batch, and acknowledgement carries session
and epoch identity. Old-session, old-epoch, and closed-epoch traffic is ignored.

event_seq, not timestamp, determines event order. state_seq selects the latest
complete snapshot, whose event_cut must never move backwards. Timestamps are
for timing diagnostics and bounded-age checks, not for globally skipping history.

## 4. Input records

An immutable InputRecord contains event_seq, source_tick, kind, and payload:

| Kind | Payload and semantics |
| --- | --- |
| KeyDown | HID usage page/usage and new press_id |
| KeyUp | Same physical key identity and matching press_id |
| ButtonDown / ButtonUp | Mouse button identity and matching press lifetime |
| RelativeMotion | Signed relative X/Y displacement |
| Wheel | Signed vertical/horizontal high-resolution wheel units |

Modifiers are ordinary physical keys. Do not attach a layout-derived modifier
mask that causes the receiver to synthesize additional presses. Do not transmit
source typematic as repeated KeyDown records. A physical release and new press
must have different press_ids, even for the same key.

Keyboard, buttons, wheel, and motion use the same source ordering so moving,
clicking, dragging, and modifier combinations retain their causal relationship.
Contiguous motion may be summed before assigning a record sequence, without
deliberately waiting for more input. Never coalesce across a key/button/wheel or
routing barrier. Relative deltas are not latest-value state: discarding an old
delta loses movement. In this baseline, motion belongs to reliable history too.

## 5. Sender behavior

Maintain the physical input state, the currently routed logical state, and a
bounded journal of unacknowledged InputRecords. Remove source repeats before
creating records. Journal each accepted transition before sending it.

- Send each record through the input stream immediately.
- Also send a RecentRecords datagram containing a bounded tail of complete,
  immutable records. Repeat an unacknowledged recent tail on the heartbeat.
- Send current StateSnapshot immediately on a key/button state change and
  periodically while the remote epoch is active, even if nothing changes.
- Reclaim journal prefixes only after AppliedAck advances history_seq.
- Never keep a silent unbounded backlog. Journal/queue overflow faults the epoch.

Record retransmission, duplicate batches, and snapshots must not themselves
produce another native down or reset the destination's repeat delay.

## 6. Snapshot schema and compactness

A logical StateSnapshot contains session/epoch, state_seq, event_cut,
source_tick, echoed freshness probe ID, and the complete routed set of held
keys and mouse buttons, plus a bounded recent-record tail from the same capture
cut. Each held identity includes its press_id. It represents
state after all records through event_cut, not only the events the receiver has
seen. Suppressed keys from a switch boundary are not part of routed state.

A bitmap compacts common keyboard usages; extension entries encode other HID
pages/usages without remapping or omission. A 256-position bitmap costs 32
bytes, but it is not a promise that all supported input fits in 256 identities.
Press IDs are necessary: the same bitmap can describe two different presses.
Use bounded binary fields and compact integers, not a general-purpose compressor.

For the common single-datagram snapshot, include as many recent complete records
as fit alongside full state, up to the recent-record limit. Merge this embedded
tail before applying snapshot corrections. This prevents ordinary cross-channel
reordering from unnecessarily invalidating historical context. Standalone
RecentRecords datagrams supplement that tail; they are not a substitute for
processing the tail and snapshot atomically at the receiver.

Each datagram must fit the negotiated QUIC datagram payload and the local cap.
When a full logical snapshot does not fit, split it into bounded application
parts with identical session, epoch, state_seq, event_cut, probe, and part_count.
Apply state only after all parts are validated and assembled and its embedded
tail has been merged. Never treat a
partial snapshot as an empty key set. Replace obsolete incomplete assemblies
within the memory budget. RecentRecords datagrams remain independently usable.
Do not rely on IP fragmentation or silently truncate held keys.

## 7. Receiver state

The receiver keeps these separate:

- `history_seq`: last contiguous record resolved through the input backend.
- `pending`: deduplicated records beyond that cursor.
- `history_held`: press lifetimes represented by resolved source history.
- `injected_held`: lifetimes actually held in YALIS virtual devices.
- `closed_early`: already-injected lifetimes released by a newer snapshot.
- `snapshot`: latest complete, validated, fresh snapshot and its event_cut.

Do not equate history_held with injected_held during accelerated release.

## 8. Reconciliation rules

### R1. Validate identity, version, bounds, and freshness

Reject invalid sessions/epochs and malformed or inconsistent frames before
altering state. A conflicting payload for an existing event_seq is a protocol
fault, not a duplicate. Snapshot event_cut/state_seq consistency is checked even
when arrival order differs. Stale snapshots never change state or extend a lease.

### R2. Merge records from both channels

Insert reliable records and RecentRecords into the same event_seq map. Identical
duplicates have no effect. Process only a contiguous prefix; do not inject a new
down, motion, wheel, or click out of order to bypass a missing record.

Process the complete recent records available with a received datagram before
applying its associated state correction. Do not discard records merely because
their event_seq is at or below a snapshot's event_cut.

### R3. Fast release from a complete snapshot

If a fresh snapshot is newer than the resolved history, compare it with
injected_held. For an injected lifetime started at or before event_cut:

- If the snapshot contains the identical identity/press_id, leave it held.
- If it omits that lifetime or contains a different press_id for that identity,
  inject its up immediately, remove it from injected_held, and mark closed_early.
- Never press the replacement lifetime directly from the snapshot.

This up may overtake missing historical records deliberately. history_seq does
not advance because of it. A snapshot older than the resolved history cannot
correct current state. An equal-cut snapshot must agree with the resolved
logical state; a contradiction faults the epoch rather than guessing.

### R4. Resolve delayed history without resurrection

A later matching KeyUp/ButtonUp resolves history but does not inject another up
for a closed_early lifetime. An up can release only its matching injected
lifetime, never a newer press of the same identity. A duplicate old down is
ignored by the history cursor; no reconciliation pass may reopen closed_early.

Do not reconstruct OS state by copying history_held wholesale onto virtual
devices: that would resurrect a lifetime whose up was already accelerated.

An early release may have overtaken an unseen action that originally depended
on that held key/button. Before injecting another down, motion, or wheel record,
compare its required historical held context with injected_held. In version 1,
all source-held keys/buttons are treated as potentially relevant context; do not
guess based on the foreground application. If an unresolved closed_early lifetime
is required, do not inject the action under a different context or re-press the
closed lifetime to manufacture it. Close the epoch with an incomplete-input
fault instead. This deliberately trades availability for consistent input when
an accelerated release crosses unrecovered dependent history. Such faults count
against availability even when the network delay itself was short.

### R5. Preserve unseen taps with a fixed catch-up barrier

If an unapplied down is known by the latest snapshot to have already ended,
do not expose it to the OS while waiting indefinitely for its missing up.
Pin a catch-up barrier at that snapshot's event_cut and wait for contiguous
history through the barrier. Newer snapshots must not keep moving this barrier.

Once complete, resolve the buffered segment in source order in an immediate
backend batch, including every previously unapplied down/up. Do not recreate
original wall-clock gaps. Lifetimes already closed_early remain closed. Apply
any newer snapshot correction after the batch. A superseded epoch is never
replayed, and age/gap/queue budgets still apply while waiting.

This preserves an unseen completed tap without leaving an obsolete down held.
It does not reconstruct repeat characters from an old hold, and it does not
promise original timing after a stall. Batch execution must be serialized with
snapshot correction and backend cleanup. If the backend cannot finish safely,
fault and release rather than retaining a partial stale hold.

### R6. Expire unresolved or stale input explicitly

An expired lease, over-budget gap, old pending batch, injection failure, or
overflow closes the epoch. Release all YALIS-owned keys/buttons, stop accepting
that epoch, and report that input may have been incomplete. Do not claim all
input was delivered, replay the backlog into the host, or automatically switch
back to remote after establishing a new connection. On the same live
authenticated connection, a recoverable epoch fault may resume the user's
Remote selection through the fresh-epoch procedure in section 10.

## 9. Freshness without clock synchronization

The receiver periodically sends a fresh, sequenced FreshnessProbe, remembering
its local monotonic send time. The sender samples state after receiving the
probe and echoes its ID in subsequent snapshots.

Sampling must pass through the source capture/state pipeline, not merely read
a cached state from a still-running network thread. A source capture barrier
must confirm that queued input has been incorporated and native state/capture
health remains valid before that probe may be echoed. Capture overflow,
SYN_DROPPED, a broken hook/driver path, or a stalled capture worker must fault or
withhold freshness. A fresh network response cannot certify stale physical
input. Lost transitions during capture overflow cannot be reconstructed from
the final state, so a state query must not silently turn that loss into success.

A snapshot is lease-valid only if its echoed probe belongs to this session and
epoch and the receiver's local deadline for that probe has not expired:

`lease_deadline = local_probe_send_time + state_age_limit`

The sample was generated after the probe, so this is a conservative age bound
without comparing clocks across machines. Repeated replies to one old probe do
not extend its deadline. Receiving any bytes, a transport ACK, or a higher
state_seq is not sufficient to refresh the lease. Missing new probes ultimately
expires the old lease even if delayed datagrams continue arriving.

Only a complete snapshot can refresh held-state authority. Partial assemblies
and unrelated recent-record batches cannot keep an old held state alive.
Probe creation and timeout checks use a timer path independent of the stream
reader. The backend must also guarantee cleanup if the user-mode service dies
or stalls; a network lease in a stalled thread alone is not a sufficient proof.

## 10. Routing and recovery

```mermaid
stateDiagram-v2
    [*] --> Local
    Local --> Preparing: physical switch
    Preparing --> Remote: receiver ready and route committed
    Preparing --> Local: timeout or rejection
    Remote --> Closing: physical switch
    Closing --> Local: drained and released, or lease recovery
    Remote --> Recovering: fault or disconnect
    Closing --> Recovering: unresolved history
    Recovering --> Local: owned state cleared
```

The host is the routing authority. A remote route opens with a new route_epoch
and an empty initial logical state. The client first confirms backend readiness,
empty owned state, and a valid freshness exchange; the host then commits the
route. The client echoes Commit on the control stream only after accepting it.
The host waits for that echo before sending input records or nonempty state.
Control and input streams have no cross-stream ordering; merely sending Commit
first would not establish receiver readiness. Only committed-epoch input can
be injected. Capability bit 3 requires these explicit phase acknowledgements.

At the actual capture boundary, release the old destination's owned state and
suppress physical keys/buttons held at the boundary until their release. While
the commit is in flight, new input intended for the new destination can only
enter the bounded transition queue; it must not act on both destinations. A
failed transition reports incomplete input instead of replaying uncertain input.

Route messages are idempotent by session/epoch and phase. Preparation alone
does not authorize injection. A close/fault is terminal for that epoch even if
a delayed commit or duplicated prepare arrives afterward. The next remote
activation requires a strictly newer epoch.

For a normal return, the host appends terminal up records for all remaining
routed key/button lifetimes, freezes the journal at final_event_seq, sends an
empty final snapshot and RouteClose carrying that sequence, and stops issuing
freshness responses for that epoch. The client may accelerate releases
immediately, but must drain history through final_event_seq before acknowledging
a successful close. RouteClose overtaking stream data is not permission to
silently discard it. Drain failure closes with an explicit incomplete-input fault.
After draining and owned release, the client echoes RouteClose with the same
final_event_seq on the control stream. AppliedAck alone is history progress,
not a route-close acknowledgement. Duplicate closes may repeat the matching
close echo without reopening the epoch or extending freshness.

The host resumes local injection after a release acknowledgement or the maximum
remote lease plus cleanup budget has elapsed since it stopped serving that
epoch. A stopped/crashed peer may require this fallback. Old traffic cannot
re-arm the receiver. Reconnect, service restart and role changes end in Local.
A recoverable epoch timeout on the same authenticated connection may reopen
Remote automatically, using a fresh epoch and Prepare/Commit. All recovery input
is discarded and physical holds quarantined until release; no old input is
replayed. The switch shortcut can cancel automatic recovery. Native/backend,
capture, framing and conflicting-history failures remain fatal to the session.

The source actor keeps native transition input in a bounded queue while opening
or closing a route. Opening history is journaled only after the Commit echo, at
the current source processing tick, preserving ordered transitions without
recreating their original wall-clock gaps. Opening must complete within 1,000 ms;
failure discards uncertain queued history with an explicit incomplete-input
fault. This fixed preparation bound grants no destination input authority and
duplicates cannot extend it. Held-input freshness still uses 250 ms; process
ownership/progress uses a separate 2,000 ms scheduling budget.
New known-local input during closing/recovery waits for local authority.
Repeated fault or busy-switch messages must not extend an existing recovery
deadline. Missing peer probes and over-age unacknowledged source history also
end a remote route; probe arrival is only source liveness, never native held
authority. Receiver-local probe age still governs that authority under delay.

Service-to-source detach confirmation has a separate 2,020 ms IPC bound. Only a
matching, confirmed acknowledgement succeeds. This does not extend old input
authority, waive the 20 ms native cleanup target, or permit another attachment
before the persistent source has completed Local recovery.

### Empty-route hiccup grace

An already committed route with no held keys/buttons in either reconciled
history or injected state can wait up to 2,000 ms from the last valid probe's
send time. During the interval after its ordinary 250 ms freshness deadline,
it buffers ordered input and injects nothing. Only a snapshot echoing a new,
still-valid probe can resume injection in that same epoch. Old echoes do not
extend grace. A held key/button still expires on the ordinary 250 ms deadline.

The source likewise allows 2,000 ms without a peer probe only while its held
state is empty. Gap, pending-history, queue and journal limits remain in force;
the grace is not a promise to retain arbitrary input backlog for two seconds.
A held-input/gap/pending timeout still closes its epoch, but the authenticated
connection stays open for a fresh remote epoch when the failure is recoverable.
Process supervision is separate: a native owner/challenge or service progress
may pause for up to two seconds. Normal private IPC allows one second. These
bounds do not authorize stale network input; they tolerate scheduling delay and
prevent a routine input timeout from killing healthy processes. A stalled
Windows injector's independent watchdog has the longer process-owner bound;
250 ms is a freshness check, not a hard OS-wide release guarantee.

## 11. Initial internal budgets

These are testable baseline protocol constants, not user-facing tuning features.
Changes require updated fault results and a specification revision.

| Budget | Current value |
| --- | --- |
| State heartbeat | 10 ms, plus immediate snapshots on held-state changes |
| Freshness probe interval | 20 ms |
| Route preparation/commit handshake | 1,000 ms from original opening |
| Maximum snapshot age / lease | 250 ms from local probe send time |
| Empty-route retention without injection | 2,000 ms from the last valid probe send time |
| Backend cleanup budget | 20 ms after a detected fault/lease expiration |
| Source detach acknowledgement over private IPC | 2,020 ms; no input authority renewal |
| Process ownership / native progress | 2,000 ms from original challenge issue |
| Normal private IPC / Windows native batch | 1,000 ms; no uncertain input retry |
| Guardian reply ready | 500 ms for input or owned controls, 750 ms for an empty poll with no owned controls |
| Guardian exact-child exit | 1,000 ms |
| Unresolved history gap | 500 ms from first evidence of the gap |
| Pending input age | 750 ms in the receiver since it first learned about the unresolved range |
| Recent records | Up to 32 complete records, further limited by datagram size |
| Application datagram cap | min(1000 bytes, negotiated payload maximum) |
| Logical snapshot cap | 16 KiB; at most 32 parts; at most 4 incomplete assemblies |
| Journal / pending map | At most 4096 records and 256 KiB each, whichever is reached first |
| Application ACK interval | At most 10 ms while making progress |

Receiver-local pending age is not proof of end-to-end event age. Freshness
checks and the catch-up barrier are required in addition. Service scheduling,
driver cleanup, and platform repeat timing must satisfy the acceptance gates;
these constants are not hard real-time guarantees on an unboundedly stalled OS.
Suspend/resume invalidates an active epoch before further injection; do not rely
on a particular platform monotonic clock advancing during system suspension.

### Measured scheduling and Wi-Fi margin

On 2026-11-10, held-state freshness changed from 80 to 250 ms, gap age
from 120 to 500 ms, and pending history age from 150 to 750 ms. Independent
5 GHz phone-path probes reached 114 ms; destination helper calls reached 67 ms.
The end-to-end budget includes capture IPC, source and destination scheduling,
and the network. Input is forwarded immediately; these are failure thresholds,
not playout delays. A stale hold may therefore persist longer before cleanup.
Original challenge times still bound authority: arrival of an old packet never
renews it. Empty-route and independent process-owner bounds are unchanged.


## 12. Worked traces

| Trace | Arrival order | Required result |
| --- | --- | --- |
| Early release | Down(A,1); snapshot(cut=2, empty); Up(A,1) | One down, one accelerated up; delayed up only advances history |
| Duplicate delivery | The same down/up arrives in stream and datagrams | One OS down/up pair |
| Unseen short tap | Snapshot(cut=2, empty); later records 1=down, 2=up | Do not skip the tap; batch once after history through 2 is complete |
| Same bitmap, new press | A/1 is held; snapshot shows A/3 after an unseen up/repress | Release A/1; inject A/3 only after the ordered records arrive |
| Overtaken dependent action | Shift/1 is injected; snapshot(cut=3) shows only A/2; record 2 arrives after Shift/1 was accelerated up | Do not inject A under the wrong modifier state or re-press Shift/1; fault explicitly |
| Delayed old release | A/1 already closed; A/3 is now held; duplicate up for A/1 | A/3 remains held |
| Old snapshot | History is through 8; snapshot covers cut=5 | No rollback of current input state |
| Reconnect | New session is Local; packets from the previous session arrive | No input injection or implicit switch |
| Frozen stream | Stream stalls; current snapshot/records arrive by datagram | Reconcile normally; a gap still requires ordered repair or an explicit fault |
| Delayed heartbeat train | Ever-higher snapshots echo an expired probe | No lease renewal; release and fault |

## 13. References

- [QUIC streams and ordering](https://www.rfc-editor.org/rfc/rfc9000.html#section-2)
- [QUIC DATAGRAM, congestion, and ACK semantics](https://www.rfc-editor.org/rfc/rfc9221.html#section-5)
- [Quinn unreliable datagram API](https://docs.rs/quinn/latest/quinn/struct.Connection.html#method.send_datagram)
- [Linux input state and dropped-event recovery](https://docs.kernel.org/input/event-codes.html)

## Optional audio enrollment and media

Desktop v2 and Android dev.13 peers negotiate `AUDIO_CAPABILITY` (bit 10). Peers that
do not echo it receive no audio messages. The client opens one low-priority
bidirectional stream (`YALISA01`); existing input, selector and clipboard streams
are Host-initiated, so their acceptance order is independent.
Its send priority is below input/selector control and above bulk clipboard,
preventing a large paste transfer from starving consent heartbeats.

This stream carries latest audio offers only: a user-session public certificate,
a listening port and send/receive consent for that exact authenticated input
peer. Certificate bytes are limited to 4 KiB; each offer frame is bounded to
20 KiB and local enrollment to 16 configured peers. Offers refresh once a second;
local consent expires after five seconds without the desktop controller. Stream
loss clears its attachment and retries independently without closing input TLS.
Network addresses come from the authenticated input link, not offer payloads.
Device names, IDs, private keys and arbitrary commands never cross this channel.

Media uses a separate mTLS endpoint and congestion window, pinned
to the certificates exchanged above. No media device opens before media mTLS,
role/format negotiation and bilateral consent. There is no implicit peer trust,
0-RTT or audio-derived input authority. Each direction opens its local source or
sink only if its local toggle and the remote matching toggle permit it.

Audio ALPN `yalis/audio/2` adds a 20-byte timing datagram every five seconds.
It contains the four-byte tag `YAT1`, the sender's eight-byte run ID, and two
four-byte mean delays in milliseconds (network byte order, all ones for an
inactive direction). Each side combines capture on the sender, half the audio
RTT, and playout on the receiver. Missing or stale peer samples produce no
estimate. Peers can negotiate `yalis/audio/1` for media without timing.

The normal app permits simultaneous trusted audio clients. Each independent
media owner uses its own profile lock and exact peer pin; Host profiles and
public media identities are per input-peer ID. Shared WASAPI playback mixes at
the selected local output. Each helper reuses the tested
48 kHz/10 ms Opus, bounded jitter queues and resampling engine. Parent lifetime
pipes and a profile lock prevent an orphan/duplicate media owner; Windows also
contains the gated helper in a kill-on-close job. Errors/retries stay in audio.
Input focus changes do not change an audio route; peer disconnection does.

Android advertises only the pinned input Host through this same optional stream.
Its output consent is per Host identity; receive consent stays false while
microphone injection is an explicit targeted-app prototype. The target UID is
chosen locally and never crosses the peer offer channel. The APK owns
the no-native-devices media build and a separate authenticated shell capture
owner. The input actor does not run codecs, capture, ADB or PCM I/O. Socket
closure/leases release shell capture; native PCM EOF and parent death retire
the media child. No audio authority permits input or arbitrary shell commands.


## Desktop clipboard file offers

Peers negotiate bit 15 and advertise file support in the UI capabilities. The
Host includes the file format in a clipboard read only when both endpoints
support it. The source resolves its own clipboard and sends a file offer with
the original path text and byte count. The focused destination can request the
path as text, choose a native save destination, or cancel. Only its authenticated
choice can authorize a file stream. The destination path stays local.

File bytes use the existing lower-priority clipboard stream in 16 KiB chunks,
with exact offsets and a 1 GiB per-file limit. The choice can remain open for
five minutes. A transfer expires after 20 seconds without progress. The receiver
commits a temporary sibling after the declared byte count and end frame arrive.
A successful save acknowledges completion without issuing a system paste.
