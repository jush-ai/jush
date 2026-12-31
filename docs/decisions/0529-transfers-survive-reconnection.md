---
status: accepted
---

# A transfer continues after its runner reconnects

Supersedes: 0067 (A runner link resumes where the other end got to, and a
`jush` call outlives a drop), the transport of a device shell's input and
output and the lifetime of the file requests below; 0251 (A runner's stream
pipes share one connection to the backend), the failure of every lane on a
drop; and 0519 (A read can change paths without repeating a write), the upload
from Files. Other writes keep their commit points.

## Problem

Alex runs a filter on a build machine:

```sh
jush device shell --device build 'process-orders' < orders.csv > receipts.csv
```

The filter posted the last order. Wi-Fi drops before the last receipt gets
back. The caller gets a short file and a failure. Running the command again
could post every order twice. Keeping the process alive isn't enough: the
bytes it read and wrote may have no other source.

Today the link can resume a call, but not all its pipes. Only the caller's
end of standard output has a resumable reader. Losing the shared connection
ends the writers. A file upload can already continue at an exact offset,
but losing the control connection can also discard the request, open file,
or offer that made the upload possible. Files sends a write as one body.

## Decision

Continue the **same operation**, automatically and without a new command,
button, or retry prompt. In the example, the filter may block while Wi-Fi
is down. It sees no extra input or false end of input. Its remaining output
follows the bytes already written, and the caller gets its actual exit code.
An upload in Files picks up where the device stopped. Only a complete,
verified file can replace the destination. Don't count a replay twice or
show completion before publication.

| Work already in progress | What continues |
| --- | --- |
| `jush attachment upload` and `download` | The current file, including its check and original result |
| Files read | The same response, or a verified continuation of the same range |
| `jush device shell` | Both directions independently, even while both are busy |
| Files upload | The same temporary file, directly or through the relay |

This is recovery from **network loss**. The backend and each participating
runner must still hold the original session. The browser must still have the
original consumer or `File`. An upgrade, restart, new invocation, or page
reload doesn't inherit a transfer. Ordinary jobs keep their own recovery
rules. This doesn't change shell redirection, make a script transactional,
or resume arbitrary port forwards, searches, plugin streams, or mutations.

If recovery fails, a shell redirect can still leave a partial file. Exit 1
with the interrupted direction on stderr. Preserve any known remote result:

```text
The script exited with status 0, but its output stopped after 2 MiB.
```

If there's no result, say the command may have run. Never suggest that
repeating it is safe. A confirmed refusal to start is different from an
unconfirmed start. Keep a complete transfer's existing exit conventions.

### Keep the operation, replace only the connection

`backend-device-access` owns admission, not a socket. Keep the operation
under its original call or `TransferSet` registration, with its file gate,
Cloud lifetime, device binding, and cancellation. Run bytes at the edge.
`runner-client` keeps the waiting request, pipe ends, and offers under the
participating `DeviceSession`s. On the runner, `Kept` owns the selected
`runner-device::FileTransfers` work across connections. Keep ordinary
`DeviceServer` work, watches, and unrelated request waiters connection-local.
Do not make all filesystem requests replayable.

```rust
// runner-protocol; the authenticated connection supplies the device.
struct TransferKey { session: u64, id: String }
enum EndRole { Source, Sink { received: u64, through: u64 } }
struct Attach { key: TransferKey, role: EndRole, attempt: u64 }
enum SinkResult { Delivered, ReaderClosed, Failed(String) }
enum PipeReport { Source(PipeEnd), Sink(SinkResult) }
struct PipeDone { key: TransferKey, report: PipeReport }
```

- A pipe uses its existing ID, a file work item its request ID. Each end
  names its own device session, not the other runner's. Check the original
  owner, operation, device, role, and current grant on each attachment. The
  ID is not authority. The usual hello must accept the same runner instance,
  session number, and confirmed range. Reject stale sessions, attempts,
  roles, and positions. Don't recreate a missing record from an attach.
