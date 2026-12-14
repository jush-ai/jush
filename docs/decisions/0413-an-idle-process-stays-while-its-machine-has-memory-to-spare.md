---
status: accepted
---

# An idle process stays while its machine has memory to spare

Supersedes: 0110 (A Claude Code process starts without waiting), the rule
that a machine keeps at most as many idle processes as a quarter of its
memory holds at 128 MB each.

## Problem

Alex runs a Jush server on a machine with 1 GB of memory and works in three
conversations on Claude Code at once. The machine keeps one idle process:
a quarter of 939 MB holds one process at 128 MB. So each conversation's
process closes when another conversation's turn ends, and each next turn
starts a new process and resumes the session, about a second later than it
would have. A process prepared ahead for the next turn closes a second
after it started, when the other conversation's process takes the one seat,
and the turn it was prepared for starts another.

Over an hour and a half of such work, 8 of the 20 processes that closed
were closed for memory: 5 kept between turns and 3 prepared ahead. Meanwhile
the machine had 425 MB available, its swap was barely used, and its memory
pressure stayed at zero.

The 128 MB is a measurement that does not hold for every machine. On this
server an idle process held 150 MB, of which 37 MB was its own: the rest
was the CLI's executable, mapped from the file that every process of that
version shares and that the kernel can drop and read again. 0110's spike
measured 103 MB of each process's own in a gVisor sandbox. Whatever one
size is chosen, it is wrong on some machine. A quarter of the total, too,
says nothing about how much of the machine is in use: it allows one seat
on a 1 GB machine that has nothing else to run, and 128 on a 64 GB one
whose builds already took all of it.

## Decision

An idle process stays until its five idle minutes end, while the machine
has memory to spare. The machine has memory to spare while its runner's
last report shows at least its reserve available, `available` as Linux's
`MemAvailable` and macOS's system count it. The reserve is a quarter of the
machine's memory, at most 1 GiB, and never less than a tenth. A report that
shows less closes the oldest idle process, SIGTERM first, and the next
report says whether that was enough: one process closes per report, every
10 seconds, until a report shows the reserve available again or no process
is idle. A process seated while the last report showed too little, and no
close answered it yet, closes the oldest one then.

| Machine's memory | Reserve |
| ---------------- | ------- |
| 1 GB             | 235 MB  |
| 4 GB             | 1 GB    |
| 8 GB             | 1 GB    |
| 16 GB            | 1.6 GB  |
| 64 GB            | 6.4 GB  |

The reserve is room for the machine's own work, a build or a browser, to
grow in the 10 seconds between two reports, and that growth does not grow
with the machine: a quarter of a 16 GB machine would close idle processes
while 4 GB stood free. The tenth keeps idle processes from pushing a large
machine toward where an out-of-memory guard acts.

On the 1 GB server above, the reserve is 235 MB, and the 425 MB available
leaves room for four or five more idle processes at today's size.

Nothing new crosses the wire. The runner reports its machine's memory in
use every 10 seconds already (`wire::Usage::memory_used`, the total less
what is available), and its hello reports the total.

The design:

- The runner connection keeps its last usage report in a watch, which
  `Link::watch_usage` subscribes to, as `watch_installed` does for the
  artifact cache.
- The shard that holds a subscription CLI's machine follows the memory of
  the connection that serves it: the first process start on a connection
  starts a task that hands each report to the machine's `IdleProcesses`
  until the connection ends. A new connection starts a new task, as the
  run directory is resolved again for it.
- `IdleProcesses` keeps the last reading and answers it:

  ```rust
  impl IdleProcesses {
      /// Takes the machine's memory as its runner reported it now, `total`
      /// bytes of which `available` are available, and closes the oldest
      /// idle process when less than its reserve is.
      pub fn hold_memory(&self, total: u64, available: u64);
  }
  ```

  A reading that closed a process is answered, and closes no other. One
  that found no process idle waits for the next seat.
- Before a machine's first report, nothing closes for memory: an idle
  process still closes after five minutes.
- The log says each close for memory, with the bytes available and the
  reserve it fell short of, under the event it has today,
  `subscription_cli_process.idle_closed` with `reason="memory"`.

## Spike

None. The design reads what the runner reports already, and the
measurements in Problem come from a running server's log and `/proc`.

## Prior art

- Android keeps the processes of apps the user left as cached processes,
  least recently used last, and its
  [low memory killer daemon](https://source.android.com/docs/core/perf/lmkd)
  ends the least recently used ones only when the system is short of memory.
  The [process lifecycle](https://developer.android.com/guide/components/activities/process-lifecycle)
  says how many stay: as many as memory allows.
- [earlyoom](https://github.com/rfjakob/earlyoom) acts on `MemAvailable`
  falling under a share of the total, 10% by default, rather than on a count
  or a size it assumed.

Jush departs from both in how close to the edge it goes. Android's daemon
reacts within milliseconds to the kernel's pressure events, and earlyoom
polls several times a second; Jush learns the machine's memory every 10
seconds, and an idle process saves only a second when it is used again,
while the machine's own work, a build or a browser, cannot be started again
for free. So on a machine of up to 10 GB, Jush keeps at least a tenth
available: a quarter, up to 1 GiB. On a larger one, a tenth is more than
1 GiB, and Jush stops where earlyoom would.

## Alternatives

- **Count each process at its measured size, such as 64 MB.** It would
  keep three on the 1 GB server. But the size differs by sandbox, by the
  CLI's version and by how long the session ran, and a count still says
  nothing of what else the machine runs.
- **Measure each idle process's own memory on the runner.** It would need a
  new report per process, and it would still have to guess what the machine
  needs for its own work. The machine's available memory says both.
- **Close every idle process at once when memory falls short.** It closes
  the processes the next turns are most likely to take, when one close may
  have been enough.
- **Read the kernel's memory pressure (PSI).** Linux reports it; macOS
  and gVisor do not, and pressure shows only once the machine is already
  short, when the processes it would close are what caused it.

## Open questions

None.
