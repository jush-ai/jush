---
status: proposed
---

# A terminated runner leaves its commands to the next

Supersedes: 0174 (A command runs on through a runner update), the part that
a stop of the runner ends its commands: a `SIGTERM` to a runner that is
neither an installation's nor a backend's leaves them.

## Problem

Alex's program runs a `jush-runner` in each of its sandbox containers, which
a service manager on the host keeps up with `jush-runner run --backend …`.
An agent runs a two-minute query in the background. Halfway, the program is
updated, and the service manager restarts the runner with `SIGTERM`, as it
restarts any service. The runner stops the query with itself. The runner
that starts next finds the query's directory without its shell, and the
agent is told the command was lost, with its first 8 lines and no exit
code. A sandbox runs commands of many conversations at once, so no moment
is free of them, and each update loses every one.

A runner already leaves its commands to the next one when it updates
itself, crashes, or loses the channel it was started on: each command's
shell is a process of its own, which goes on, and the next runner takes it
over. Only a signal, the way a service manager restarts a runner, stops
them.

## Decision

`SIGTERM` terminates a runner that is neither an installation's nor a
backend's, such as a program's, and its commands go on for the next runner
of its device, as after the end of its channel. The next runner, of the
same release or a later one, takes them over, and the agent hears their
output and exit code. A command's own `jush` calls wait up to 30 seconds
for the next runner, as they do through an update.

```text
service manager: restart          runner A        runner B
  SIGTERM ------------------------> leaves jobs
                                    exits 0
  start ---------------------------------------->  takes the jobs over
                                                   hello lists them
query's shell: runs on the whole time, its output kept in its job directory
```

What stops them is unchanged otherwise:

- `SIGINT`, as Ctrl-C sends, stops a runner and its commands.
- A runner of an installation, which its user installed and stops, and one
  a backend manages, such as a Cloud's, which ends with its machine, stop
  their commands at `SIGTERM` too. So does the runner that `uninstall`
  runs.
- Revoking the device stops them; a runner that starts and finds a job the
  backend has no command for stops it.

The runners that leave their commands are those of a program, on a
channel or dialing a process or server with `--backend`, and those a
person runs outside an installation, from a build or with
`jush-runner start`: a person who stops one with `kill` and wants its
commands stopped too sends `SIGINT`.

A service manager that signals every process of a service stops the
commands itself: a command's shell is a process of its own, in a session
of its own, but systemd sends its stop to the whole control group unless
the unit says `KillMode=process`, as the installers' unit does. The SDK's
README says to signal the runner's process alone.

`main` asks the registration to stop as before, and cancels
`Options::terminated` first for a `TERM` to a runner that is neither an
installation's (`update::Installed`) nor marked managed (`RunnerInfo::managed`,
which a managed boot and a backend's own runners set). The registration
then ends as `Ending::Terminated`, which leaves the jobs as
`Ending::ChannelEnded` does and exits 0. A runner that drains finishes its
jobs before it ends, also after a `SIGTERM`. The
slot's runner of `bun browse` is stopped with `SIGINT`, so a check leaves
none of its commands running.

## Spike

* **What a runner's end does today.** On 0.2.6371, with a background
  command printing a line a second for 30 seconds: a `SIGTERM` to the
  runner after 8 seconds stopped the command, and the agent was told it was
  lost, with 8 lines. Ending the runner by its channel instead, as a
  program's restart does, left the command running; the next runner
  reattached it, and the agent read all 30 lines and exit code 3.
* **Another release takes over.** A runner of 0.2.6368 left its command,
  and one of 0.2.6371 took it over and reported its 30 lines and exit
  code 3.
* **After the change.** The same command, with `SIGTERM` to a runner a
  program started on its channel and to one dialing a process with
  `--backend`: the next runner reattached it, and the agent read all 30
  lines and exit code 3. `SIGINT` still stopped it, and so did `SIGTERM`
  to a runner marked managed, as a backend's Cloud stand-in starts it. A
  runner draining when `SIGTERM` came finished the command, then ended.

## Prior art

* Docker's [live restore](https://docs.docker.com/engine/daemon/live-restore)
  keeps containers running while the daemon is stopped or restarted, and
  the daemon that starts next reconnects to them; it is off by default.
* GitLab Runner treats `SIGTERM` and `SIGINT` as a forceful shutdown that
  aborts running jobs, and `SIGQUIT` as a graceful one that waits for them;
  its users asked for a graceful stop by default, from systemd and from
  Kubernetes, which send `SIGTERM`
  ([27676](https://gitlab.com/gitlab-org/gitlab-runner/-/issues/27676),
  [4215](https://gitlab.com/gitlab-org/gitlab-runner/-/issues/4215)).
  Jush departs from both: waiting can take hours, as a command may serve
  until it is stopped, and the restart is what the jobs should outlive, as
  Docker's containers outlive the daemon.

## Alternatives

* **Another signal or an option for leaving.** Every service manager and
  container runtime sends `SIGTERM` to stop or restart a service, so a
  program would have to configure its manager to send another, and
  `SIGTERM` would keep losing the commands.
* **Draining.** The runner takes no more commands and waits for the
  running ones before it ends. A service command never ends, and new
  commands wait meanwhile.
* **Leaving at `SIGTERM` for every runner.** A person who stops the
  installed runner of their own machine through its service expects its
  commands to stop with it, and a Cloud's machine ends with its runner.

## Open questions

None.