- Opt in at the originating operation, not by path or by guessing from a
  file request. Pair the existing request ID with the session number and
  mark the selected requests. Add a resumable lane choice to `PipeRef`,
  independent of `zstd_blocks`. Register work before acknowledging its
  start. The start stays connection-scoped;
  its accepted work and reply outlive the connection. Reconcile a lost
  answer with the runner's live record or result. Never enqueue an old start
  for later. An open that never reached the runner can fail before byte zero.
  A new session ends these operations, even if the device has the same name.
- A lost connection detaches its transport, not its pipe or task. Freeze
  new grants and path changes while control is missing. Reattach after the
  same session returns. A newer attempt fences the old one: interrupt its
  waits, settle any write already handed to the owner, and only then report
  the position. A late callback cannot write, cancel, or free a successor.
- Detect silence separately. Keep link and HTTP/2 liveness checks. On the
  shared pipe socket, require a fresh application echo from the far end
  even if an intermediary answers WebSocket pings. Reuse the pipe client's
  15-second interval and 20-second wait while pipes are attached. Bound
  stalled writes, too. Replace a dead socket, not a slow lane. Respect a
  deliberate liveness pause such as a Cloud checkpoint.
- Give a disconnected end **60 seconds from detected loss** to resume, as
  for content uploads. Use one monotonic deadline for retries, opens, and
  reconciliation; don't stack timers. Retry transport failures on return
  or at the existing one-second interval. Don't retry a refusal of access,
  a protocol error, or an expired operation. Empty opens, pings, and stale
  acknowledgments don't buy time. Clear the loss on new data or a verified
  rejoin with both owners synchronized, including a reader that reports
  backpressure. No total deadline for a healthy slow reader or quiet job.
  Keep browser inactivity limits and the ordinary 10-second online grace.
  Don't admit new work to an offline device.
- Apply that rule to both `gone` waits for a running device shell, not to
  the device registry. On expiry, stop the pipes, request a stop for the
  original far job, and release admission. The runner also expires detached
  work locally. A stop request to an absent runner isn't proof it stopped.
- Cancellation, sign-out, revocation, loss of a borrowed binding, detach,
  move, archive, or shutdown takes precedence over waiting. Wire the call's
  cancellation through `with_device`, including the attachment commands.
  Register the cancellation before taking the gate so a transition can't
  wait on a transfer waiting on that transition. End affected registrations
  without waiting for a reconnect. Recheck authority before publication.
  Never undo an effect that already won the race, or report it as canceled
  without evidence. Retain no file gate just to answer a result query.

Queue the small, session-scoped replies, cancellations, and receipts in
`wire::Backlog` **before** looking for a live writer. `Kept::forward` can
otherwise discard a report while offline, even one marked `Outlasting`.
Fence enqueueing and delivery by session. Retain one result per operation,
not one per reconnect. The next owner accepts responsibility before it
acknowledges the result. Keep the final hop's result for 60 seconds after
settlement or until explicit release, whichever comes first. Reserve space
at admission. Free bulk state at settlement, not the result. A lookup never
renews retention. An expired result is unknown, not success.

Use the same publication rule for every staged file in scope. The runner
reports readiness. Only the original owner can grant publication, on the
current connection, after checking the binding and cancellation. At the
runner, serialize that grant with cancellation and expiry. Taking the
`Staged` handle is the point after which cancellation can't promise the old
file. Finish the rename and keep its actual result. After a lost reply,
ask for that result. Only a live stage still reporting ready after the old
connection is fenced can accept a fresh grant for that same intent.

### 1. Keep attachment transfers and Files reads alive

- For an attachment upload, retain the hash request and its answer, the
  original `UploadBody`, and the blob writer in `fetch_once_stream`. The
  hash and read have separate admissions today. Revalidate the same binding
  and session between them, including a wait for return there. Don't hold a
  device gate while waiting for another copy of the blob. Keep deduplication,
  upload order, the five upload turns, and the final size and SHA-256 check.
  Never create a second attachment to recover a lost reply.
- Keep `UploadHold`'s authoritative offset. Advance it with ownership of the
  bytes, never before. Reuse `HEAD`, `Upload-Offset`, the 8 MiB `PUT`s, and
  offset conflicts. Reject a regression below a confirmed offset or a claim
  beyond the bytes offered. Keep the final answer after the pipe slot goes.
