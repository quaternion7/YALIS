# Wire format version 1

All integers are unsigned canonical base-128 varints unless stated otherwise.
Overlong encodings, overflowing values, unknown tags, trailing bytes, and
truncated frames are errors. Signed i32 deltas use ZigZag encoding. No general
compressor or Rust serialization layout is used.

## Frame envelope

`"YLIS" | version:u16-be | tag:u8 | session:16 bytes | epoch:u64 | payload`

| Tag | Payload |
| --- | --- |
| 0 Hello | capabilities:u64; required bits 0-3: ordered records, snapshots, probes, route-phase acknowledgements |
| 1 Prepare | empty |
| 2 Ready | empty |
| 3 Commit | empty; host command, client acknowledgement after acceptance |
| 4 Close | final_event_seq:u64; client echoes only after final history and owned release |
| 5 Fault | code:u16; reserved for application fault mapping |
| 6 Records | count (maximum 32), then complete records |
| 7 SnapshotPart | state_seq, event_cut, source_tick, probe, index:u8, count:u8, total:u16, payload_length, payload bytes |
| 8 Probe | probe_id:u64 |
| 9 AppliedAck | history_seq:u64 |

The service connection Hello uses route epoch zero; remote routing starts at
one. Private worker supervision reuses route-zero Probe frames only inside
inherited IPC. They must never enter the QUIC datagram lane. Development-only
model operation sets Hello bit 63; native session setup rejects that marker.

The QUIC control stream carries control tags 0 through 5. The ordered input
stream carries tag 6. DATAGRAM carries tags 6 through 9. Stream framing adds a
four-byte big-endian length before each frame, checked before allocation.
Logical frames are at most 4096 bytes; datagrams also obey the negotiated
maximum and local 1000-byte cap. Snapshot parts are application fragmentation,
not IP fragmentation. Full snapshot payloads are at most 16 KiB and 32 parts.

## Records and physical identities

`event_seq | source_tick | change_tag:u8 | change_payload`

| Change tag | Payload |
| --- | --- |
| 0 Down | identity, press_id (must equal event_seq) |
| 1 Up | identity, press_id (nonzero and less than event_seq) |
| 2 Motion | x:i32-zigzag, y:i32-zigzag |
| 3 Wheel | horizontal:i32-zigzag, vertical:i32-zigzag |

Identity tag 0 is followed by nonzero HID page:u16 and usage:u16. Identity tag 1
is followed by nonzero mouse button:u16. Wheel units are 1/120 of a conventional
detent; native adapters must preserve fractional/high-resolution accumulation.
Source ticks use a source-local monotonic clock; no clock comparison authorizes
ordering or extends a receiver-local freshness deadline.

## Logical snapshot payload

The part envelope repeats all authority metadata. The assembled payload is:

1. A 32-byte bitmap for keyboard page 7, usages 1 through 255. Usage 0 is invalid.
2. One press_id per set bit, in ascending usage order.
3. Extension count and identity/press_id entries in strict identity order (keys
   ordered by page then usage, followed by buttons). Common bitmap usages cannot
   appear again as extensions. There is no 256-key support limit. At most 1024
   simultaneous held identities are accepted; exceeding a bound is an explicit
   fault, never silent truncation.
4. Recent record count (maximum 32), then the immutable contiguous tail ending
   exactly at event_cut, or an empty tail.

Only a complete validated payload can reach the reconciler. It merges the tail
before correcting held state. At most four incomplete assemblies are retained;
each is capped at 16 KiB and expires after 80 receiver-local milliseconds.
Exact codec vectors are frozen in `crates/yalis-wire/tests/codec.rs`.

Wire version 1 is a development protocol. Breaking byte or semantic changes
require a new version and explicit compatibility tests before deployment.
