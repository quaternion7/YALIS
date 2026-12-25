# Multi-peer coordinator and capture bridge

The Host uses one capture owner and one authenticated connection per client.
The coordinator tracks peer availability, the device order and the current
input destination.

The v1 settings loader and `PeerEndpoint::bind` retain their existing behavior.
`HostWorker::new` keeps its pair/toggle path. New entry points are explicit:

- Host service: `MultiPeerHost::bind` / `run`, one `SourcePort`, one coordinator.
- Client: `ConnectionController::bind_coordinated_client` and
  `ClientSession::start_coordinated`, retaining the existing guarded worker.
- Windows owner: `CoordinatedNetwork` paired with exactly one
  `SessionProcess::configure_coordinated_host` helper. Poll requests/replies on
  the same private authenticated owner channel as the existing source.

`CoordinatedNetwork::start` begins paused. Configure one helper, wait for
`source_ready`, then enable the authorized connections through its handle.
Manual Connect enables all enabled peers; automatic startup must enable only
records whose saved per-peer/global automatic intent permits it. Neither binding
an endpoint nor opening the UI grants capture or remote injection authority.
`Configuration` and the normal device roster now select the service mode from
the explicitly saved schema. No hidden sidecar or startup migration exists.
The candidate Windows host uses the same retained helper cleanup/recovery owner;
Windows and Linux clients select the matching v2 client handshake.

Stop the network, continue pumping private source IPC until its drain finishes,
then stop/reap the helper using its genuine cleanup receipt. A fatal source-owner
fault closes every peer session before a replacement helper is configured. New
helper counters require fresh wire sessions; never reuse a live connection with
a reset source epoch counter. This adapter does not replace the installed
service's independent cleanup/recovery owner.

## Trust and prospective configuration

`MultiPeerSettings` is a separate schema-2 type with pure parse/encode/import
APIs. Application I/O is now provided by the separate `Configuration` adapter;
the registry/coordinator still perform no file I/O or automatic migration.
`from_legacy` preserves role, repeat, switch chord, startup/connect preferences,
peer endpoint and public certificate. The caller supplies the stable imported ID
and must reuse it across migration retries. No private identity is regenerated.

Host configuration contains client records and an explicit order with Host and
every peer exactly once. Client configuration still trusts at most one host and
has no local cycle list. Direct per-device bindings are absent.

- Peer IDs are nonzero 128-bit values, represented as 32 lowercase hex digits.
  They are independent of IP addresses, labels, public certificates and list order.
- Each record carries its exact certificate pin, expected role, endpoint, enabled
  state and auto-connect preference. The global startup/connect switches remain.
- Limits are 16 configured peers, 64 bytes per label, the existing per-certificate
  bound, and 256 KiB per encoded/parsed v2 document. Unknown fields, duplicate IDs
  or pins, invalid endpoints/roles and ambiguous cycle orders are rejected.
- `TrustRegistry::authenticate` consumes identity from a real authenticated QUIC
  `Link`; an arbitrary claimed ID or public certificate is insufficient. An
  outbound attempt also supplies the expected ID, preventing another known peer
  from being substituted. The role argument must come from validated application
  negotiation; it is not a certificate attribute. The versioned role/mode negotiation described below precedes admission.
- Admission rechecks current trust, so tokens from a revoked/changed trust
  snapshot cannot be reused. One current session per ID is allowed. Readiness
  is separate from authentication and does not grant input or steal focus.
- Revocation disables the record and closes only that session. Current records
  are available through `registry.peers()` for a future adapter to persist
  explicitly. Order is stored separately; map iteration never defines cycling.

`MultiHandle` separates manual per-peer connection intent from stored trust and
auto-connect preferences. Disconnect closes only that peer and gates subsequent
admission. The host listens; configured clients dial it. Rejoining clients stay
standby. TLS completion and worker setup are bounded independent tasks, so a slow
new connection cannot block capture progress or another client's connection.

## Normal application configuration and roster

The candidate UI has a **Multi-device mode** checkbox, off for every existing v1
configuration. All participants must enable it to use the v2 protocol. The device
list provides labels, public certificate pins, endpoints, enabled/auto-connect
preferences, the currently valid per-device Connect/Disconnect action, and saved
switch order including Host. IDs survive renaming, address edits and reordering.
Unavailable entries are skipped by the host's configured switch chord. Direct
per-device shortcut bindings remain deferred.

`Configuration::load` accepts schema 1 or 2 from the existing protected
`settings.toml`, without changing it. Only explicit Save upgrades it. Upgrade
retains the original v1 document in one `settings-v1.backup.toml`; saves are atomic,
text uses LF, Unix files use 0600 and Windows inherits its protected state
parent. Identity/private-key files are never regenerated. The UI refuses a
many-device or disabled-device downgrade through its pair conversion helper;
per-device automatic intent is not silently revived when returning to pair mode.