- For a download, keep the `FileOffer`, original open staging file, range
  source, and hash check through completion. Report the actual name from
  `publish_first_free_or_same`, even after a lost reply. Never pick another
  name on recovery. This adds a control round trip to publish. Resume the
  current file in a batch without repeating earlier ones.
- For a raw Files read, keep the HTTP response and its lease while the
  browser is still reading. Preserve the original range, including a suffix
  range. A retained buffer can be replayed directly. To fetch more bytes
  from a mutable file after an interruption, use 0519's `ReadProof`, not
  just the open descriptor, size, modification time, or weak ETag.
- For a surviving relay response, accumulate the prefix receipt in
  `UploadHold` over exactly the bytes it accepted, including a partial
  1 MiB block. On a resume, the runner checks that prefix and the original
  stamp, pins the interval digest, and serves checked windows using
  `runner-device::copies`. Incremental hashing needs no up-front scan. The
  first interruption can cost one local pass over the requested interval.
  Keep the existing proof size limit. An already checked window can resume
  from its retained bytes without a second scan.
  For a new HTTP response or a path change, the service worker instead
  proves the bytes it handed to the browser, not the edge's higher offset.
  Retry the same path after the original session returns, within the same
  budget. Only a transport failure qualifies. No proof, changed bytes, or
  invalid range: fail, never splice. Without a controlling worker, a browser
  can keep an open response but can't resume a lost one.

### 2. Resume a device shell in both directions

```text
                  one pipe per direction
caller stdin   -> source lane -> relay -> sink lane -> job stdin
caller stdout  <- sink lane   <- relay <- source lane <- job stdout
                    |                       |
                    +---- direct bytes -----+
```

Use `CallStreams::Forwarded` to opt in. When stdin **is** the script, the
first lane ends at the backend's existing 1 MiB script reader. Resume that
plain input before dispatch. Only a script argument forwards stdin to the
job. Preserve standard error, media, command arguments, and exit conventions.

Give each hop its own `wire::Session` with the existing `SinkSession`
takeover logic. Add a resumable source and sink to `PipeLaneTarget` on
`/api/runner/pipes`. Use the shared connection in both directions, not a
new WebSocket handshake for each stdin. Factor the resumable reader with
ordinary call stdout; don't change other calls' route or semantics. Keep
`shared-lanes` ignorant of pipe semantics. A lane number lives only on one
connection. The runner opens with `Attach`. On takeover the receiver gives
its handled count before replay, in the open for a sink or the answer for
a source. Refresh `PipeSink` from the pipe record.

```rust
// runner-protocol: connection-local messages inside wire::Session.
enum LaneControl {
    Attached { received: u64, through: u64 },
    Grant { through: u64 },
}
```

`through` is the exclusive sequence limit for this attempt. Use it in
either direction **instead of** additive `Frame::Credit` on these lanes.
Use the session's existing acknowledgment frames. Only the data sender
spends credit. Credit advances when the receiver has space again, not
merely because it acknowledged ownership. Allow the first message with the
original open against reserved capacity. No speculative data on takeover.
Extend `PipeMove` with a generation and `PipeFrame` with that generation
on a move and the final encoded position on an end. The relay supplies the
source identity on moves. Assemble up to `PIPE_SESSION_MESSAGE_BYTES`,
including the session header.

1. Reserve room before reading the next item. Stamp and retain it before
   sending. Number complete messages, including moves and the end, not
   16 KiB lane pieces. Discard partial assembly on takeover. Replay from
   `received` only within `confirmed..=sent`, before new messages. Reject
   a gap, overflow, or conflicting end. Ignore superseded transports.
2. Credit is room to send. An acknowledgment transfers responsibility for
   a complete message. Neither means that a command read it. Advance
   `Session::handled` only as the surviving one-item relay queue or sink
   takes ownership, without a cancellation point between the two. Preserve
   a pending write and its cursor across takeover. Use the existing delayed
   acknowledgment, flushing at a full window and at end. Keep control,
   acknowledgments, and cancellation runnable when the data queue is full.
