# Encrypted multipath transport

This document describes the transport: how a device and a daemon
establish an end-to-end encrypted session, how that session survives packet
loss and path changes, and what the relay can and cannot see. The decisions
behind it are [ADR-009](decisions.md#adr-009-multipath-transport-with-a-path-agnostic-session-layer),
[ADR-010](decisions.md#adr-010-noise-e2e-between-device-and-daemon-the-relay-sees-metadata-only),
[ADR-031](decisions.md#adr-031-one-noise-ik-handshake-per-path-pinned-daemon-key-and-device-allowlist),
[ADR-032](decisions.md#adr-032-the-session-layer-owns-reliability-and-resume-not-the-socket),
[ADR-033](decisions.md#adr-033-wasm-owns-the-crypto-javascript-owns-sockets-and-timers),
[ADR-091](decisions.md#adr-091-a-lost-path-is-re-dialed-and-resumed-not-torn-down) and
[ADR-211](decisions.md#adr-211-bulk-frames-are-compressed-inside-the-noise-channel-and-relay-data-goes-binary).

## Goals

- **End-to-end confidentiality and integrity.** The daemon's host, a LAN
  observer and the rein-connect relay only see opaque packets and metadata.
- **Path independence.** A LAN socket, a Tailscale socket and a relay socket
  can all carry the same logical session. Switching paths does not drop,
  duplicate or reorder an application frame.
- **Fast failover.** Losing the active path moves the session to a warm
  standby and retransmits unacknowledged records: at once when its socket
  closes, and within the path's timeout when it goes silent (the tests assert
  under 2 s for a LAN path, including when the engine is driven only by its
  own deadlines).
- **Reconnect without an application gap.** The daemon keeps a detached
  session for a grace period (120 s) and the client re-dials and resumes it
  with an opaque token, so the protocol's `since_seq` replay is not needed for
  a transport-level failure, even after a phone spent a minute in the
  background.
- **One implementation, native and wasm.** The core is a synchronous state
  machine with an injected clock; native async code and the browser wrapper
  are thin adapters. TypeScript never sees key material.

## Components

| Crate | Responsibility |
| --- | --- |
| `rein-protocol` | `TransportStatus`, `TransportPathKind`, path/session state enums and the `Event::TransportStatus` variant. Generated TypeScript bindings live in `apps/ui/src/gen`. |
| `rein-transport` | Wire framing, Noise channels, session layer, client engine, daemon session registry, native client, relay connector trait. |
| `rein-transport-wasm` | `wasm-bindgen` facade over the same core for the browser. |
| `rein-daemon` | `/secure` WebSocket route, `SecureService`, socket adapter into the existing protocol loop. |
| `apps/ui` | `SecureTransport` (`src/lib/client/secure.ts`): WebSockets, timers, persisted identity/resume token. |

## Wire format

One WebSocket binary message carries exactly one packet. The header is clear
because the daemon must demultiplex a handshake before it has session keys,
and the relay routes by ids:

```text
offset  size  field
0       2     magic "HT"
2       1     version (1)
3       1     kind (1 handshake, 2 record, 3 reject)
4       16    session id (client-chosen, opaque to the relay)
20      ..    body
```

`Reject` carries one byte from `RejectReason` (`not paired`, `revoked`,
`bad handshake`, `unsupported version`, `session expired`, `resume positions
incompatible`, `busy`) and is sent in the clear. It never contains peer-controlled
text. A rejection is unauthenticated. An access refusal, including `revoked`,
hides the computer's saved threads and images in the app. The refusal itself
never deletes them (ADR-297). `session expired` (byte 5) is
the answer to a resume ticket the daemon no longer honours; it is sent only
after the handshake authenticated an allowed device, and an older client reads
it as a generic rejection. Byte 6 signals a position mismatch and is sent
only to engines that explicitly requested a continuing resume. Byte 7 means
`busy` when this device has no pending open slot that can be freed.
The client keeps its ticket and retries. Older engines treat it as a generic
path rejection and retry, starting a fresh session if the current ticket
was refused.
An older daemon may still answer `bad handshake` (byte 3) at that limit.

A record body is a Noise transport message. Its plaintext is:

```text
offset  size  field
0       1     version
1       1     kind (1 data, 2 control, 3 ack)
2       1     flags (bit 0 = binary application frame, bit 1 = compressed)
3       1     sender capabilities (bit 0 = inflates compressed frames)
4       8     message id (groups fragments of one application frame)
12      2     fragment index
14      1     last-fragment flag
15      1     reserved
16      8     per-direction sequence number
24      8     cumulative ack (highest contiguous sequence received)
32      4     ack bitmap for sequences below the cumulative ack
36      4     payload length
40      ..    payload, then zero padding to a 256-byte bucket
```

Application frames larger than one record are fragmented. A Noise message is
limited to 65 535 bytes, so `MAX_RECORD_PLAINTEXT` is 65 519 and
`MAX_FRAGMENT_BYTES` is 65 479. The daemon's default maximum application frame
is 512 KiB; larger frames are rejected rather than silently truncated.
A thread's replay (`get_thread`) on such a session therefore comes in pages of at
most 256 KiB of events; a client that asks with `skip_summaries` gets the
transcript without `thread_upserted` events, which cost nothing against a page,
so a long thread needs far fewer round trips (ADR-101).

When a terminal opens or catches up after falling behind, the daemon sends the
screen and recent scrollback. A paired client that asks for `snapshot_parts`
gets a large snapshot in binary pieces and applies them together. The attach
reply marks these with `snapshot_follows` and gives the sequence in `start_seq`.
The old screen stays visible until the new history arrives. When two views
attach to the same terminal together, the daemon queues all the pieces for
the first view before handling the second request. If the connection ends
partway through, the viewer asks for the history again before showing
the exit message. An older client gets the whole history when it attaches, and
only the newest lines that fit one frame when it catches up. Local WebSocket
viewers keep the full snapshot. Output after a quiet moment goes out at once.
While output keeps coming, the daemon groups small reads for up to 2 ms or 64 KiB before
assigning an output sequence. Each viewer receives the exit message after its
final output, even when it had to wait for credit (ADR-192).

Padding to 256-byte buckets hides exact prompt and chunk sizes from the relay.
It is not a defence against traffic analysis over time.

### Compressed bulk frames (ADR-211)

A thread page, the thread list and a replayed event are JSON full of repeated
keys and ids. Every record a current client engine sends sets capability bit 0
("I inflate compressed frames"); an older daemon ignores the byte. The daemon
reads the bit from the record that opens each path (the `Open`, or the proof
record after a one-round-trip handshake) and sets it for the session as the
path attaches. While it is set, a frame the daemon itself composed in bulk
(`get_thread` and `list_threads` replies, and each event a `subscribe`
replays) is deflated (raw deflate, level 1) before the session layer
fragments and seals it, when it is at least 8 KiB and shrinks by at least an
eighth. Every fragment of such a frame carries flag bit 1; the receiving
session layer reassembles the frame, inflates it, and delivers it exactly as
it was sent. Each frame is compressed on its own, with no dictionary shared
between frames. Live events (token deltas, tool updates, terminal output) and
every other reply are never compressed. Compression happens inside the Noise
channel: the relay still sees only ciphertext, now smaller. See the threat
model below for what that costs.

An engine that does not inflate never receives a compressed record, even when
it takes over a session with compressed frames on their way (a rolled-back
app restoring a saved ticket):

- A takeover by a different engine resets the window and drops queued output,
  as any takeover does.
- A resume that keeps the window (a 2.7 resume over two round trips) by an
  engine that does not inflate is refused as `session expired` when an
  unacknowledged record from its receive position on is compressed, and the
  session ends. The client starts a fresh session and asks again. A resume
  past every compressed record is accepted.
- A frame compressed earlier but still in the daemon's queue when such an
  engine attaches is inflated again before it enters the window.

The daemon never inflates anything a client sends: a compressed record from
a client is a protocol error.

Inflating is bounded. A compressed frame that would reassemble past the
512 KiB frame limit is refused before its buffer grows, and inflating stops
at that limit too. The receive window counts bytes as they arrived, so when a
sequence gap closes over many compressed frames, one drain hands the
application at most 4 MiB of decoded frames plus one frame; the rest stays
queued (still counted against the window) and the engine asks for a tick at
once to deliver the next drain.

A long thread's first page (258 KiB of transcript JSON from a synthetic
corpus, not a recorded thread) now costs the relay 73 KB instead of 373 KB,
and a direct socket 73 KB instead of 279 KB, in two Noise packets instead of
six (`cargo test -p rein-transport --test wire_size -- --ignored
--nocapture`). The time to first render that test prints is a transfer model
built from the measured deflate and inflate times, not a measurement over a
real relay.

## Handshake and identity

The pattern is chosen **per device**, not per daemon:

- `Noise_IK_25519_ChaChaPoly_BLAKE2s` for an already-allowlisted device;
- `Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s` only for a device with no allowlist
  entry that proves possession of the one-time pairing PSK.

Arming a one-time PSK therefore never changes how an already-paired device
connects. The initiator **always opens with plain `IK`**; only when the daemon
answers `NotPaired`, and only if a PSK is configured, does it restart that
path's handshake once with `IKpsk2` on the same socket. A device that was
admitted but lost its ticket (the socket dropped first) therefore reconnects
plainly instead of retrying a consumed secret forever.

On message 1 the daemon reads a plain `IK` responder first; the initiator's
static key is authenticated without touching any allowlist or secret state.
Only when that responder cannot use the message — an unknown key rejected as
`NotPaired`, or an `IKpsk2` message the plain protocol name cannot decrypt —
does the daemon replay the same message 1 through a PSK responder.

`IKpsk2` mixes the PSK only into the responder's message 2, so message 1 proves
nothing about the secret. A device admitted this way is **provisional**: the
daemon does not consume the secret, allowlist the key or run the pairing hook
at message 1 or at handshake completion. Possession is proven by the first
transport record (`Open`) decrypting under the PSK-derived keys. Only then does
the daemon consume the secret, record the device and allowlist it, before any
`Welcome` or resume ticket is sent. A record that does not decrypt is answered
with `NotPaired` and nothing is touched, so a wrong secret neither pairs the
key nor burns the real one. The policy is re-read after the handshake, so a
revoke that lands mid-handshake is honoured. A client that holds a resume
ticket is already paired and never sends a PSK.

Follow-up rules for the first record:

- A PSK-authorised device that sends a resume token in its `Open` is refused
  with `NotPaired` before pairing, because a legitimate client never combines
  the two. The key is not allowlisted and the secret stays armed.
- Any failure to decrypt the first record is answered with the same
  `NotPaired` reject, whether the key is allowed or not, so a failed `Open`
  does not reveal which keys are on the allowlist.
- A device that is already allowlisted and presents the correct secret is
  admitted as usual but does **not** consume it: only a new device pairs
  through the secret, and paired devices leave it armed (the round-5 rule).
- The initial handshake through `Welcome` is bounded by
  `SecureOptions::handshake_timeout` (default 10 s, with a 20 s floor on
  relay links to match the browser's slow-link budget). The `IKpsk2` restart
  after a `NotPaired` reject has its own `restart_timeout` (default 5 s).
  Once an allowed device has been sent a one-round-trip relay `Welcome`,
  the daemon waits up to 30 s by default for the final proof. This covers
  a reply queued behind other sessions. The daemon still checks that proof
  and rechecks authorization before attaching the path.

The device has two static keys:

- **X25519**, used as the Noise static key and as its identity in the
  daemon's allowlist;
- **Ed25519**, persisted alongside it as the signing identity for future
  device events and pairing proofs.

`IK` is two messages. The client initiates with the daemon's pinned X25519
public key; the daemon completes and both sides verify the handshake hash.
Because the daemon key is pinned from the pairing payload, an active
man-in-the-middle cannot substitute its own key. With a PSK, `IKpsk2` also
authenticates the client, which is what lets the daemon add a new device to
the allowlist on first pairing.

For already-paired plain `IK` connections (never `IKpsk2`), new peers fold
`Control::Open` and `Control::Welcome` into the `IK` message 1 and message 2
payloads (`b"RO"` / `b"RW"` tags, [ADR-178](decisions.md#adr-178-one-rtt-plain-ik-openwelcome-upgrade-handshake-piggyback-pipelined-bootstrap-and-non-blocking-daemon-startup))
so session establishment completes in one handshake RTT. Because plain `IK`
message 1 is replayable, both 1-RTT resume and 1-RTT new sessions defer session
mutation, registration, and creating the application handle until the
initiator's first encrypted transport record decrypts under the new ephemeral
keys (on an idle connect or resume, the client sends a bare `Ack` in the same
flight); a continuing engine keeps sequence positions monotonic and
never rewinds counters or clears the outbound window, and resumed sockets wrap
their first replay flush in `BoundedWrites`. Native WebSocket dials carry the
hex-encoded message 1 packet in the `x-rein-handshake` HTTP upgrade header, and
browser/WASM WebSocket dials carry it in `/secure?hs=<hex>` while still sending
the byte-identical binary frame on `onopen` (a supporting daemon echoes
`x-rein-handshake: 1` on `101 Switching Protocols`, emits message 2
immediately, and drops at most one byte-identical leading binary duplicate on
`?hs=`; a 2.7.0 daemon ignores both the header and query parameter and reads the
binary frame normally).

The prologue is `rein-transport/1 || session_id`, binding each Noise channel
to one logical session. A channel from another session cannot be replayed onto
this one even if keys were somehow shared.

### Cleartext sockets are safe here, including on mobile

The Noise layer, not the socket, is the security boundary. A `ws://` candidate
carries Noise transport messages, the daemon key is pinned from the pairing
payload and the prologue binds the channel to the session, so an on-path
observer learns only packet sizes and timing, and an active impostor fails the
handshake. TLS on `wss://` adds defence in depth for the relay path but is not
required for the direct and Tailscale candidates; the daemon has no TLS
listener to offer them.

That is why the mobile shells ship OS policies that permit plaintext to the
hosts those candidates use. Android's release network security config allows
cleartext in its base config because `<domain-config>` cannot express IP ranges;
iOS sets `NSAllowsLocalNetworking` for unqualified names and `.local`, and lists
`.local`/`ts.net` as ATS exception domains for MagicDNS. ATS matches DNS names,
not address ranges, so private and CGNAT IP literals cannot be excepted with
CIDR keys; whether iOS 17 admits those raw `ws://` candidates is unverified
because the iOS app is built only in macOS CI and never run there. This is an
accepted limitation: a phone that cannot reach an IP candidate falls back to the
relay, and the "relay and Tailscale at the same time" path disappears for it;
see [docs/mobile.md](mobile.md#cleartext-candidates-on-mobile).

### Pairing

A pairing payload is a URI:

```text
rein://pair?e=<host:port>&d=<daemon x25519 public, hex>&p=<one-time psk, hex>&l=<label>
```

The PSK is single-use and is consumed atomically at the moment the daemon
authorises the device (`SecureService::consume_psk`), so two handshakes racing on
one QR pair one device and the loser is rejected. After the first successful
handshake the device keeps the pinned daemon key and drops the PSK; the daemon
allowlists the device key and rotates the payload. A stale or photographed payload fails the handshake
instead of granting access.

### Allowlist and revocation

`PairingPolicy` holds allowed device X25519 keys, an optional PSK, and an
explicit revocation list. The daemon answers `revoked` (byte 2) when a
person removed the device and no other grant remains. It remembers the last
128 such keys in the encrypted registry across restarts. A new registration,
even a pending one, clears the marker. While a one-time secret is armed,
`not paired` (byte 1) lets a removed device try a new pairing with that secret.
The daemon's own key does not rotate (ADR-010).

An expired link, sign-out, missing snapshot entry or unconfirmed pairing
also gets `not paired`. This is the fallback whenever the reason is uncertain,
including older removals or recovery from a sidecar that records only denied
keys. Neither refusal grants access. Older daemons could send `revoked` for
temporary loss of access too.

The reason is a hint, not a proof: `Reject` is sent before the channel is encrypted, so anyone on the path
can fake it. The app hides what it keeps of that computer and deletes nothing for it
(`keptDataAccess`, ADR-297).

### Rekey and replay

Each path rekeys after a configurable message or byte budget (`RekeyLimits`,
default 1 048 576 messages or 128 MiB, whichever comes first). Rekeying uses
Noise's handshake rekey and never restarts the session sequence space.

The session layer rejects records whose sequence is older than the receive
window and tracks the 32-bit ack bitmap for out-of-order delivery.
Duplicate ciphertext is **not** replayed: Noise nonces are strict, so a
retransmission is always freshly sealed under the next nonce, with the same
session sequence and message id. The receiver deduplicates by session
sequence, never by ciphertext.

## Session layer

Reliability is owned by the session, not by a socket:

- Each direction has a monotonically increasing 64-bit sequence.
- A cumulative ack covers consecutive records received so far. The 32-bit
  bitmap reports later records held beyond the first gap.
- Unacknowledged records stay in a bounded retransmit buffer (1024 records /
  16 MiB by default). Acks are coalesced for 40 ms, or piggybacked on the next
  data record.
- Incoming data is reassembled by message id and fragment index. Duplicate
  fragments are discarded.
- Backpressure rejects new frames instead of growing without bound.

Each path starts with an encrypted Open, carried inside Noise message 1
or sent after the handshake for older peers and pairing.

```text
Open { token: Option<[u8; 32]>, recv_next: u64, send_next: u64, mode: Legacy | Fresh(id) | Continuing(id) }
```

A ticketless Open starts a session. Concurrent paths from one engine share a
reserved ticket. Only the first proof creates the application handle.

At the per-device limit, the daemon answers a new reservation request with
the two-round-trip handshake. The encrypted `Open` proves the channel is live
before it can displace the oldest unproved ticketless reservation. Repeating
a first packet alone cannot displace a connecting device. A reservation with
a ticket or a proven channel keeps its place. If every place is protected,
the daemon answers `busy`.

A fresh engine restoring a saved ticket gets a rotated ticket and both
sequences start at 1. On proof the daemon detaches old paths and clears their windows. The app
uses its journal cursor for history. A continuing engine keeps its ticket and
windows. Its receive cursor must be within the retained range and its send
cursor must reach the daemon's receive position. The daemon answers
`Welcome { token, recv_next, send_next }`.

A 2.7.0 client omits the mode and reads its positions after the daemon
answers the handshake. The daemon records the positions just before that
answer. A client behind that mark, or presenting an identified engine's
ticket without an engine id, receives `SessionExpired` and starts a separate
session. A delayed path can still join its own session without rewinding it.
If both positions are 1 and the session advanced during the handshake, the
daemon closes just that path. It does the same for a ticketless path that
lost the race to open a session. A rejection would drop every path on 2.7.0.
Before any data or acknowledgements arrive, a restart and a sibling path
are indistinguishable and both can attach.

Because the token travels inside the Noise-encrypted `Open` record, a relay
cannot steal or replay it. The session id is visible in the clear, but it is
meaningless without the Noise keys.

## Multipath policy

The client engine owns path choice. The daemon does not choose a path; it
tracks every attached path and sends outbound frames on the most recently
attached one (the path the client just proved alive).

Candidates are ranked `direct < tailscale < relay`, then by smoothed RTT.
Every candidate is probed in parallel:

1. Open a socket and run a fresh Noise handshake.
2. On success, mark the path `Ready` and ping it once to learn its RTT.
3. The best ready path becomes `Active`; all others stay warm standbys.

Pings are spent only where they buy something (ADR-127). The active path is
pinged only once it has carried no authenticated packet for a third of its
timeout (500 ms for a LAN path, 1 s for Tailscale, about 1.3 s for the relay);
any data or acknowledgement proves it alive, so a busy session pings it only
to refresh its RTT every 3 s. A standby is pinged every 3 s
(`standby_probe_interval_ms`), under the 5 s idle cut of
daemons before ADR-293, and is failed when a ping goes unanswered for its timeout.
Once promoted, a standby's silence is counted from the promotion, and one that has been quiet
for longer than an active path may be is pinged at once and must answer like a wake probe
(within 1.5 s, or its own timeout if shorter), so a standby that died between its slow pings is
found out in about the time a 250 ms ping cadence used to take. Before this,
every ready path was pinged every 250 ms: 480 pings a minute for an idle phone
with a LAN path and a relay standby, against about 140 now.

`TransportEngine::next_deadline(now)` (wasm `next_deadline`) returns when
`tick` next has work: a ping, a retransmit, a coalesced ack, a re-dial, a
timeout or the end of the resume grace. A caller reads it after each call and
sleeps until it instead of ticking on a fixed timer; the native client does,
with `ClientConfig::tick` (25 ms) only as the shortest gap between ticks.

Rules:

- **Failover is immediate.** If the active path fails, the next ready path is
  promoted and every unacknowledged record is retransmitted once on it.
  A standby joining or leaving does not force a replay on the same path.
- **Switch-back is hysteretic.** A better-ranked path must beat the current
  path's smoothed RTT by `switch_margin_ms` (40 ms default) for
  `switch_confirmations` probes (2) before it is promoted. A 2 ms wobble
  cannot flap the path.
- **Health pings are authenticated control records.** A path that carries no
  authenticated packet for its kind's timeout is declared failed, which also
  removes half-open sockets: direct 1.5 s (`path_timeout_ms`, also the floor
  for the others), Tailscale 3 s, relay 4 s, so a relay over cellular can
  stall for a few seconds without losing the session. In the app a poor relay
  link gets longer (ADR-293). An active relay counts authenticated packets
  as progress even when the Pong is queued behind a download. Once a
  pending probe is a full timeout old, new data lets the next probe go out.
  A socket that closes
  fails its path at once whatever the timeout. A handshake in flight, and a
  re-dial waiting for its socket, normally have a 10 s establish timeout.
  The native driver allows at least 20 s for relay establishment.
- **Lost paths are re-dialed.** Once the session is established, a failed path
  is re-dialed (`Effect::Redial`: the caller replaces that path's socket and the
  new channel resumes the session with its ticket). The backoff is half-jittered
  from 250 ms to 5 s while no path is usable, and up to 30 s for a failed
  standby while another path carries the session. A packet error that fails
  a path without scheduling a retry makes the next driver tick due immediately.
  While the relay carries a session, the browser also bounds closed LAN and
  Tailscale retries in real time, starting at 2 s and doubling up to 30 s.
  A retry already opening its socket keeps its turn. Once the socket opens,
  the standby has 10 s of real time to finish the handshake while the relay
  is active. This keeps faster paths reachable even when a transfer slows
  the engine clock. With no usable path the session is `degraded`. Frames queue, the browser transport
  stays open and `ReinClient` keeps its session. Only when no path came back
  within the resume grace (120 s from the last authenticated packet) does the
  engine report `offline`. Before the first `Welcome` the caller normally
  owns the retry. If the last socket closes after a ticketed `Open` without
  an answer, the engine retries that path once with the saved ticket.
- **Wake check.** `redial_now` (wasm `redial_now`, `SecureTransport.redialNow()`,
  native `Client::redial_now`) probes every live path, which must then answer
  within 1.5 s, and re-dials every failed path without waiting for its
  backoff. Call it on wake, app foreground or a network change.
- **Whichever answers first after a wake carries the session** (ADR-113).
  While the active path still owes an answer to its wake probe, any other
  path of the same or a better kind that has answered (its own probe, or its
  `Welcome` after joining since the wake) takes over at once, instead of
  waiting for the 1.5 s deadline. A relay standby never takes a LAN session
  this way. Unacknowledged frames move with the session and the daemon drops
  any copy the old socket delivers late, so nothing is sent twice.
- **A path is usable only after its `Welcome`.** A re-dialed path whose Noise
  handshake finished stays `probing` until the daemon's authenticated
  `Welcome`, so an unconfirmed resume never looks online or takes traffic.
- **Accepted frames are never dropped.** Frames beyond the retransmit window
  wait in an overflow queue (1024 frames / 8 MiB, `max_queued_*`) and enter
  the window in order as acknowledgements free it; a send beyond that is
  refused with backpressure.
- **The client keeps its ticket on `busy`.** An established session retries
  that path with backoff. Before
  the first Welcome, if every path failed, the next attempt can present the
  saved ticket again. A losing ticketless dial, an already replaced ticket
  or a position mismatch overtaken by local progress only fails that path.
  For other refusals of the current state, `revoked` and `unsupported version`
  keep their words and the rest close with `session expired`. An older daemon
  drops the socket after reading the stale `Open`. One close preserves
  the ticket. Losing several paths with outstanding `Open` requests still
  counts only once. Before the first Welcome the engine retries one of
  those paths once, even if a path that never sent its Open fails last.
  Expiry requires a second silent close on a ticketed
  `Open` sent after the first close. Neither a relay restart nor a close
  while another path carries the session counts. On expiry the browser
  transport starts a fresh session in place without backoff if it had
  not opened yet. Otherwise it closes with the
  `sessionExpired` kind, which the client reconnects on at once (a second
  expiry within 5 s of the last is treated as a loop and backs off).
- **A restarting relay.** A relay socket closed with 1012 (`relay_restarting`)
  is re-dialed after 0–3 s of jitter (`on_path_restarting`), not the backoff;
  the status detail is `relay_restarting` only when no path is active. See the browser client section
  for what the app shows.
- **Paths can join and leave a running session** (`add_path`, `remove_path`),
  so the session follows the machine's advertised addresses.
- **The relay is a standby, not on-demand.** Keeping it warm costs one idle
  connection and removes a multi-second provisioning delay at the exact
  moment the direct path died (ADR-009).

The client emits a `TransportStatus` snapshot whenever path state changes:

```json
{
  "type": "transport_status",
  "session_id": "00112233445566778899aabbccddeeff",
  "state": "online",
  "active": { "kind": "direct", "endpoint": "192.168.1.20:47800", "state": "active", "rtt_ms": 3, "encrypted": true },
  "candidates": [ "..." ],
  "switched": true,
  "detail": "failover",
  "updated_at": "2026-11-12T23:00:00Z"
}
```

Like filesystem hints and search batches, `transport_status` is **transient**:
it reuses the current durable sequence number and must not advance the client's
resume cursor.

## Daemon integration

`/secure` is always registered. It answers `404` when no secure service is
configured, so an unconfigured daemon fails closed rather than silently
serving plaintext. The listener wraps each accepted socket in a `SecureSocket`
that implements the same `Sink<Message>` / `Stream<Item = Result<Message, _>>`
interface as the plaintext WebSocket. Both use the same application protocol.

Configuration:

| Variable | Meaning |
| --- | --- |
| `REIN_SECURE=1` | Accepted for compatibility; every daemon now runs the Noise service. |
| `REIN_PAIRING_PSK=<64 hex chars>` | Enable one-time `IKpsk2` pairing with this PSK. `reind` reads it once at startup and removes it (and `H4RN_PAIRING_PSK`) from its environment, so no agent, terminal or dev server inherits it (ADR-231). |
| `REIN_TAILSCALE=auto\|off` | Detect Tailscale and bind/advertise the tailnet address (default `auto`). |
| `REIN_NETWORK_ACCESS=on\|off` | Persist and apply the direct network listener at startup (`--network-access`). |
| `REIN_NETWORK_PORT=<port>` | Dedicated wildcard port for the network listener (default `47810`). |

The daemon's identity is persisted as `transport-identity` in its data
directory. Requests to rein-connect are signed with a separate key,
`connect-identity`, first copied from `transport-identity` so an existing
sign-in keeps working. If connect revokes the daemon's device, `reind login`
(or the desktop app's sign-in of this computer) replaces only that key; the
Noise key paired clients have pinned stays the same. Switching the computer to
another account on the same rein-connect replaces it too, because there the old
key belongs to the old account (ADR-096).

A non-loopback bind rejects plaintext `/ws` with `403`; loopback keeps `/ws`
for local development and the desktop sidecar. An explicit
`DaemonBuilder::with_secure(...)` overrides the environment path.

`/secure` is always registered, and every daemon runs the Noise service so the
UI can enable network access later without a restart. Until network access is
on it is reachable on loopback only, and an unpaired device still fails the
handshake (fail closed); nothing is ever served in plaintext.

Detached sessions are kept for `SecureOptions::resume_grace` (120 s, never less
than four path timeouts) so a client that re-dials after a pause, or fails over
from LAN to relay, can resume the same sequence space. The grace runs from the
session's last authenticated record, and a health probe counts, so a device that
was idle for longer than the grace can still resume as soon as its path
detaches. Memory stays bounded: a detached session holds at most its retransmit
buffer (1024 records / 16 MiB), and one
device keeps at most `max_detached_per_device` (4) detached sessions, the oldest
reclaimed first. Frames the application sends while the window is full wait
in an overflow of 1024 frames / 8 MiB (`max_overflow_*`) and enter the window
in order as acknowledgements free it, so a busy session keeps its grace; only
past that cap is it closed. File and attachment downloads use the separate
admission rule below. Every write on a path is bounded by twice the
path timeout. An evicted session's application loop is told to stop. A
resume with an unknown or wrong token is answered with the `session expired`
reject and the client starts a fresh session.

Each attached path keeps its own round-trip estimate and send position
(ADR-293). On direct paths the daemon retransmits after the measured
round trip plus four deviations, from 250 ms to 60 s. The first timeout
is 1 s. The wait doubles on retries and resets on cumulative progress.
An acknowledgement of replayed data cannot become a new latency sample.
An incoming acknowledgement never cancels one owed in the other direction.

The relay path starts with 64 KiB ahead of the client's cumulative
acknowledgement. Two machines sharing a socket can each send one full
record in about 16 seconds total at 64 kbit/s before framing and latency.
The record count stays capped at 192 as the byte budget grows. This covers replies, events and
resume replays as well as downloads. Each record counts for at least
512 bytes to allow for framing and padding. Prompt bulk delivery can add
64 KiB at a time, up to 512 KiB. Small replies give the daemon a baseline
round trip. The daemon estimates throughput from bulk delivery time above
that baseline and aims for a round trip of data plus one fragment.
It halves the budget if delivery is slower than expected by more than
half the baseline or 250 ms, whichever is greater. A sample over two
seconds, a gap or a path change resets it to 64 KiB. After 30 seconds
without progress the limit falls to at most 128 KiB, then to 64 KiB
after a minute.

On an ordered relay a timeout sends a small Ping asking for the browser's
receive position. The initial wait uses the path estimate clamped to
500 ms through 5 s. Unanswered probes double it up to 10 s. The daemon
also sends a Ping after a repair or when a batch brings the total sent
since the last probe or cumulative progress to 48 records or 32 KiB.
The browser immediately sends its receive position in the Pong even
while its upload clock is paused. Only an echo of one of the last eight
outstanding probes on the active relay can advance this window.
A selective acknowledgement or a matching Pong showing a gap triggers
repair of the oldest missing record. The repair invalidates earlier probes
so a delayed Pong cannot trigger another copy. A Pong cannot switch
the session to a standby path.

This repair applies to gaps in session sequence numbers on a working
path. If a relay drops an already sealed packet, the next packet on that
ordered Noise stream fails authentication. The client replaces the path
and resumes at the authenticated receive position, sealing outstanding
records again on the new path.

The larger application queue stays on the daemon. Two such windows leave
room for framing in the default 4 MiB and 1024-frame relay queue. Slower
peers and relays configured with smaller queues can still drop packets.
These limits apply per daemon. Machine discovery does not advertise the
send window, so an older daemon sharing the socket can still fill the queue
and delay other machines. Update each daemon for the full benefit.

The daemon closes a path that has carried no authenticated packet for
`SecureOptions::path_timeout` (15 s in the shipped daemon, with a floor of
35 s for the relay idle check to accommodate the shared-socket watchdog).
A health probe is an authenticated control record, so a session with no
application traffic keeps its path open
for as long as the client keeps probing (at most every 3 s on a standby).
Each path task sleeps until its next retransmit, coalesced ack or idle cut
instead of waking every 25 ms (`SecureOptions::tick` is now only the shortest
gap between two timer wake-ups).

### Download backpressure (ADR-256 and ADR-287)

The daemon can read a 50 MiB workspace file faster than a phone can acknowledge
it. A bounded queue ahead of the socket alone cannot protect a paired session.
The secure socket accepts a write as soon as it queues a command, while the
session retains those bytes until the peer acknowledges them.

For a paired download the daemon writes the metadata first, then waits for the
session to admit each binary chunk before taking another from the queue. The
budget is shared by workspace files and attachments on every path of the same
session. Each chunk fits in one record including its binary header. After
admission, all unacknowledged traffic must fit within 768 KiB and 256 records.
On a relay, admission allows up to 16 KiB beyond the current send budget
so a full fragment can take its place behind a steady stream of small
events. The extra room stays in the daemon queue. A fragment still waits
for earlier records to be acknowledged before it can cross the wire.
Download chunks wait outside the overflow queue, leaving capacity for replies,
Stop and live traffic. One piece can wait for admission while another sits in
the queue. Readers then wait for space. High latency can reduce throughput.

When a fresh engine rotates the ticket, the transport records how many input
frames it already delivered. The daemon counts the same frames before routing
pings. This keeps a delayed hello from binding old requests to the replacement.
The previous readers, queued announcements and chunks expire together.
Request replies also carry the original engine binding through the writer,
including errors and work completed in a background task. A replacement
can reuse a request id without accepting a late result from its predecessor.
The paired writer confirms the reply before device screens, tab previews,
terminal viewers or preview tunnels start sending data. The first request
processed for the new engine retires the old viewers, tunnels, filesystem
watches and searches. It also releases the previous desktop's browser host
registration and pending calls. Terminal processes and tabs hosted by the
daemon stay open. The new client registers its own watches and browser host.
After a recognized 2.7.0 restart, the old session can still serve another
window on an attached path. It expires when its last path leaves, without
waiting for the resume grace. The rule for incompatible compressed data
still applies (ADR-211).

The client associates download replies with the connection that received them.
If the connection closes before the reader subscribes, a reused stream number
cannot supply bytes to the old reader. A close during subscription also prevents
that handshake from publishing a ready notification. If the journal changed or
the daemon skipped a replay gap, the client carries the reload requirement to
the next ready notification, even across another disconnect. When the
subscribe request for a resume times out, the client requests a fresh snapshot
at ready because the eventual reply may report skipped history. It still holds
incoming events until the daemon supplies the replay boundary.

If live output overflows its own queue, the writer closes the connection.
Its advisory carries no journal position, so the client resumes from the last
event it received. On shutdown the writer releases its queues before allowing
up to 15 seconds for the close.

A path change can continue the stream in the same session. After a session
ends the app fails a partial workspace download because reopening the path
could mix different file versions. Content-addressed originals can continue
from a byte offset. The client keeps its 1 MiB ranges for older daemons and
to bound the bytes still coming after it cancels a request. The daemon publishes
regenerated thumbnails by replacing the file after PNG encoding completes. A
reader with an open handle keeps the previous image.

### Following only the threads on a device (ADR-114)

Every connection used to receive every thread's events, so a phone showing one thread decoded
every token of every other thread through the relay. A daemon whose `hello` reports
`thread_watch` accepts `watch_threads { thread_ids }`: from then on, that connection gets
`message_delta`, `tool_call`, `item_completed` and `plan` only for the named threads. Everything
else still reaches it for every thread: summaries, turn starts and ends, approvals, limits, errors,
guest requests and subagents, which the list, alerts and panels read.

On a file-backed journal the daemon reserves a SQLite reader before it takes the append
lock for a subscription. It reads the committed head under that lock, then replays from SQL
outside the lock. Other threads can keep appending while a subscription waits for a reader.

With `resume_boot_ids` in the hello, store the issuing `daemon_boot_id` alongside every saved
cursor. Include that id as `since_boot_id` in `Subscribe` with `since_seq` and `accepts_snapshot: true`.
A backup can keep the journal id but replace later events (ADR-324). On `snapshot_required`,
discard cached thread lists, logs and sequence floors for that journal and load the visible tail
first. The daemon keeps the most recent 128 closed runs and every run closed within 30 days.
A cursor from a run it no longer knows needs a snapshot too. A client that sends a divergent
boot cursor without accepting snapshots gets `conflict`.

The app's first subscribe goes out with the hello, before it knows whether the daemon reads
`since_boot_id`, so that one never carries it (ADR-325). When the hello names the run that issued the
cursor, the answer stands. When it names another run and `resume_boot_ids`, what the first one
replayed is dropped unread and a second subscribe names the old run. An ordinary restart then costs one
more round trip, and still replays only the gap. `watch_damaged_threads` goes in a subscribe of its
own after the handshake, from the client's cursor. A live-edge subscribe there would raise the
connection's cursor past events that the daemon has not forwarded yet.

The client names exactly the threads whose logs it holds in memory. Every subscribe carries that
set as `thread_ids`, so the replay of a gap is filtered like the live stream: the replay leaves
out other threads' transcript detail, and the `snapshot_required` check counts only the rows the
connection receives. The count reads at most 50,000 journal rows; a longer gap still asks for a
reload. Later changes go out as `watch_threads`, before the `get_thread` that loads a new log; the
daemon applies a connection's requests in order, so nothing written after the read is missed.

A left-out live event still moves the connection's cursor: the daemon sends a `watermark { seq }`
frame in its place, at most once every 250 ms counted from the last one it sent, and the client
resumes from the highest sequence an event or a watermark carried. Only the last fraction of a
second can trail, and the filtered resume replays that. A thread this device just started is read
once more after it is named, because its first tokens may have been left out, and any thread
opened later is read from scratch with `get_thread`. An older daemon is never sent the set, and an
older client that sends none gets every thread's events, replay included.

On a warm resume (the subscribe replayed the gap onto the daemon's own list already on screen),
the client keeps its thread list instead of reading every summary again; the replay carried every
change. A cold start, a skipped gap (`snapshot_required`), another computer, or a daemon that
restarted since the list was read (`hello.daemon_boot_id` changed; a restart re-reads a thread's
branch and worktree without journaling them) still reads it.

Open threads follow the same idea (ADR-297). A log whose whole gap the subscribe replayed folds the
replay before the handshake is announced and stays live: nothing is read again, in front or on a
computer in the background. That needs every one of these to be certain: the same journal and daemon
run, a resume from this client's own cursor, a thread named by the subscribe, a thread the daemon had
already confirmed it followed before the drop, and a log that was live. A log that fails the filter's
part of that stops at its own cursor before the replay is folded, so an event after a hole never hides
it, and is read from there. Every other log is read again as before.

## Remote access glue

`reind` owns the host side of remote access. Connect supplies identity,
pairing and a relay; it never terminates Noise.

### Network access and direct pairing

By default the daemon listens only on loopback, so another device reaches it
through the connect relay (internet plus a signed-in session). Network access is
the offline alternative, and the daemon owns the setting:

```sh
reind serve --network-access on     # or Settings → Remote → Network access
reind pair --direct                 # a QR a phone on the same LAN can scan
```

The setting persists as `<data_dir>/network-access.json`
(`{ "enabled": bool }`, default `false`). `--network-access on|off` and
`REIN_NETWORK_ACCESS` are one-shot startup overrides; an override is written
through so a headless `reind serve` and the desktop UI read the same value.
`--network-port`/`REIN_NETWORK_PORT` picks the port (default `47810`).

The desktop SSH tunnel checks readiness with `GET /healthz?probe=1`. The daemon
returns its status and version without visiting thread records. Plain `/healthz`
still includes diagnostics. Its optional `restart_idle` flag also accounts for work that
outlives a turn, such as a background agent. An older daemon ignores the query and the
probe accepts its full answer.

Enabling binds a **dedicated wildcard listener** (`0.0.0.0:47810`, plus
`[::]:47810` when the host has working IPv6) without restarting and without
touching the loopback listener. That listener serves a restricted router:
`GET /healthz`, `/secure` and `/secure-mcp`. Plaintext `/ws` is not routed
there, so a LAN peer cannot open an unencrypted session even with the local
access token, and the bearer-token `/mcp` hub is not exposed either. Disabling
closes the listener (existing remote sessions on it are dropped) and closes any
open direct pairing. A port that cannot be bound is reported in
`NetworkAccess.error`: the daemon keeps serving on loopback and the relay, and
enabling again retries the bind.

Address discovery enumerates the host's interfaces rather than asking the
routing table for a source address, so an isolated LAN with no default route
still yields dialable candidates. Non-loopback, non-link-local IPv4 and IPv6
addresses are included, tailnet interfaces are kept, and obvious container or
bridge interfaces (`docker*`, `veth*`, `br-*`, `virbr*`, `cni*`, `podman*`,
`lxc*`, `vmnet*`) are skipped. The `8.8.8.8` route probe survives only to
**order** the list (the routing table's preferred address first).
`advertised_addresses` publishes these candidates on the network port, and only
while network access is on; the relay entry is unchanged.

The wire contract is `GetNetworkAccess` and `SetNetworkAccess { enabled }`
(both answer `NetworkAccess { enabled, listening, port, addresses, error }`),
plus `CreateDirectPairing { scopes, label }` (answers `DirectPairingOffer { uri,
expires_at, addresses, scopes }`) and `CancelDirectPairing`. Reading the state
needs `view`; changing it or opening a pairing window needs `admin`. Creating an
offer writes `direct-pairing.json`, arms the scopes and the one-time secret
in-process, and replaces any pairing already open: the CLI and the UI take
turns rather than arming two secrets, and a newer file replaces an earlier one
the watcher applied. An operator `REIN_PAIRING_PSK` still takes precedence over
a file. `reind pair --direct` refuses with a hint when network access is off.

The client tries these candidates in order and falls back to the relay, which is
always advertised while the daemon is signed in.

### Login and credentials

```sh
reind login --connect https://connect.example.com [--provider orbitid] [--name HOST]
reind serve
reind logout
```

`login` runs the OIDC device authorization grant, prints the verification URL
and user code, and polls until the user approves it. The daemon registers as
`kind=daemon` with its X25519 and Ed25519 public keys, so the same transport
identity also proves possession on every connect API call (DPoP-style
`rein-dpop-v1` signature over method, path, timestamp and nonce). Credentials
are stored in the OS keychain when one is available. On headless Linux and WSL
the daemon falls back to `<data_dir>/connect-credentials.json`, sealed with
ChaCha20-Poly1305 and a sibling `<path>.key` file with mode `0600`. `logout`
revokes the refresh token, forgets the local session, and leaves the transport
identity in place.

rein-connect replaces the refresh token on every refresh. The daemon runs each
refresh (the request and saving the new pair) as a task of its own that holds
the one-refresh-at-a-time lock, so a caller that stops waiting (a check with a
shorter timeout, the daemon stopping) cannot drop the new token after
rein-connect has already spent the old one. A stopping daemon waits up to 2 s
(`SHUTDOWN_REFRESH_WAIT`) for a refresh in flight, alongside the rest of its
teardown, so the stop still fits the desktop shell's 3.5 s quit budget; the HTTP
client's 20 s timeout bounds the refresh itself.

Every proof carries a timestamp rein-connect accepts only within 60 s of its own
clock; a stale one is refused as `proof_stale`, with a hint that says how far
off the device's clock is ("This device's clock is 600 s behind the relay's"). The daemon reads rein-connect's time from the `Date` header of every
answer. When it differs by 10 s or more (a WSL clock after the Windows host
slept, a dual-boot PC keeping local time), proofs, the relay socket's included,
are signed with rein-connect's time, and a 401 that taught the daemon a new
offset is sent once more at once. The offset is logged when it changes.

`login` also publishes the machine's hosts (including WSL distributions) and
its address candidates immediately; `serve` republishes them on every start.

### Signing in from the desktop app (ADR-096)

The desktop app signs in its own computer when it signs in, so nobody has to
run `reind login`. Over the loopback `/ws` only (any remote session is refused,
whatever its scopes) it sends `StartConnectSignIn { connect_url, provider,
machine_name?, expected_user_id?, replace }`. The daemon starts the same device
grant as `login` and answers `ConnectSignIn { started { grant_id, user_code,
... } }`, or `already_signed_in`, or `signed_in_elsewhere { connect_url,
conflict }` when it holds a session on another relay or account and `replace`
is false. It polls the grant in the background with the CLI's loop; the app
approves the grant with its own session through `POST /v1/auth/device/approve`,
and the daemon saves the session exactly as `login` does. One sign-in runs at a
time (`CancelConnectSignIn` stops it), and `GetRelayStatus` reports its progress
in `sign_in { state, error }`. Signing the app out leaves the computer signed in.
The approval also records the app's device as running on that computer
(`host_machine_id`, ADR-100), so device lists show one computer, and removing
the computer removes the app's credential with it.

### Devices of one account (ADR-097)

rein-connect links every signed-in phone, desktop app and browser of an account
to every computer of that account whose daemon names `account_links` in its
relay hello, with `view`, `approve`, `terminal` and `files` (never `admin`).
The relay keeps that answer per machine and sends no account links, and no
`account_trusted`, to a daemon that has not given it. The daemon learns the
links from its snapshots, which mark them `account_trusted`, and admits those
keys at once: there is no code comparison. A pairing claimed with a QR or typed
code is never marked, so the host still shows its code card; a key the account
had vouched for goes back to waiting for the host when the relay lists it as a
pairing.

Every change to a machine's devices (a claim, a revocation, an account link
added or dropped, a lapse time that moved) reaches its daemon the same way: the
relay takes the machine's lock, reads the whole list in one statement after the
change committed, and queues it on the socket's ordered control lane (a
revocation's `DeviceRevoked` first). A list read earlier can therefore never
arrive after a newer change. Each account link carries `link_expires_at`, the
latest expiry of its device's sessions, refreshed when they change; the daemon
refuses the device after it (with 60 s of clock skew to spare) and a timer ends
its sessions then. When the computer's own rein-connect session changes
(another account, a sign-out, a refusal), the daemon drops every connect grant
at that moment and ignores lists from the old session's socket. A key that loses
one of two grants (a LAN pairing and an account link) keeps its sessions while
the other still allows everything they could do. The client uses the daemon key
rein-connect publishes for a computer marked `account_trusted` in
`/v1/machines`, pins it, and follows a new one the account publishes. For these
devices the account and the relay are the trust root: whoever controls either
can add a device or substitute a computer's key. A record without the flag (an
older relay) still goes through the code comparison below, and direct
LAN/Tailscale pairing (`reind pair --direct`) never involves rein-connect.

### Relay connector

While signed in, `serve` keeps one authenticated WebSocket to
`<connect>/relay`. Authentication is in the query string (`access_token`,
`proof`, `timestamp`, `nonce`) because browser WebSocket clients cannot set
headers; the proof is single-use. The daemon converts the connect `http(s)`
base URL to `ws(s)` itself.

The relay speaks JSON `RelayFrame { conn_id, kind, payload }` with base64
payloads; the transport speaks binary `HR` packets. The daemon's `/relay` URL
also carries `binary=1`: a current relay then sends it every `data` frame as
one binary message (`[kind = 1][conn_id length][conn_id][payload]`), and once
the first one arrives the daemon sends its own `data` frames that way too.
Control frames stay JSON, and an older relay ignores the parameter and keeps
JSON for everything (ADR-211). Only a client that reads binary messages asks:
the daemon's relay link builds its URL with
`ConnectClient::binary_relay_websocket_url`, and `relay_websocket_url` stays
JSON-only for every other caller. The relay charges a binary socket's queue
budget each data frame's binary size (`payload + conn_id + 2` bytes), not its
base64 JSON size. An `open` starts a
`serve_secure_link` task for that `conn_id`, `data` is pushed into its inbound
queue, and the task's packets become `data` frames. The daemon pings every
15 s (a WebSocket ping and the relay's JSON ping); a socket that delivers no
frame at all for 30 s is treated as dead and redialled, and a dial gives up
after 10 s. Reconnects back off from 1 s to 30 s with half jitter, starting
over after a connection that lasted 30 s; a close with code 1012 (the relay
restarting), or a 503 `relay_restarting` answer to the upgrade, reconnects
within 0–5 s without counting as a failure; another one before the link is
stable again (a relay still starting) counts as a failure and backs off, and a
failed token refresh is never retried sooner than 5 s (ADR-127). A relay error only ends the
session it names when it says the session is over
(`peer_offline`, `session_not_found` and the like); `relay_backpressure` and
unknown codes leave it running. A full session queue drops the packet to
avoid stalling the socket. The affected path recovers through session resume. Logical
sessions stay resumable in `SecureService` while the relay is away (ADR-090).

The relay waits up to 10 s for a previous socket to release the computer's
presence lock. After registration, the credential recheck has a separate
10 s deadline including its retry. On timeout the relay closes the unchecked
socket and releases the lock so another connection can take over.

Those connector timers run on the monotonic clock, which stops while a laptop sleeps
(Linux and macOS), so after a wake they act as though no time passed. Every
2 s the connector compares how far the wall clock moved with how far the
monotonic clock did. More than 5 s apart means the computer slept: it pings the
relay at once, and if no frame at all arrives within 3 s it redials without a
backoff. A relay that answers keeps its socket, so an NTP correction costs one
ping. A backoff wait in progress when the computer slept is cut short the same
way (ADR-204).

For shared MCP tools, a signed-in, approved daemon asks for
`GET /v1/machines?peers=true`. The answer pairs the account's eligible machines,
host switches and addresses with their daemon keys in one read. An older relay
returns its usual machine list, so the daemon also asks `/v1/me` for the keys.
Older daemons can still make both requests as before. A discovery response
and any retries to save its peer keys belong to the sign-in that requested
them. Changing accounts invalidates both. A peer handshake has one
deadline, 10 s for direct paths or 20 s when the relay is a candidate. After a
valid grants snapshot, even an empty one, the next reconnect waits 250–500 ms.
Repeated failures double that range up to 15–30 s.

The connector follows the stored session, so `reind login` after `serve`
started brings it up within 5 s (at once when the daemon saved the session
itself, for the desktop app) and `reind logout` takes it down. While it idles
signed out it says so once in the log, and it logs when a session appears and
when the computer first becomes reachable. The socket,
and the phone alerts waiting for it, belong to that one session: another
account, a sign-out or this computer's own revocation drops them, and a dial
that finishes after the session changed is never used. A 401 on the
upgrade refreshes the token and dials once more; connect refusing the refresh
(`invalid_grant`, a revoked device) stops the loop until the computer signs in
again. `GetRelayStatus` reports the link (`connected` since when,
`connecting` with the next try and a reason code, `not_signed_in`,
`signed_out`), shown in Settings → Remote.

A relay pairing (a snapshot entry, or `DevicePaired` from relays before
ADR-097) registers the device's Noise key as pending and persists it; it is
not on the allowlist until the host confirms the SAS with `ConfirmPairing`.
`DeviceRevoked` removes the key and drops every matching live session, which
sends a transport `Close` control so the client learns immediately rather than
waiting for a probe timeout.

### Guest HTTP over the relay

A guest has no Noise key, so a guest link cannot use the device session. Connect
serves the fixed guest page from its own origin and only forwards JSON and
allowed media: daemon HTML never runs there. Each exchange is a `GuestHttp`
frame naming the method, path, public prefix and headers; a body larger than one
frame arrives in `GuestHttpChunk` frames of at most 512 KB, and a large answer
comes back the same way. Connect registers one waiter per request, bound to the
selected daemon's device id, so an answer from any other device is ignored.

The daemon answers in-process through the guest surface, after checking the
token from the request headers and before buffering a chunked upload. The token
in the path is the only credential; Connect cannot mint access because only the
daemon knows the hash. Connect does not store the path or body, but it does see
them while forwarding, just as it sees any plaintext that is not a Noise
session. It rebuilds the response headers it passes on, including the binding
cookie's path, and refuses an exchange over the guest limit before it reaches
the shared socket. Tracing names `/guest/{token}/...` templates, never the raw
URI.


### Pairing

```sh
reind pair              # connect pairing: QR plus rein://pair URL
reind pair --direct     # LAN/tailnet-only pairing
```

The connect flow creates a pairing on the relay and renders the returned
`rein://pair?...` URL as a terminal QR (Unicode half blocks, no external
image). The claimed device is announced over the relay as **pending**: its key
is recorded, but it holds no scopes and is not on the transport allowlist until
the host confirms it in Settings → Devices (see below).

A connect pairing grants **scopes** and has a **short code** (ADR-042):

```sh
reind pair --scope approve --scope terminal   # view is always granted
```

The scopes are `view`, `approve` (start/reply/approve/control runs and the forge
write actions), `terminal`, `files` (browse, read and edit) and `admin`
(configuration: MCP, skills, proxy, forge accounts, policy). With no `--scope`
the device gets all of them, and a device can only grant scopes it holds itself
on that computer (ADR-289). The relay records them on the
device-machine link, signs them into the device's access token (`scp`), and
sends them to the daemon in its device lists. The daemon
checks every request with `ClientRequest::required_scope()` and answers
`forbidden` ("this device was paired without the `approve` permission") when the
device lacks it; re-pairing replaces the scopes. Local sessions are unrestricted.

The daemon enforces scopes from a persisted **device registry**
(`<data_dir>/devices.json`): key, role, scopes and provenance. A key with no
entry is denied, identity is always the handshake's key (a relay-claimed device id
is ignored), and a relay snapshot on reconnect removes connect-paired devices it
no longer lists and ends their sessions, and a pending device stays pending
through every snapshot until the host decides. `reind pair --direct --scope …`
writes the scopes into `direct-pairing.json`; the device that pairs holds
exactly those (no `--scope`: all of them). Network access must be on
first, because the QR carries the network listener's address. Binary PTY input
needs `Hello`, `terminal`, and a viewer this connection attached.

The short code is 8 Crockford base32 characters (40 bits), shown as `ABCD-EFGH`,
single use, expiring with the QR. A phone without a camera claims it with
`POST /v1/pairings/claim-code` (typed case, hyphens and `I/L/O` confusions are
normalised). A typed code carries no daemon key, so the relay supplies it, and
a malicious relay could substitute its own. The phone therefore shows a **short
authentication string** (12 digits, computed in Rust by `short_auth_string` over
both static keys and exported to the UI as `pairing_sas`) and pins nothing until
the person confirms it equals the one the host shows in Settings → Devices (the
daemon computes it from the key connect gave it and its own, and serves it via
`PairingConfirmations`). A mismatch revokes the device.

The host-side confirmation is an admission gate, not just advice: a relay-
provisioned key is pending until the host sends `ConfirmPairing { device_id,
confirm, confirmation_id }` (`admin`). The opaque ID names the device and the key
behind the displayed digits. A changed key returns `conflict` and requires a
fresh comparison. Older apps can approve only the key last listed on that
connection and can reject without listing. An older daemon names no ID and would admit whichever key the
device has by then, so the app offers only the rejection there. Confirming adds the key to the
allowlist. Rejecting removes and revokes it. The relay therefore cannot swap in a device key and use the
granted scopes before a person compares the codes. This applies to QR pairings
too: the QR pins the daemon key for the phone, but the host still learns the
device key from the relay. Pending entries do not expire while undecided.

The phone uses the same comparison screen on both paths. A QR pairing derives the
SAS from the daemon key *pinned by the QR* (not the key connect echoes back), and
a typed code from the key connect supplied. After "They match", the phone pins
the key, reconnects and shows a waiting state until the host approves it; a
timeout explains what to do on the host and never reports the pairing as
complete. Nothing is activated before that.

Startup is fail-closed for connect-managed entries. A client or peer host loaded
from `devices.json` is unverified for this run: it is absent from the transport
allowlist and holds no effective scopes until the first authoritative connect
snapshot (clients) or peer report (hosts) reconciles it. Direct-provenance
pairings load admitted, because they do not depend on connect. Trade-off: a
connect-paired phone cannot use a direct or tailnet path until the daemon has
reached connect once in this run; a device revoked while connect was unreachable
therefore cannot be re-admitted by a restart. A consumed direct-pairing hook that
fails to delete its file now refuses the pairing (`not paired`) and keeps the
PSK closed.

A relay snapshot verifies the whole client list in memory. An unchanged list
needs no disk write, even just after a restart. A changed list needs one
registry replacement. If the write fails, new access waits for a successful
retry and removed access stays revoked. A failed local confirmation stays
pending and the UI reports the error. The encrypted `devices.revoked` sidecar
records removals, including which grant was removed from a key paired both
directly and through Connect. The daemon applies it before admitting anyone
on restart. A registry replacement acknowledges the sidecar revision before
deleting it. Every later save retains that revision, even with no devices
left. Each new sidecar advances its timestamp by at least one millisecond
even when the clock moves backwards. A copy of the same file cannot undo
a later pairing. Older daemons can still read all live grants, but a
rewrite by one that lacks the revision field loses the marker. Without a marker the daemon applies all removals.

If the daemon cannot read the sidecar or its revision predates the one the
registry already applied, it blocks device access and pairing (ADR-303).
Settings → Remote on that computer shows the path and the IDs of direct
pairings to check. Fix permissions or restore the sidecar and its matching
`devices.revoked.key` from a copy made **after the last device removal**.
A failed registry write can leave a removal only in the sidecar. Rein cannot
detect every older backup. Restoring it or deleting just the sidecar can
silently restore access.

Keep the computer isolated from remote clients throughout recovery. Without
a current copy, stop reind and move `devices.json`, `devices.revoked` and
any `devices.unread.json` aside together with their matching `.key` files.
Restart reind and pair trusted devices again. After any restore, review
Settings → Remote and remove unwanted devices before reconnecting the computer.

If both writes fail,
the device stays blocked in memory. Rein warns the owner and retries every
minute, even while signed out. Free disk space before restarting the daemon.

`--direct` skips connect: the CLI writes `<data_dir>/direct-pairing.json`
(mode `0600`) with a fresh PSK, expiry and address candidates. The running
daemon watches that file, installs the PSK (which also opens PSK pairing on the
transport), and the payload carries the endpoint plus the daemon's X25519 key;
the first successful `IKpsk2` handshake consumes the PSK and allowlists the
device. The consumed hook deletes the matching file before the device is
authorised, so a restart cannot re-arm it; an expired file is deleted too. The
watcher clears only the secret it installed: an operator's `REIN_PAIRING_PSK`
is never replaced or cleared by a direct file, and a direct file that would
replace another live secret is logged and left for the operator.

### Address advertisement

The daemon publishes, in order: an explicit `--extra-bind` address, the
primary LAN IPv4 address, the Tailscale IPv4 address when `tailscale` is
`auto` and the node is up, and finally `relay:<connect base URL>`. Tailscale is
detected with `tailscale status --json` and falls back to `tailscale ip -4`;
detection failures mean "off" and never block startup. A proxy's TUN fake-IP
address (`198.18.0.0/15`, and `fdfe:dcba:9876::/48` for IPv6, used by Clash,
Surge, sing-box and mihomo) is never advertised: nothing else can reach it,
and the routing table would otherwise put it first. When Tailscale is up,
the secure listener also binds the tailnet address, so a client can keep a
direct tailnet path warm next to the relay.

### Remote-action audit

Remote actions that change local state — `thread.created`, `terminal.opened`
and `file.written` — append one JSON line to
`<data_dir>/remote-audit.jsonl` with the path (`secure` or `relay`), the
connect device id when known, the authenticated Noise key, the action and
metadata. Metadata only: never prompts, terminal bytes or file contents. When
the relay is reachable the same record is mirrored best-effort with
`POST /v1/audit`; a failure never blocks or rolls back the action, and the
local file is always the first write.

## Browser client

A daemon whose `hello` reports `ping` answers `ClientRequest::Ping` from the
connection's reader, ahead of the request it is running; every other request
still runs one at a time in the order it arrived (ADR-204). The app's liveness
probe and its latency figure use `ping` with such a daemon, so a slow forge
call or search no longer makes a live link look dead. With an older daemon the
probe asks `list_hosts`, which waits its turn, and the paragraph below applies.

A daemon's `hello` carries its clock (`daemon_now`). The client keeps the
offset from its own clock, nearest zero within the hello's round trip, and
compares that daemon's timestamps on it (a thread's age, the queued-turn
window that decides whether Snooze is offered). A live `turn_started` stamped
later than the offset allows raises it: a WSL or VM clock that caught up
after its host slept is corrected without a new hello. Replayed events never
move it. A daemon that omits `daemon_now` leaves the client on its own clock.
The liveness probe (`ping`) carries no time; it answers `Ack`, which older
clients expect.

A `list_threads` answer names the journal head the daemon read before the
summaries (`head_seq`). The app folds any events that arrived before the
answer, then keeps each row it holds from an event above that head instead of
the list's copy, keeps rows the list leaves out when they are that new (a
thread started during the read), and keeps the existing object for every row
whose values did not change. A reload that changed nothing leaves the thread
map as it was, so nothing redraws.

A request cut off by a dropped connection is asked again on the next socket,
while its deadline lasts, when a second copy cannot do anything the first did
not (ADR-210): reads, a thread start with its `start_id`, and a reply with its
`client_message_id`. A daemon whose `hello` reports `idempotent_actions` also
gets the thread actions (pin and unpin, settle and unsettle, `set_thread_tab`,
rename, and the model, effort, fast, auto-settle and continue-after-restart
settings), a Stop that names the turn the person saw (`interrupt.turn_id`) and
an approval answer wrapped in `once` with an action id. It runs each id once:
a later copy gets the first copy's answer and changes nothing, so a resend
never undoes a change another device made in between. It answers a Stop for a
turn that no longer runs with `Ack` and stops nothing, and remembers the last
256 approval answers it took, so the same answer again is `Ack`. A permission
mode change is never resent. An older daemon gets these bare and never twice.
An action still running is never forgotten, however many others finish
meanwhile. The daemon keeps these ids in memory only, so the app never resends
a `once` action to a daemon whose `hello.daemon_boot_id` changed since the copy
was written: that outcome stays unknown.
When no answer comes back at all, even because the reconnect never finished,
the app does not call it a failure: a thread action says it may not have
reached the computer, a bulk action says how many may not have changed apart
from the ones refused, and an approval card says the answer may not have been
sent and stays answerable until the replayed `approval_resolved` clears it.

A slow daemon request can delay the app's liveness check. Before replacing the session the
client checks the last packet the encryption engine accepted on the active path. While it is
within that path's timeout the client waits up to a minute from the last application frame,
or two minutes with ongoing bulk traffic, without adding more probes to the daemon's queue.
After that it retries the path and replaces
an unresponsive session. Relay presence messages and rejected packets do not count.

A failing client listener leaves the other listeners and the reconnect timer running. If the
app cannot apply an event, it keeps the rest of the batch and requests a fresh thread, or a
fresh list for an event without a thread. In the background, unopened threads share one list
refresh per batch. Open logs are read again when their computer comes to the front. Repeated
failures for the same thread trigger at most one repair per minute.

`apps/ui/src/gen/transport-wasm` is built with `scripts/wasm.sh build` and
verified by `scripts/wasm.sh check`, which CI runs: it rebuilds with the pinned
`wasm-bindgen` CLI and a path-remapped release build (no machine paths in the
artifact) and fails on any byte difference from the committed files.

The `wasm-bindgen` CLI must match the `wasm-bindgen` crate in `Cargo.lock`
(for example `cargo install wasm-bindgen-cli --version 0.2.130 --locked`).
`crates/rein-transport-wasm/Cargo.toml` also enables `getrandom` 0.2's `js`
feature for `wasm32-unknown-unknown`, which a transitive `rand_core` needs
alongside the getrandom 0.3 backend cfg in `.cargo/config.toml`.

`SecureTransport` (`apps/ui/src/lib/client/secure.ts`) implements the existing
`Transport` interface. It owns:

- one `WebSocket` per candidate path;
- a 50 ms tick that drives probes, retransmits and selection;
- the platform secret store for the identity (generated by wasm), the pinned
  daemon key, and the session id/resume token.

It owns **no** cryptography. Pairing URIs are parsed, identities generated,
handshakes run and frames sealed inside wasm. The PSK is removed from the
secret store after the first successful handshake, and the one-time pairing URI
is consumed. Credentials go through `apps/ui/src/lib/platform/secrets.ts`: the
Android Keystore / iOS Keychain on mobile, the OS keychain on desktop, and
AES-GCM envelopes in IndexedDB under a non-extractable `CryptoKey` on the web.
`localStorage` and `sessionStorage` never hold a secret, and `?token=` /
`?pair=` are stripped from the address bar on boot (ADR-041).

Open the UI with `?pair=<rein://pair?...>`, or with `?secure=1` after a daemon
has already been pinned. A `?pair=` only offers the computer: any page can link
there with a pairing for its own daemon, so the page opens Add a computer with
the same card as a tapped link and stores nothing until you choose **Connect**
(ADR-230). A value that is not a whole direct pairing link makes no card and
the page says why. `?relay=<host:port>` adds a standby relay path.

**`?daemon=` and `?token=`** (the plaintext loopback bootstrap) are read from the address bar only
by the desktop and phone shells, which write their own start-up URL (ADR-220). A browser tab that
runs this UI (`vite dev`, `vite preview`, a self-hosted copy) takes both off the address bar and
saves neither: any page can link there with its own daemon. It dials the daemon you said yes to,
or the default `ws://127.0.0.1:47800/ws` with the saved token. A link that changes nothing is
simply dropped; any other opens Add a computer with a card that names the daemon's full address
and warns about plain `ws://` off this computer, and only **Connect** saves it (ADR-230). When the
tab uses a direct pairing or a rein-connect computer instead, the card names it, and **Connect**
forgets the pairing and puts the daemon in front. Your saved token is never sent to a different
daemon and stays saved for the default one. A link with a parameter twice, or an address with a
user name, password or fragment, is refused.

**The hosted web app** (ADR-098) is this client served by a relay at `/app/`. It signs in only to
that relay, has no loopback daemon, and reaches computers only through rein-connect: the relay
path, plus `wss://` direct paths a computer advertises (its policy allows no `ws:`, loopback
included, so it refuses a direct pairing link that offers a `ws://` address, whether it is
pasted, opened or passed as `?pair=`, and never stores one). A `?pair=` goes through the same
decoder as a pasted link before it is offered, and is stored only on **Connect** (ADR-230). It has no plaintext `?daemon=` mode: `?token=` and
`?daemon=` are dropped unread, and it never touches the daemon token. The website's demo at
`/demo/` shares its origin but runs in a CSP sandbox on an opaque origin, so it can't
reach the app's identity, pinned keys or sessions; the app's storage is also namespaced by its
base path, which keeps ordinary settings from colliding. The relay serves it under a strict CSP:
`connect-src 'self' wss:` and `script-src 'self' 'wasm-unsafe-eval'`.

When the relay path is used, the browser opens an authenticated
`/relay` WebSocket whose URL is minted by connect (single-use proof in the
query string) and adds `binary=1` to it. It wraps outgoing binary packets in
`RelayFrame` JSON until the relay has sent it a binary `data` frame, and in
the binary form (`[1][conn_id length][conn_id][packet]`) from then on; it
reads both forms. A relay that predates this sends JSON and never binary, so
the browser keeps JSON with it. The relay writes each socket in the form that
socket asked for, so a session between a current and an older peer works in
both directions (ADR-211). The relay still cannot read the packets.

Direct and Tailscale sockets open at once; the relay never holds them up.
Every relay socket gets a URL minted when it is dialed, and every relay path,
including a re-dial, its own `conn_id`. Minting refreshes an access token that expires within
60 s; a mint that fails says why (`signed_out` only when rein-connect answers
`invalid_grant` or `invalid_token`, otherwise `network`) and fails only the
relay path, which is re-dialed later. The minted URL is only dialed; the path's
status label stays `relay`, so the token never reaches the status bar. A relay
error `peer_offline`, `daemon_offline` or `daemon_missing` for the path's
`conn_id` fails the relay path at once. When an older relay omits the id on
a shared socket, a refusal applies only if exactly one open is pending and
no earlier pending open was cancelled on that socket.
Otherwise each handshake keeps its own deadline.
A daemon can still be registering after a relay restart, so a single refusal
keeps the normal retry schedule. When the relay is the only route, an offline presence
report or repeated refusals at least eight seconds apart move retries to the client,
even for an established session. It tries again on an online signal or after three minutes.
Any other error naming the path's `conn_id` means the relay refused that
`open` (busy, `conn_id` in use) or a frame on it (`session_not_found`,
`session_forbidden`), so it fails the path too and the engine re-dials it. The
exception is `relay_backpressure` once a session exists: an older relay (2.1.x)
names the `conn_id` when it drops a data frame on a live session. The
error itself is advisory. The transport replaces a path that subsequently
fails authentication. An error without a `conn_id`
(rate limits) is informational too.

A path's named failure (`relayHostOffline`, `relaySignedOut`,
`relayUnreachable`) is cleared when its relay socket opens or a session is
established. When the transport gives up it names the failure of the path that
last carried the session, or of the relay when the relay is the only way; a
standby's trouble is never shown while another path carries the session.

When the relay closes its socket with 1012 (`relay_restarting`): if another
path carries the session nothing shows. With a session and no usable path the
transport stays open, `degraded` with detail `relay_restarting`, while daemons
re-register in 0–1.5 s and the client engine re-dials the relay in 0.8–2.2 s
(ADR-178) and resumes it. Before a session exists, if
other paths are still dialing the status says the same; if nothing else is
left the transport closes with code 1012, reason `relay_restarting` and kind
`relayRestarting`, keeping the stored resume ticket, and the client reconnects
soon.
A browser cannot read the status of a refused WebSocket upgrade, so an HTTP 503
`relay_restarting` is an ordinary failed socket there.

Every socket has an identity from one counter for the transport's life,
checked before any of its events or timers is handled, so a late event from a
replaced socket never reaches its successor.

**Shared relay sockets** (ADR-292). `relaySockets.ts` keeps the relay sockets
of the signed-in session, and up to two sessions, to any of its computers,
share one. A path that finds a live socket sends its `open` and first Noise
packet at once, with no token refresh or new connection. A socket heard from in
the last 2 s is used as it is. After a network change, the socket must
be heard on that network first. The client checks this again when it uses a
reserved channel, including how long the socket has been quiet or dialing.
New opens avoid a socket with at least 16 KiB queued or,
on a weak link, one that just delivered a large packet.
All clients share the same handoff, including
related browser notifications within 250 ms. A quiet socket gets a ping and 250 ms to answer,
then a new one is dialed. A dial can be joined for its first second. A socket
that left a resumed path unanswered takes no new session until it is heard from
again. An unused socket stays open for 30 s. Signing out or changing accounts
closes all old sockets. When the relay reports a computer online, a session
waiting to re-dial its relay path does so at once.

**Poor links** (ADR-293). On a relay path the browser adapter gives the engine a
clock that runs slower than real time (`linkPace.ts`), so its 250 ms retransmit
and 4 s silence limits suit the link. It then judges silence itself, in real time:
4 s on a good link and 10 s after a ping on a poor one. For a thread read or
a file download the first record gets up to 15 s even when the handshake
was quick. Transmitting 64 KiB at 64 kbit/s takes over 8 s. This grace also
covers a waiting probe on the same physical socket. Each machine still
needs its own authenticated response to refresh its path. The wait rises to 25 s
when another session has received data since the probe, during a recent bulk
transfer or for two minutes after a slow-link stall. A wake probe has its own
shorter limit. A draining upload cannot restart the watchdog or postpone an
idle session's ping. When a ping enters the queue, the browser estimates
the delay from earlier writes, including data already passed to the OS.
The allowance is capped at 25 s and later writes cannot extend it.
While a bulk upload drains, the browser caps engine time before the first retry,
with a 25 s real-time limit on silence or a stuck queue. When the OS has
already accepted a full attachment chunk or a bulk write on a weak link,
the adapter allows time for a 64 kbit/s upload with framing overhead and a round trip for the reply,
capped at 25 s. Short acknowledgement deadlines immediately
after an incoming packet run at normal speed within that cap.
Attachment uploads share one budget per client. Files take turns and start
with one 32 KiB chunk in flight across all files. Prompt acknowledgements
allow up to 16 chunks or 512 KiB of payload. The estimate accounts for the
round trip and the bytes already ahead of each chunk. Excess delay halves
the budget once per flight. An acknowledgement over 2 s, a path change,
a failed transfer or 30 s idle returns the budget to one chunk. Direct and relay paths use the same chunk
size so switching paths and resuming preserve sequence numbers and offsets.
The browser engine replays at most 64 KiB at a time on a relay handoff. The
adapter accounts for the actual bytes written after framing, including
replayed packets and partial chunks. The oldest unconfirmed chunk gets
90 s, with one extension of 90 s if the client is still receiving upload
acknowledgements. During session recovery the uploader pauses the timer
and new sends while still accepting acknowledgements. A session ending
triggers a query for the accepted byte count. Only a `not_found` reply
causes the client to start the upload over.

Downloads share the daemon's sending budget. A started stream normally
times out after 30 s without a chunk. When other file chunks or authenticated
bulk records keep arriving on the same session, it can wait between two and
eight minutes for its next chunk. The limit accounts for up to eight
workspace files and eight attachments. Each gets 15 to 30 s per turn based
on the observed gaps between chunks, including delays from a shared socket.

Each path keeps its own round trip and late answers. The device uses the
lowest recent round trip across active relay paths, so one distant machine
cannot slow down a nearby one. A round trip of at least 400 ms or a reply
taking over 2.5 s indicates a slow path. A socket open over 2.5 s counts
device-wide. If a machine goes silent, the browser probes the relay itself
while replacing that path. Only a failed relay probe counts device-wide.
These observations expire after two minutes. Browser estimates of 3G
or slower or at most 1 Mbps also count. On a poor link the adapter allows

- 20 s to open a relay socket instead of 8 s, and as long for an engine re-dial;
- two round trips (1.5 to 3 s) for a quiet shared socket's ping, 5 s instead of 2 s
  before it counts as quiet, and 4 s in which a dial can be joined;
- 1.5 round trips (1 to 2.5 s) before a resume dials a replacement;
- 15 s more for the default request timeout, the hello and subscription.
  Application probes allow at least 28 s so the transport can recover first.
  Explicit application deadlines stay fixed.

Default `get_thread`, `list_threads`, `get_blob`, `fs_download`, `begin_upload`,
`query_upload` and `commit_upload` requests allow 25 s from the latest bulk
progress, capped at two minutes from the original request. Progress includes
authenticated bulk records on the active relay and partial response chunks.
Fragments arrive before the request id is known, so another large reply on
the same session can also extend the wait.

An acknowledgement of a chunk sent ahead of the request also counts as
progress. The time from dispatch to the last such acknowledgement adds up to
two minutes to the cap, leaving time for a large reply after a slow upload
replay. Chunks sent later and traffic on other sessions cannot extend it.
These allowances do not change replay eligibility or explicit deadlines.

The engine has one clock per session. While a relay is active, pacing also
affects standby paths. Once a direct or Tailscale path is active the clock runs
at normal speed. The app estimates the RTT in real milliseconds from the
engine's smoothed samples.

The native client uses a monotonic clock. On a relay it shares the daemon's
64–512 KiB window and probes for a gap before repeating payload. Its probes
share a nonce counter with health checks. Other paths keep their configured
retry interval. Native relay handshakes get at least 20 s, including outbound
MCP tunnels. On an established active relay, the native client
allows at least 15 s of silence for a full record to arrive ahead of a
Pong. Explicit wake probes and socket closures still trigger fast recovery.

**Cold start** (ADR-113). The app dials the machine it last used as soon as
it starts. Nothing waits on rein-connect first: the switch check (ADR-057)
uses the last answer this device saw (`rein.remote.switched-off`), the direct
and Tailscale sockets open at once, and the relay URL is minted while they
dial. Connect's first machine read runs beside the dial; if it says the
machine's main host was switched off meanwhile, the attempt closes with
`relayHostDisabled` and the app leaves the machine, the same clean disconnect
as a switch seen while connected. A machine this device last saw switched
off still waits for that read (up to 6 s, then the cached answer), since it
may have been switched back on.

**Resume** (ADR-113). When the phone app returns to the foreground
(`rein-app-resumed`), or a page hidden for at least 10 s is shown again,
`ReinClient` calls `SecureTransport.resume()`: `redialNow()`, and if the path
carrying the session has received nothing 150 ms later (40 ms for a `direct`
path, which answers in a few milliseconds when it is alive), a replacement socket
on the same route is added to the running session (`add_path`) and dialed
beside it. The engine moves the session to whichever answers first, and the
transport withdraws the loser (`remove_path`): the old socket once the
replacement carries the session, or the replacement once it is ready while
the old one still carries it, or when it fails. It is one session throughout,
so `ReinClient` sees no close and its outbox is never replayed. The engine
lists one status candidate per live path in the order they were added, which
is how the transport tells the two sockets of one route apart. A dead socket
costs that wait plus one connect instead of 1.5 s before the re-dial.

A device that sleeps with the page in view (a laptop's lid) sends none of those
events. The transport compares the wall clock with the time each of its ticks
was due; one more than 5 s late on a page in view means the device slept, and
runs the same resume before the engine judges any path by that silence
(ADR-297). A hidden page is left out, since browsers hold its timers back.

An attempt under way when the network changes or the app resumes may be
dialing through a network that is gone, so either signal acts on it. If its
socket has not opened, the attempt starts again when it is at least a second
old, rather than waiting out the 8 s open limit; a first connect stays
`connecting` through that restart. If the socket is open but the hello is
unanswered, a secure transport re-dials its paths. A plain `/ws` socket
cannot, so it is replaced, but only when the attempt is at least a second old
and nothing has arrived for at least a second. No timer does this at one
second: without a signal, the 8 s open limit (the same for plain and secure
sockets) and the 6 s hello limit apply.

**Timing marks.** In a dev build, or with
`localStorage["rein.debug.connect-timing"] = "1"`, the transport records
User Timing marks (`rein:cold-start`, `rein:first-frame`, `rein:resume`,
`rein:live-again`) with measures "cold start → first frame" and "resume →
live again", and logs one `console.debug` line for each. Nothing leaves the
device.

The running session follows the machine's advertised addresses: a machine-list
refresh (`refresh()`, `refreshMachines`) writes the active machine's addresses
when they change, and the transport then withdraws paths that are no longer
advertised and adds and dials new ones of any kind. It does the same before
every re-dial, and a fresh restart dials the current addresses.

## Threat model

**Protected against**

- Passive network observers and the relay reading prompts, outputs, file
  contents or tokens.
- A stranger who photographs the pairing QR code: the PSK is single-use and
  the device key is allowlisted only after a successful handshake.
- An impostor daemon: the device pins the daemon's X25519 key.
- Replay of old records: Noise nonces plus session sequence windows.
- A revoked device: the daemon rejects its static key with `revoked`. The device
  treats that as unproven: it hides the computer's data and keeps it for 7 days.
- Silent corruption: ChaCha20-Poly1305 authenticates every record and the
  handshake hash binds both static keys.

**Not protected against**

- A compromised endpoint. Malware on the device or daemon can read plaintext
  before encryption or after decryption.
- Traffic analysis. The relay learns connection ids, timing, packet counts
  and coarse size buckets. It does not learn thread counts (those are inside
  encrypted frames).
- Compression length leaks, within limits (ADR-211). A compressed frame's
  size depends on how much of it repeats, so an observer who can put chosen
  text into a frame that also holds a secret, and see the size, could in
  principle guess the secret byte by byte (CRIME/BREACH). rein compresses
  only frames the daemon composes in bulk from the journal (thread pages, the
  thread list, replayed events), never live deltas. Only replies that carry
  credentials (tokens, pairing secrets, resume tickets, forge or MCP
  configuration) are kept out. Transcript content is not: text a person
  pastes into a conversation (a key, say) and whatever a tool returned can
  share a compressed page with text an attacker got into the same thread (for
  example a web page an agent read).
  Pages are fetched again automatically, not only when a person opens a
  thread: the app re-reads a page after a rewind outside its loaded tail and
  after every reconnect, and the relay, which is the observer here, can force
  reconnects by dropping sockets or refusing resumes. Repeated fetches alone
  do not make an oracle, though, because the attacker cannot change the
  chosen text between them: every new guess has to become a new event in the
  transcript, through the agent, next to the secret. Beyond that:

  - each frame is compressed on its own, with no dictionary carried between
    frames or fetches;
  - deflate only matches text within 32 KiB, so the guess must land within
    32 KiB of the secret in the same frame;
  - the relay sees sizes only in 256-byte buckets, so one guessed byte rarely
    moves a frame across a bucket boundary.

  Together these keep a size-based inference impractical, but they are
  mitigations, not a proof: a thread that mixes a pasted secret with
  attacker-controlled text is the case to watch.
- Denial of service. An unauthenticated peer can open sockets and force
  handshake work; rate limiting belongs to the listener and the host firewall.
- Post-quantum adversaries. X25519 and Ed25519 are not PQ-safe. A future
  hybrid handshake is a protocol-version change.
- A stolen browser profile while the page is open. Web secrets are encrypted in
  IndexedDB, but same-origin script (XSS) can ask the non-extractable key to
  decrypt them; XSS is equivalent to device compromise. The desktop build uses
  the OS keychain and mobile uses the Keystore/Keychain. No secret is kept in
  `localStorage` or `sessionStorage` (ADR-041).

## Limits and known behavior

- One Noise message is 65 535 bytes; application frames are fragmented above
  `MAX_FRAGMENT_BYTES`.
- Duplicate ciphertext cannot be decrypted; retransmits are freshly sealed
  with the same session sequence.
- Session reassembly and retransmit buffers are bounded; backpressure is
  surfaced to the caller instead of unbounded memory growth.
- The daemon sends on the newest attached path. A client that wants a
  different path must attach it; the daemon does not run its own selection.
- A resume token is only valid while the daemon keeps the detached session
  (120 s by default), counted from the last authenticated record, probes
  included. After the grace period the client starts a new session and the
  application protocol replays its own gap.
- `TransportStatus` carries a wall-clock `updated_at`; all policy decisions
  use the injected monotonic clock, so a system clock jump cannot cause
  failover.

## Tests

| Test | What it proves |
| --- | --- |
| `rein-transport` unit tests | Framing, Noise handshake, pinned key, PSK, revocation, rekey, session acks/retransmit. |
| `crates/rein-transport/tests/wire_size.rs` | A long thread page through the real session layer: bytes direct and over the relay before and after compression and binary relay frames (ADR-211). |
| `crates/rein-transport/tests/multipath.rs` | Reorder/duplication, failover with no loss or duplication in under 2 s, hysteretic switch-back, resume without replay, per-kind path timeouts, re-dial while degraded with jittered backoff and no new session, offline after the resume grace, `redial_now`, a refused resume ending the session, a replacement beside a dead socket taking over once it answers (ADR-113). |
| `rein-transport` `server` tests | A session detached for 60 s resumes its application loop; after the grace, or with a wrong token, the resume is refused as `session expired`; detached sessions per device are capped. Compression (ADR-211): bulk is compressed only for an engine that said it inflates when it attached; an older engine restoring a real engine's ticket with a compressed page unacknowledged is refused and the session ends, while one resuming past it gets plain frames from then on; a frame compressed before such a takeover goes out inflated. |
| `rein-transport` `session` and `engine` tests | A gap closing over twenty compressed frames is handed on at most 4 MiB (plus one frame) per drain, the engine delivers the rest on the ticks it asks for at once, a duplicate of a queued record counts once, and a compressed frame longer than the frame limit is refused before its buffer grows (ADR-211). |
| `crates/rein-daemon/tests/integration/secure.rs` | Real daemon over Noise WebSocket: `CreateThread` with `FakeHarness`, revoked device, PSK pairing, a quiet session keeps its path, an idle session resumes after its path detaches. |
| `crates/rein-daemon/tests/integration/connect_reliability.rs` | Failure-injection coverage: socket drop, half-open socket, daemon restart, relay restart, slow relay, invalid/expired token, offline computer, concurrent clients, and `x-rein-handshake` fallback. |
| `crates/rein-daemon/tests/integration/connect_timing.rs` | Reproducible p50/p95 latency benchmarks for direct, relay, reconnect (drop, half-open, daemon restart, relay restart), and desktop cold/warm local start (ignored by default). |
| `crates/rein-daemon/tests/integration/remote.rs` | Docker-backed end-to-end remote access: device grant, connect pairing, relay-only `CreateThread`, direct-to-relay failover under 2 s, revocation and audit. Run with `./scripts/test-remote.sh`. |
| `scripts/wasm-relay-client.mjs` | The wasm core, driven from Node, completes a real Noise session over the connect relay, sends `Hello` and receives the host list. Also run by `./scripts/test-remote.sh`. |
| `rein-transport-wasm` `handshake_smoke` | The same core handshake natively and under `wasm-pack test --node`. |
| `apps/ui` typecheck/lint/test/build | `SecureTransport` compiles, the wasm glue bundles, and existing client tests stay green. |