Full configuration saves require sharing to be disconnected and the old owner
to be drained. Old `Save { settings }` requests cannot truncate a multi-device
roster. The restricted local IPC accepts full configuration and per-device
connection actions, never arbitrary paths, input injection or process commands.
Its bounded packet size is now 512 KiB to accommodate sixteen certificate pins.

`ConnectionIntent` retains manual and automatic per-device intent separately
from persisted trust. Startup uses global AND per-device automatic settings;
manual Connect selects all enabled records. Disconnecting one device does not
turn off another or edit automatic/startup preferences. Native helper recovery
retains intent and begins with Host focus after genuine old-owner cleanup.
The normal Start service UI remains explicit and does not enable autostart.

Native source progress still gates connection adoption. UI status distinguishes
requested connection intent, linked standby and committed input focus. The tray
uses the focused device label; host sound transitions use stable destination IDs,
so A-to-B is audible and a rename does not invent a switch. The compact roster
fits the existing 480-pixel minimum window width. No debug/pilot window is added.

Before worker Hello, the host now checks the actual TLS identity against manual
intent and reserves its connection slot. Duplicate or manually disconnected
clients are rejected before they can repeatedly spawn/hotplug another native
input worker. Setup failure releases the reservation; final admission still
rechecks current trust, role, intent and generation. Loopback coverage proves
rejection before the worker handshake and unchanged active-peer focus.

This first normal multi-device slice provides shortcut switching. Device-targeted
edges and the clipboard picker remain unfinished: the v1 feature lane is not
advertised, its desktop agent pauses, and the UI labels that limitation. It cannot
send a blind old toggle or resume an old clipboard transfer in multi mode.
Multi-host connection-quality samples are not wired yet (the graph can show
No sample); client measurements retain the existing session path. These limits
apply to explicit multi-device mode; single-pair behavior remains unchanged.
Linux host capture and native Windows receiver acceptance retain their earlier
backend gates. This slice does not claim either was newly validated.

## Owner state and effects

```mermaid
stateDiagram-v2
    Stable --> Preparing: explicit target / cycle
    Preparing --> Retiring: capture barrier and target prepared
    Retiring --> Blocked: cleanup unconfirmed
    Blocked --> Preparing: retirement confirmed, target not prepared yet
    Blocked --> Committing: retirement confirmed, target prepared
    Retiring --> Preparing: retirement confirmed, target not prepared yet
    Retiring --> Committing: old retirement confirmed
    Committing --> Stable: matching commit acknowledgement
    Committing --> Retiring: superseded or failed commit
```

Matching positive evidence may unblock directly into commit when preparation is
still valid; it does not require a second retirement action.

`SelectionId`, `PeerSession`, `Preparation` and `Grant` are opaque, non-deserializable
local tokens. A random coordinator-run identity and monotonic counters prevent
old callbacks from another run/connection or superseded selection from matching.
No unbounded deduplication/retry log or persistent effect queue is needed.

| Effect | Adapter responsibility |
| --- | --- |
| CaptureBarrier | Reach a healthy raw capture point; hold the bounded ordered input queue |
| Prepare | Prepare the exact destination/session without granting injection authority |
| CancelPreparation | Abandon only that uncommitted preparation; late callbacks are harmless |
| Retire | Revoke this exact possible owner and obtain genuine cleanup evidence |
| Commit | Start a fresh native epoch for the prepared target; acknowledge only through the existing validated backend protocol |
| Resume | Unseal capture to the unchanged owner after a preparation was cancelled before revocation |
| FocusChanged | Publish stable focus only after the matching commit acknowledgement |
| CloseSession | Close only the named current/retired connection, without touching another peer |

Execute effects in order on one trusted owner. `authority()` includes a commit
that may already have taken effect and a revoked owner awaiting cleanup.
`focused()` supplies the only grant eligible for new input; during preparation,
retirement and commit it returns None. None means hold history, not route through
Host. Keep physical/native delivery suppressed across an A-to-B handoff even if
a reused per-peer worker temporarily enters its legacy Local phase.

This is policy eligibility, not physical key-to-screen progress. The adapter
still combines it with actual native actor phase/readiness for status and input
delivery, and binds wire session/route epochs to the exact grant.

The adapter, not an ordinary remote message, supplies `retirement_confirmed`
after the existing independent release/death/expiry guarantee is established for
that exact grant. A timeout, closed transport, or successful socket write alone
does not establish cleanup. `retirement_unconfirmed` keeps the possible owner
retained; later positive evidence can unblock the same transition.

Preparing a target does not replace the core's native freshness/deadline checks.
Existing same-connection short-lease recovery stays within the selected grant;
do not report a routine route lease hiccup as permanent backend unavailability.
Loss of an actual connection or backend readiness falls back toward Host while
still waiting for old-owner cleanup. Reconnecting later joins standby. If an
explicit newer handoff is already pending, losing the old connection may finish
that handoff after its cleanup proof instead of overwriting the newer intent.