3. Preserve each live reader, writer, encoder, decoder, and half-close.
   Encode once as in 0513. Direct `taken` and moves count encoded bytes,
   not message numbers or original file bytes. Check monotonic totals
   within the sent interval. Drop overlap **before** decoding, even halfway
   through a header. A clean end requires the exact final position, no
   overlap left to skip, and a complete last block. A socket close isn't EOF.
4. The sink reports `PipeDone` with its role and result after delivery or
   an intentional early close, independently of the job's exit. A source
   cannot declare delivery, even on the same device. `head` may close its
   input early; a broken network may not fake that decision. A real input
   failure stops the job instead of feeding it EOF. Preserve output after
   the process exits. Don't cancel it with the abandoned-input timer. Send
   an early close or failure back to the source through the session, even
   if its lane is gone. Don't race the outcome against slot removal.
5. Keep the existing `CallEntry`, handler, and piped `JobStart`. Never
   enable RPC redispatch, resend the start on adoption, or rebuild stdout
   from truncated job logs. The source can finish when the relay owns its
   end. The runner must not wait for `RpcExit` to send a sink receipt or
   for the caller to acknowledge exit to report `JobExit`. Record the
   actual process result independently of pipe cleanup. Use `DeviceJobs`
   to recover a missing exit and the sink record to recover a lost receipt.
   Return the remote status only after both directions settle successfully.
   A marker in output or a drained lane alone proves no success. If the
   job never started, don't wait for its input sink.

Start with the existing 16 messages of up to 65,540 payload bytes per hop:
1,048,640 bytes of replay, about 4 MiB across four sending ends of a duplex
call. That's only 3.7 MiB/s over a 270 ms hop. When a receiver keeps up but
its window runs dry awaiting acknowledgments, lend it more room up to the
8 MiB scale of a direct stream. Shrink by withholding new grants, never by
revoking credit. Coalesce control updates and schedule data by lane piece.
One slow sink must not block the shared reader or its neighbors.

Budget the buffers together. Start with the equivalent of 1,024 maximum
frames per process (about 64 MiB, enough for 64 initial sending windows).
This is a ceiling for pipe buffers, **not** process memory or a
preallocation. Reserve before granting credit. Charge retained allocations,
including assembly, queued pieces, detached sends, and direct replay.
Reserve room for one message at each end and relay handoff in both
directions before launch. Each runner checks its share before it starts
work. Refuse before spawning if the minimum won't fit. Share spare room
fairly across users and pipes. Never evict unconfirmed data. Limit direct
replay to 8 MiB per stream, 256 KiB before the first confirmation; use the
relay if there's no spare room. QUIC alone doesn't bound the application's
copy. Transfer the buffer reservation with a replay instead of waiting for
another full window. Keep control and cancellation independent of this pool.

### 3. Leave a stalled direct path sooner

Keep 0526's QUIC, routing policy, and peer retry schedule. An active direct
pipe still needs its relay for moves and the end. Loss of a lane alone
reattaches that lane, not a new command. If control is lost, fence the old
peer and reconcile through the relay. Include the move generation in
`PairHeader::Pipe` and the match in `runner::pairs`: two moves can start at
the same byte. Never accept a late channel or total from the first move.

- Race the watchdog against a blocked open, send, first confirmation, or
  finish, and outstanding unconfirmed data. Don't probe idle pairs. On an
  explicit failure, leave at once. Otherwise, after `max(1 s, 4 × RTT)`
  without progress, send four fresh probes spaced over `max(2 s, 8 × RTT)`.
  RTT is the peer's recent round-trip time. Share a round per peer, with
  separate IDs from route measurement. Dispatch replies without replacing
  the current probe listener. Prefer progress at a timer tie.
- Check the relay **through to the sink**. Forward a lane control request
  for this pipe, move generation, and probe round. Have the surviving sink
  answer with its encoded position and whether it's reading, paused, or
  has lost the channel. Do this outside data credit. A reply from another
  round, attempt, or move proves nothing. A current position in the sent
  interval can replace a lost `taken`, even the last one. Never advance
  from a relay queue's count. If an older sample trails a newer `taken`,
  discard the sample, not the bytes.
