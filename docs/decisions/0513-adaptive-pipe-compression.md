---
status: accepted
---

# Device shell pipes compress the blocks that get smaller

## Problem

Alex copies a tree from a build machine:

```sh
jush device shell --device build 'tar cf - src' | tar xf -
```

The build machine sends every byte of source, padding, and already
compressed assets. On a relay, the backend sends them all again. Adding a
compressor to one command and a matching reader to the other takes
coordination and can slow an interactive pipe.

## Decision

Keep the command, its output, and its timing contract. The two runners
compress the data on the way, in either direction, without waiting for the
next write. A program can write a prompt and wait for a reply. No option,
filename, or installed tool is needed.

```text
read -> encode -> relay or direct -> follow moves -> decode -> write
                    |               |
                    + encoded bytes +
```

- Before replying with the call's pipes, the backend identifies the streams
  the command hands to a runner. `LinkPolicy::call_streams` returns
  `CallStreams::Forwarded { stdin: bool }` for `jush device shell`, and
  `Local` otherwise. Standard output always comes from the target. Only
  with a script argument does standard input go to the target. Without it,
  the backend reads the script itself. This choice grants no access.
- The pipe record fixes `PipeRef.zstd_blocks` for both ends. Absent means
  plain bytes. Standard error, media, other commands, file transfers, port
  forwards, and control messages keep their formats. No codec state is
  persisted.
  The runner wire rises from 75 to 76: an older runner rejects unknown
  fields in a pipe reference. A backend serving runner releases requires
  the matching release before admitting a runner. Even without releases,
  a version mismatch fails at hello, not midway through a call. No page
  changes.
- Split each available read into blocks of at most 65,536 bytes. Two
  big-endian `u16` fields give the original length minus one and the
  payload length minus one. Equal lengths mean literal bytes. A smaller
  payload is one independent Zstandard frame. Use level 1 only when the
  frame plus the four-byte header beats the original. Try again on the
  next block. No dictionary spans blocks or pipes. Allow the extra four
  bytes in a relay message so a full literal block needs only one credit.
- Encode once, before choosing a path. The relay passes the bytes through.
  Moves, acknowledgments, and replay count the same encoded bytes, even
  when a path ends in the middle of a header. Decode only after the sink
  joins the paths and drops duplicates. Hold at most one incomplete block,
  bound each decoded result by its declared length, and fail the pipe on
  truncation, an oversized payload, a bad or extra frame, or a length
  mismatch. Don't read ahead of the consumer to decompress a queue.
- A forwarded pipe's end frame says only that there are no more encoded
  bytes. The sink's existing `PipeDone` settles the pipe after decoding,
  including a failure found only at EOF. A reader that deliberately stops
  early still drains the pipe. A rejected command need not take its input.
- Let a forwarded output finish while its call is live. A small encoded
  queue can represent more than 30 seconds of work for a slow reader after
  the producing process exits. The call, a broken pipe, or loss of the
  session can still stop the transfer. Keep the job's cleanup deadline for
  abandoned input.
- On finishing a nonempty input, the source logs `pipe.encoded` with the
  pipe ID and original and encoded byte counts. These exclude transport
  framing and retransmissions. No command or content goes in the event.

## Spike

A single-threaded comparison on synthetic data used an optimized Zstandard
library. It counted headers and kept literal blocks when compression
didn't pay. At 64 KiB, level 1 sent 5.39%
of a source tar archive, 27.81% of JSON logs, and 53.84% of alternating
source and random bytes. Gzip and random input cost 100.006%. For logs,
encoding took 1.02 ms of CPU per MB, with a 71 µs 99th percentile per
block. At 8 KiB, logs took 29.09% of their original size. Waiting to fill a
block isn't worth delaying a short write. These are codec measurements,
not predictions for a particular transfer.

Two development runners sent the same data through a relay and over a
real direct channel. On a relay with a 50 Mbit/s source link, the time
from starting a job to receiving its result included command startup
and a SHA-256 check:

| Synthetic input | Original bytes | Pipe bytes | Plain | Blocks |
| --- | ---: | ---: | ---: | ---: |
| Source tar | 15,882,240 | 856,064 | 2.70 s | 0.29 s |
| JSON logs | 16,777,216 | 4,665,888 | 2.84 s | 0.90 s |
| Alternating | 16,384,000 | 8,820,819 | 2.78 s | 1.56 s |
| Gzip | 5,783,098 | 5,783,454 | 1.07 s | 1.07 s |
| Random | 16,777,216 | 16,778,240 | 2.83 s | 2.84 s |

Compression trades CPU for bandwidth. On that log transfer, the two
runner processes used 291 ms of CPU instead of 180 ms with the development
build's unoptimized codec. On an unlimited loopback relay, sending the
logs there and back took 384 ms instead of 221 ms (medians of five runs).
The median time to a one-byte prompt was 69.52 ms instead of 67.34 ms
(medians of three batches of ten commands). The writer waited for a reply
before writing another byte. A literal one-byte write costs five bytes.

Disconnecting the output socket and cutting the direct path partway
through a transfer both preserved the byte stream. A separate probe
replayed from inside the header and payload with partial and full
acknowledgments. Truncating a final header or payload failed the command
in either direction. Reading 16 MiB of zeros over a 2.5 Mbit/s consumer
link took about 54 seconds and succeeded on both paths. Canceling after
the source sent its end also stopped the transfer.

## Prior art

[Syncthing](https://github.com/syncthing/syncthing/blob/main/lib/protocol/protocol.go)
skips small messages and bounds decoding with a length prefix. Its LZ4
messages have boundaries the pipe doesn't have, so the pipe carries both
lengths. Like [LZ4 frames](https://github.com/lz4/lz4/blob/dev/lib/lz4frame.c),
keep a block literal when it doesn't shrink. Use Zstandard instead: LZ4
sent 51.53% of the logs, and Zstandard level 3 took more CPU than level 1
without saving more bytes on those logs.

## Alternatives

- Compress each connection. The relay would have to decode and reencode,
  and a move would need to coordinate codec state across two paths.
- Classify a stream by its first bytes. An archive can start with an image
  and end with source. Trying a random 64 KiB block cost 0.074 ms per MB.
- Wait for the direct route before compressing. A relay-only pair would
  save nothing, and even a direct pair sends its first bytes on the relay.

## Open questions

None.