F12 policy consumes one owner-numbered physical activation. Use the existing
repeat/modifier filter before calling it and keep activation numbers monotonic
across helper restarts. Rapid presses advance from requested focus. Retried or
older activations are discarded. A focused peer's selection request must name
its exact session and current selection revision; standby/stale requests cannot
override local intent.

Shutdown retires any possible owner and closes the bounded session set without
allocating another identity or granting Host automatically. On identity-counter
exhaustion, the adapter must call this shutdown path and retain cleanup ownership;
do not wrap counters or simply construct a new native owner.

Admission/trust errors reject only that attempted session; invalid/unavailable
selection errors leave active authority unchanged. The adapter must not propagate
those ordinary rejections into a service-wide abort. `CoordinatorError` exposes
the coordinator error classes, including fatal identity exhaustion, separately.

## Versioned connection and native handoff

`yalis/2` ALPN isolates this path from installed `yalis/1` peers. The first
bidirectional stream exchanges exactly eight bytes and EOF:
`59 4d 50 02 ROLE MODE 00 00`. ROLE is 0 Host / 1 Client; MODE is 0 Native /
1 ModelOnly. Opposite roles and the same backend mode are required. The next
bidirectional stream uses the existing Hello/control frames; input keeps its
ordered unidirectional lane, snapshots/probes/ACKs their datagrams. No new
reliable UDP protocol, input codec or clock synchronization is introduced.

The host has at most 16 enabled trusted peers and 16 concurrent five-second
setup tasks. A completed native-worker Hello establishes destination readiness,
not authority. On Commit permission, the single source actor runs the existing
core Prepare/Ready/Commit handshake, after the old grant is retired. Standby
workers receive no captured input. The v1 single-pair edge/clipboard capability
is deliberately not advertised on v2 until explicit device routing is available.

Physical F12 is filtered by the existing capture chord/repeat/quarantine code.
In coordinated mode it raises a monotonic activation counter and holds capture.
The helper reports cumulative activations through the private owner channel;
the coordinator advances from requested focus, skipping unavailable destinations.
Several presses drained together still count individually. A newer explicit
activation cancels only uncommitted pending capture and reports a cancellation
count; accepted remote history remains journaled and gets terminal releases.
No key identities or input contents enter coordinator status.

The private bridge carries ordered request cookies for Barrier, Retire, Activate
and Resume, tied to the native activation. Old requests cannot activate a newer
selection. An activation rejected before it could run supplies positive
no-authority evidence; the coordinator still retires its possible grant before
committing another. Completed/superseded waiters are removed; Resume allocates
no asynchronous waiter. Capture commands wait for a healthy fresh drain and
successful guarded-backend polling, not a transport timer or cached status.

A-to-B uses one source actor and never enables native Host mouse passthrough or
flushes pending input during its intermediate Local phase. New post-switch taps
and relative motion survive old-route Close. A delayed old Commit cannot flush
capture held for a newer selection. Route counters remain monotonic across
attachments/revisits. Short same-connection route recovery remains inside the
selected grant; full link loss retires it and recovers Host.

Per-peer control and input writers run independently. Full channels retain
ordered frames in bounded outboxes (256 KiB / 4096 frames per lane) and wake the
supervisor as capacity returns; an ordinary burst does not immediately drop a
peer. Exhaustion or a writer's two-second deadline affects that peer. Standby
frames cannot fill the native command lane. Only cumulative ACKs and newer
unsampled probes may supersede queued equivalents of the same wire epoch;
input/history and control barriers are never coalesced away.

Native source command backlog is bounded at 256, private completion waiters at
128. Existing two-second source-progress ownership, native cleanup and short
input-freshness deadlines remain independent. Idle manual disconnect clears the
old progress deadline; reconnect must earn fresh progress. Destination protocol/
backend failure retires that peer; failure of the physical capture backend ends
the coordinator and requires ordinary service-owned cleanup before replacement.
`MultiStatus` publishes changes only, including connected count, requested/focused
destination, explicit cancellation count and bounded terminal error.

## Validation and remaining gates

The P2 policy suite includes the 24-seed, 36,000-step callback/reconnect ownership
oracle and real TLS identity/admission checks. P3 adds:

- Real loopback QUIC links with two independent child model input workers and
  the same `HostWorker` / `CaptureState` bridge used by the native helper.
- Host -> A -> B -> Host, ordered taps/motion during preparation, held-key
  quarantine/terminal release, monotonic routes and no intermediate Host input.
- Standby loss, active loss, reconnect without focus stealing, cumulative rapid
  F12, manual disconnect/reconnect beyond the old owner deadline and shutdown.
- Missing fresh source progress closes links; queued traffic grants no new lease.
- Late old Commit, stale activation/no-authority proof, duplicate cookies,
  repeated cancellation waiter retention and full-writer ordered bursts.
- v1/v2 ALPN isolation, unknown TLS identities, role/model mismatch and Windows
  private configuration/command/reply round trips without native input.