- If the relay works and the channel is lost or all probes fail, move.
  If probes answer but data stalls, move only when two fresh relay samples
  across the round show the same position, a pending read with room, and
  data outstanding there. A paused reader alone never triggers a move.
  A blocked open before announcing a move can stay on the relay. Neither
  path usable: retain the window and recover under the same deadline.
- Fence the direct stream, announce the return at the last confirmed byte,
  and replay only its suffix before new data or the end. Don't duplicate
  the stream on both paths. Keep this pipe on the relay until a new peer
  qualifies. Don't close unrelated streams. A lost relay move is replayable.

### 4. Continue an upload from Files

The page owns one `File` until completion or cancellation. On both paths,
use one admission and one `Staged` beside the destination. The user shard
holds the registration across requests; dropping a request detaches only
that attempt. The runner's single writer owns the position and publication.
Don't spool another copy at the backend.

```rust
// web-api-protocol imports the shared progress and window types from
// runner-protocol. Generate page types and validators from Rust.
struct StartUpload { path: String, replace: bool, size: u64 }
struct UploadWindow { attempt: u64, offset: u64, digest: BlobRef }
enum UploadState {
    Opening,
    Receiving { offset: u64 },
    Ready,
    Publishing,
    Published,
    Cancelled,
    Failed(ChannelError),
    Unknown, // Lookup only: the original outcome can't be established.
}
```

- Under `/api/conversations/{id}/fs/uploads`, `POST` spends the existing
  `X-Jush-Write` ticket for `X-Jush-Device` once. Bind the reservation to
  the sign-in session, conversation, primary device and binding, runner
  session, resolved path, policy, and length. Reserve before awaiting the
  device. An identical duplicate joins that operation; different arguments
  conflict. Use the original ticket as a lookup key in a header, never as
  authorization or a URL. An absent record with a spent ticket can't start
  work. Let `DeviceWrites` own the one-time claim and the shard own the
  operation. Hold a pending claim across admission, including a lost open
  response. Cancellation before open spends the ticket, too.
- `GET` returns status without caching. `PATCH` carries the offset in
  `Upload-Offset`, the attempt and window SHA-256 in headers, and only
  the remaining bytes of that window as its body. Stream through a plain
  sink lane into the same stage, not `FsWriteFile`, which would publish
  at EOF. A new direct upload channel carries the ticket, window headers,
  and bytes, not a path or permission to publish.
  Bind the backend's Files peer ID to the authenticated sign-in session at
  introduction. Authorize that peer for this upload through the shard.
  Never take a page's word for the peer ID. On loss of direct, continue
  by relay. No redirects or change of primary. Recheck access on every
  request. Answer a missing result without starting a write.
- The page numbers attempts across both paths. A status lookup after a
  lost answer is a snapshot, not a lock. At the writer, a newer attempt
  fences the prior lane, including any relay replay, and waits for its
  pending write before comparing offsets. Don't let two layers replay
  into the stage at once. Reject a stale attempt or a wrong offset with a
  conflict and the current position. Count only bytes written to staging,
  not browser progress or bytes buffered by the edge. Keep the partial
  window's SHA-256 state across a break. Verify before crossing a
  window boundary. Use `File.slice()` in fixed 8 MiB windows, the last
  possibly short. Hash and send the same buffer. The digest covers the window
  even on a retry of its suffix. Don't count replay twice. Refuse an unsafe
  integer, gap, excess, changed digest, or unreadable source. A short body
  never commits. A zero-byte file starts ready.
- `POST /finish` requests publication **only** at the verified total.
  Preserve `Replace` and `Refuse` at publication. Accept the intent once;
  a duplicate joins or returns its outcome. A dropped answer calls for a
  status lookup, never another upload. Only the shard can reconcile a
  missing grant. Preserve errors such as `FileExists` and `IsDirectory`
  on both paths. `Unknown` isn't a failed write. The file may already be
  in place. Never take that answer as permission to overwrite it.
