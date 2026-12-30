---
status: proposed
---

# A command can switch between background work and a service without restarting

Supersedes: 0073 (A running command keeps its conversation running, and
services count apart) and 0328 (A system button stays once its conversation
has had what it shows), where the call's input fixes the kind forever and
where a window can't lose its last command to another window.

## Problem

Alex opens a preview in a browser. The agent started the preview server as
an ordinary command. The call still waits for it, or the call returned and
now the conversation waits for it. Starting it again as a service breaks
Alex's open connection and loses the server's in-memory changes.

## Decision

**Convert to Service** and **Convert to Background Command** change how
Jush waits for that command. Neither sends a signal to the process. The
command keeps its number, runner job, device, start time, output and readers'
places. Its original call still says what the agent asked for. This is a
Jush service, not a system service.

```text
Expanded command
$ preview
Running for 14s                         Convert to Service

Running > tab menu          Services > tab menu
Convert to Service          Convert to Background Command
End Command                 End Command
Close Tab                   Close Tab
```

The expanded call offers the action even before its command has a tab.
Running and Services offer the action that moves a tab to the other
window. The page moves it on its live update, never by starting a second
tab with a new identity. If the reader is watching the tab, the destination
window shows that tab with its scrollback and reading position. An
unrelated window stays in front. After the command
ends, the last window lists it under Completed, also after reopening the
conversation. A window with neither live nor completed commands has nothing
left to show.

The agent can do the same by command number:

```sh
jush shell service 17 21
jush shell background 17
```

```text
[command 17 is a service]
[command 21 is a service]
[command 17 runs in the background]
```

- Each action names the target, not a toggle. Repeating it doesn't read
  output, release a second call or add another watch. `jush shell status`
  identifies a running service. `--json` includes `service` for each running
  command. An unknown, ended, stopping or not yet started command fails.
  The CLI processes all numbers in order, reports failures on stderr and
  exits 1 if any failed.
- The user and the main agent can convert the independent conversation's
  own commands, on any of its devices. A subagent, a pool worker or a side
  question can't give a command a longer lifetime. In particular, making a
  worker's last command a service could finish its assignment and immediately
  stop that very service. Don't offer or accept the operation there.
- A call still waiting returns its running result now, with its output so
  far and the new kind. Don't restart the quiet period for a new service.
  Stopping the turn afterwards leaves the command running. End Command and
  `jush shell stop` still stop it.
- The conversation no longer waits for a service. Conversion doesn't
  send a message or open a turn. The same end report rules apply as for
  `service: true`: no silence report, no wake on loss, one report on exit
  unless the agent already saw it or stopped the command itself.
- Moving a service to the background makes its conversation wait again,
  even if it started as a service. It doesn't reopen an old call. A new
  silence interval starts now: time spent as a quiet service must not
  immediately wake the agent. New output restarts the interval. Repeating
  the request doesn't.
  An end or loss wakes the agent as for any other background command.

### One operation

```rust
ClientFrame::ShellService { command_id: CommandId, service: bool }
async fn shell_service(&self, command: &CommandId, service: bool) -> Result<(), String>
```

The page sends `shell_service` only on a lane that advertised support in
`opened`. On a change of kind, `shell_output` replaces the base for
`shell_progress`, including if the command ended before the next frame.
An older page that only sets `service` when true needs a reload after a
change back. For a new command, `blockId` identifies the executing call
before its result names the command. A provider can reuse a tool-use ID.
The page and the CLI call the same tree operation. It checks the owner and
the live job, including a stop or an end not yet visible on the page.

The node's session hands the command to the new watch in one synchronous
change. For a foreground call it releases the wait with a running snapshot
and disarms cancellation by that call. Stop and the call take the same
snapshot, once. A late call result can't replace the watch. For a call
that already returned it replaces the existing watch and
withdraws any pending silence report, without reading output. The shell
environment publishes the same command record through its normal page feed.
There is no runner protocol change, stop, relaunch, reattachment or new
output stream.

The session confirms the change through its ordered checkpoint saves.
`CheckpointUpdate` carries the changes of kind until saved. In the
same transaction as the watch, update `running_commands.service` if the
command still runs and set its call's `blocks.left_running` to
`service` or `command`. This works even when the command ends before the
save or the call is still returning. Subsequent writes of the same command
preserve its kind. A saved watch overrides the input when restoring a pending
call. Existing rows need no migration. A failed save is reported, not a
reason to stop the process; the change stays due for the next save.

## Spike

With the conversation schema in SQLite, a foreground and a background
command each kept the same call body and start time when the output was
stored before or after the change was saved, including a repeated change.
Eight more cases switched in both directions and placed the exit at each
save. Each kept the last kind. Looking up the previous kind without naming
the index let SQLite walk the node. `INDEXED BY blocks_by_command` looked up
just that command. The runner client already knows when a job ended before
its output finished saving, so no device round trip is necessary.

## Prior art

- [OpenCode](https://github.com/anomalyco/opencode/blob/dev/packages/core/src/job.ts#L585-L615)
  updates the existing job, releases its wait and leaves a repeated request
  alone. [Gemini CLI](https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/services/executionLifecycleService.ts#L475-L520)
  resolves the pending result with the current output and retains the active
  execution. Both move work to the background. Jush already has background
  work. A service also stops counting as unfinished work.
- [fish](https://github.com/fish-shell/fish-shell/blob/master/src/builtins/bg.rs#L8-L42)
  changes an existing job's foreground status. Jush has no suspended process
  to resume. Like moving an existing browser tab to another window, the
  action belongs to the item, not to a dialog to create a replacement.

## Alternatives

- **Start the script again with `service: true`.** This breaks existing
  connections, can repeat side effects and may fail to reclaim the port.
- **Move only the tab.** The conversation still waits, silence can still
  wake the agent, and the next load undoes the change.
- **Transfer ownership to another agent.** This changes who can read and
  stop the command and who gets its exit. It isn't a change of kind.

## Open questions

None.