- `DELETE` cancels the upload, not the destination. Before publication wins,
  discard the stage and leave the old file. After it wins, return its actual
  result. If the grant was in flight and the runner can't confirm which won,
  report uncertainty. Abandoned stages expire on both sides. During direct
  transfer report advancing positions to the shard without relaying data.
  Reuse `TRANSFER_IDLE` while waiting for the next bytes or finish. A page
  can't extend it by polling. No crash durability or rollback of parent
  directories created while opening a file.

Cost: even a direct upload now needs a ticket, an open, and a finish through
control. Relay uploads already get a ticket. Expect one acknowledgment per
window on a healthy path, not one per packet. Keep one window per active
page upload plus transport buffers. Compare small files and long paths
against today's single body before shipping. Reads need no write ticket.

### Compatibility and release checks

Change the runner wire version (81 at design time) and its golden corpus
with the wire changes. Require a matching runner at hello. Don't negotiate
resumption halfway through a transfer. Keep the old raw `PUT` one-shot on
its browser side. While that request lives, its runner leg uses the same
plain resumable sink and stage. Only a clean request end asks to publish.
If the browser body breaks, fail without reopening it. An old direct
`write` keeps its one-shot semantics. A new page facing an old backend must
reload before an unsupported upload. Never fall back to a new write after
an ambiguous response. No database change or stored browser resume tokens.
No change to chat attachment chunks, mkdir, or delete.

Deliver the four numbered changes in order. Each includes its own tests.
Run the original 61 cases against real processes again. Keep all 39
first-attempt successes and require the other 22 to finish automatically.
In the two explicit retry cases, the first command must succeed without
invoking the second. Exercise the new Files protocol alongside the legacy
endpoint. Also require:

- Interrupt control, data, and both, on either or both devices, repeatedly
  at the beginning, middle, and end. Include a 12-second refusal, silent
  loss, and just inside and outside expiry. Check exact bytes, SHA-256,
  transfer offsets, one process start, exit 17, and no duplicate effect.
- Lose the last data acknowledgment, receipt, finish response, and exit
  independently. Race two attachments, cancellation, a new binding, and a
  late stale writer. Check early close, simultaneous input and output,
  compressed and literal blocks, decoders split at each header byte, a
  changed source with the same size and time, and a later destination edit.
- Test both browser paths, a direct-to-relay handoff, Cloud, a paired
  device, same-device calls, and old clients. Verify clean release of gates,
  temporary files, permits, pending records, and descriptors on every exit.
- With a ready reader and a healthy local relay, target the first **new**
  byte within **5 s** of blocking UDP at the 95th percentile. Measure at
  least 20 runs each at startup and midstream, not total copy time. Two
  seconds of complete loss must not fail a transfer.
  A paused reader on a healthy path must not cause a switch or block a
  neighbor. Check first-byte latency, throughput, CPU, and peak memory on
  short and 270 ms paths, with one and many concurrent transfers. Separate
  direct, relay, and switched runs. Exercise Windows, macOS, and Linux.
  Don't ship an unexplained regression; tune within the aggregate budget.

Record totals by direction, path, and outcome: unique and replayed bytes,
reconnects, cause, time to first new byte, and time to settlement. Keep
file names, command text, tokens, digests, and contents out of these events.

## Spike

Two isolated Linux runners ran the same 61 cases on each of 0.3.6641 and
0.3.6651. In both versions, 39 finished on the first attempt with the
expected status, length, and SHA-256. The other 22 were six attachment
cases (including two that succeeded only after an explicit retry), one
Files read, three Files writes, six stdin cases, four stdout cases, and
two direct transfers. These are selected faults and controls, not a
production failure rate.

A regular command survived 12 seconds of refused connections.
Attachment data could resume after three cuts, but a control drop could
fail the transfer. A Files relay read survived a data cut, not a full drop.
A broken write left the old file. Cutting the remote stdout writer could
leave about 2 MiB of 16 MiB even with the script's final marker present.
Blocking UDP after 16 MiB of a 64 MiB transfer gave **total** times of
22.393 s and 21.514 s. Losing the source lane could fail even with UDP up.

These separate experiments tested the proposal, **not a modified product**:

- A deterministic two-hop model with real Zstandard blocks ran 669 streams,
  7,460 simulated takeovers, and 2,035 lost acknowledgments, including both
  final acknowledgments per stream. It discarded 7,902,348 overlapping
  encoded bytes. Output matched; peak retained payload was 1,048,640 bytes
  per hop. One real echo process handled 16 MiB both ways through the model,
  with 207 and 219 simulated takeovers, identical hashes, and exit 17.
- A second model replaced a real local socket pair 194 times, including
  after a credit but before ownership, midway through frames, and during
  the final acknowledgments. An 8 MiB lane paused; its 16 MiB neighbor
  advanced 72 frames across 37 breaks. Both matched byte for byte. The
  harness used length prefixes, not WebSockets or a real network.
- In Bun, an incremental two-hash prefix calculation matched the page's
  `Receipt` at 114 positions, including nonzero starts. All 48 changes to
  the stamp, epoch, window digest, or pinned digest were rejected.
- A staging model resumed at 20 cut positions in 16 MiB plus 137 bytes.
  Across 40,320 orderings of eight events, including duplicate requests,
  a stop, and a forgotten result, it never published twice or reported a
  false cancellation. Three Linux temporary-file cases preserved the old
  file or published the whole replacement. A lookup left a later edit alone.
  This tests serialized transitions, not concurrent Rust tasks or power loss.
- In Bun, hashing a synthetic 96 MiB `File` in JavaScript took 437–441 ms.
  Independent Web Crypto checks of 8 MiB windows took 49–59 ms in total.
  Those are different checks, not interchangeable digests or browser times.
- A virtual clock put the proposed loss decision at 3 s for round trips
  up to 250 ms and 3.24 s at 270 ms. That's not a measured handoff.
  A live probe alone cannot distinguish a paused reader from stalled data.

## Prior art

- [tusd](https://github.com/tus/tusd/blob/main/pkg/handler/unrouted_handler.go)
  serializes writes and rejects the wrong offset.
  [tus-js-client](https://github.com/tus/tus-js-client/blob/main/lib/upload.ts)
  queries the same upload and resets retries on progress. Here the runner,
  not the HTTP edge, owns that position. Unlike a client free to create a
  fresh upload after a failed lookup, never issue another write. Unlike
  [Syncthing](https://github.com/syncthing/syncthing/blob/main/lib/model/folder_sendrecv.go),
  which hashes old temporary blocks before reuse, keep a live stage only.
- [Eternal Terminal](https://github.com/MisterTea/EternalTerminal/blob/master/src/base/Connection.cpp)
  reconciles both directions against a
  [bounded history](https://github.com/MisterTea/EternalTerminal/blob/master/src/base/BackedWriter.cpp).
  [VS Code](https://github.com/microsoft/vscode/blob/main/src/vs/base/parts/ipc/common/ipc.net.ts)
  acknowledges and replays messages after replacing a socket.
  [RSocket](https://github.com/rsocket/rsocket-java/blob/master/rsocket-core/src/main/java/io/rsocket/resume/ServerRSocketSession.java)
  checks retained positions and expires a disconnected session. Instead of
  [evicting old frames](https://github.com/rsocket/rsocket-java/blob/master/rsocket-core/src/main/java/io/rsocket/resume/InMemoryResumableFramesStore.java)
  under pressure, stop reading. Each hop owns its window; the original
  sink alone confirms delivery.
- [gRPC-Go](https://github.com/grpc/grpc-go/blob/master/stream.go) stops
  retrying committed calls. Here even an ambiguous piped start never goes
  again. [Tailscale](https://github.com/tailscale/tailscale/blob/main/wgengine/magicsock/endpoint.go)
  probes paths and can send on both when uncertain. Probe both, but don't
  mirror bulk traffic through the user's relay.

## Alternatives

- A longer online grace doesn't recover a dropped writer. A larger log
  can't reconstruct consumed stdin, and reissuing a command repeats effects.
- One end-to-end replay buffer makes the sender pay for both hops' latency.
  Putting data on the control link delays cancellation behind bulk bytes.
- A disk queue or a catalog of partial files would need a restart identity,
  quotas, retention, and renewed authorization. It still couldn't restore
  an arbitrary program's pipe. Don't add one for a network interruption.

## Open questions

None.
