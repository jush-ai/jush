---
status: accepted
---

# A change watch runs with its agent's commands

## Problem

Alex's conversation *Ship the checkout* runs on a Mac with a Linux build
machine, `build-box`, attached, and several subagents working in parallel.
The agent wants a `--watch` schedule that wakes it only when a subagent's
command runs past 5 minutes, or when a file on `build-box` changes:

```text
$ jush schedule create --name "Stuck subagents" --every 1m \
    --watch "jush agent list --json | python3 check_stuck.py" <<'EOF'
A subagent's command has been running past 5 minutes. Check on it.
EOF
```

The command works when the agent tests it in its own shell. When the
schedule runs it, `jush` fails with `jush: command not found`. Neither
`jush agent list` nor `jush device shell build-box ...` runs inside a
`--watch` command, even though `jush schedule create --help` tells the
model the command runs "where your commands run, in your directory, as your
shell runs it".

The runner creates a job's `jush` builtin, its `PATH` alias directory,
`JUSH_CONTEXT_ID` and `JUSH_RUNNER_ENDPOINT` only when the backend starts
the job with a command manifest (`EnvironmentOptions::commands`). Change
watches still build `EnvironmentOptions` with `commands: None`, a dummy
node name `"schedule"` that is not registered in `CommandRouter`, and
`CommandCaller::User {}` — a leftover from before 0083, when an automation
could target a bare device with no conversation. As a result, a subagent's
watch also gets the conversation's main scratch directory instead of its
own `agent-<n>` folder.

To work around the missing `jush` command, agents resort to starting a
long-lived background polling loop in their own shell to write a status
file, or installing a system cron job on another machine to call a URL
schedule.

## Decision

A change watch runs with the declared `jush` commands, caller identity and
scratch directory of the agent that owns its schedule.

### What the model reads

`jush schedule create --help` already says `--watch` runs "where your
commands run, in your directory, as your shell runs it." No change to its
words is needed: the behavior now matches what the help promises.

### Rules

* **Commands.** A watch runs with the `CommandSet` and manifest of the
  agent that owns its schedule: the main agent (`schedule.agent` is none)
  or the subagent that created it, with that agent's `can_spawn_subagents`
  right and the user's currently enabled plugins.
* **Identity and scratch.** The job's `JobCaller::node` is that agent's
  node id, `JobCaller::turn` stays `None` (no model turn is running), and
  `CommandContext::caller` is `CommandCaller::agent(number)` (0 for the
  main agent, the subagent's number for a subagent). `$JUSH_SCRATCH` in a
  subagent's watch is that subagent's own scratch folder, and `jush`
  commands that inspect the caller (such as `jush conversation history`,
  `jush device move`, `jush pin` and `jush schedule create`) see the
  schedule's owning agent.
* **Idle or restarted conversations.** If a watch calls a command that
  reads the conversation's live agent tree (`jush agent ...`, `jush shell
  ...`, or `jush conversation send` / `new`), and the tree is not open in
  memory (evicted while idle or after a backend restart), the command
  restores the tree on demand, as a wake or a resumed job already does, and
  the idle rule evicts it again once quiescent. Watches that never call a
  tree command do not open the tree.
* **Ended subagent's device.** When an ended subagent's watch runs on a
  device that only that subagent worked on (0421), the backend admits `jush`
  RPC calls from that watch while the check is running, and stops admitting
  them as soon as the check ends so a background process left behind on a
  detached device still cannot call back.
* **Timeout and isolation.** The 60-second limit on a watch check stays, so
  a command that waits for user input (such as `jush credentials request`)
  times out and fails the check rather than hanging. Watch jobs still keep
  no turn `CommandKeeper`, so they do not appear in a turn's transcript or
  Changes list.

### The design to build from

* `AgentServer::commands_for(&self, root: &NodeId, node: &NodeId, can_spawn: bool) -> Result<Rc<CommandSet>, String>`
  returns the live node's `CommandSet` when `node` is open, and otherwise
  builds it from the server's current `toolset()` and
  `runtime_commands(&toolset.commands, can_spawn)`. One owner builds every
  agent's command set.
* `watch.rs` resolves the owning agent of `schedule`:
  * Main agent (`schedule.agent` is `None`): node = `root_of(&conversation)`,
    number = `0`, `can_spawn = true`.
  * Subagent (`schedule.agent` is `Some(node)`): reads `node_record` from
    the conversation database (already read for `placement`) for `number`,
    `can_spawn_subagents`, and `placement`. If the record is missing, falls
    back to `number = 0`, `can_spawn = false`.
* Before starting the watch job:
  * It fetches `commands` from `AgentServer::commands_for` (returning the
    live node's `Rc<CommandSet>` when open, or the server's current toolset
    when not).
  * If `shard.commands().registered(node.as_str(), &conversation)` already
    holds that same `CommandSet` (`Rc::ptr_eq`), the watch holds a clone of
    that `CommandRegistration` and reuses its `CommandSelection`.
  * If an existing watch-only registration on a non-live node holds an
    older `CommandSet` (because plugins changed while an earlier watch ran),
    it rebuilds `CommandSelection` and refreshes the registration with
    `registration.replace`. Otherwise it registers a new
    `CommandRegistration` and holds it until `environment.dispose_all().await`
    finishes.
  * In `ShardShellEnvironments::create` (`crates/backend-device-access/src/shells.rs`),
    `registration.replace` ensures a newly opened agent shell always
    installs its own command set over any temporary watch registration.
* Each watch check takes a unique `JobCaller::tool_use_id`
  (`watch-<uuid>`). `EnvironmentOptions::commands` is set to
  `Some(selection)`, `ExecRequest::caller.node` is the owning agent's
  `NodeId`, and `command_context` receives `CommandCaller::agent(number)`.
* `Shard::schedules` records `(conversation, device, node, tool_use_id)` of
  each active watch check for the duration of `run_command` (cleared on
  drop). `LinkPolicy::admit_call`
  (`crates/backend-user-shard/src/shard/policy.rs`) accepts a call on
  `self.device` when the device is in `conversation_devices` OR the call
  belongs to that exact active check (`turn.is_none()` and its unique
  `tool_use_id` is active), so a background process left behind by a
  previous check cannot regain RPC access when a later check starts.
* `AgentServer::ready_tree` acquires the conversation's `opening` gate so
  callers wait for any open or restore in flight to finish before reading
  the tree. `Shard::ensure_tree_for_call`
  (`crates/backend-user-shard/src/conversation/lane.rs`) awaits
  `ready_tree`, and when no tree is open spawns `restore_tree_under_gate`
  onto `tree_openers` using `ActivityGate::try_enter` (so a running watch
  never deadlocks behind a waiting deletion reservation and a canceled RPC
  never drops an open mid-flight after publication). `LinkPolicy::dispatch`
  (for `jush agent` and `jush shell`) and `organize::sender_of` (for `jush
  conversation send` and `new`) call `ensure_tree_for_call`; `sender_of`
  also falls back to the stored `NodeRecord` when an ended subagent's watch
  (`turn.is_none()`) sends or starts a conversation.
* No schema, wire or runner change is required: runners already create the
  full command execution context whenever `JobStart::commands` carries a
  manifest.

## Spike

None: every runner mechanism (`ExecutionContext`, `aliases`,
`JUSH_CONTEXT_ID`, `JUSH_RUNNER_ENDPOINT`, `jush` shell builtin) and
backend mechanism (`CommandRouter`, `CommandCatalog`, `AgentServer::restore`)
already exist and are used by every agent shell and by `jush device shell`.

## Prior art

* **GitHub Actions** runs `schedule` workflows with the same runner tools,
  `gh` CLI and `GITHUB_TOKEN` environment as event-triggered workflows in
  that repository
  ([Events that trigger workflows: `schedule`](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#schedule)).
* **systemd user timers** run units under the user's service manager with
  the user session's environment and sockets, avoiding the classic
  `crontab(5)` pitfall where commands that work in an interactive shell
  fail with `command not found` because cron strips `PATH` and session
  variables
  ([`systemd.timer(5)`](https://www.freedesktop.org/software/systemd/man/latest/systemd.timer.html)).

## Alternatives

* **Document that `--watch` has no `jush` and leave `commands: None`.**
  Avoids backend RPC from watch checks, but breaks the promise of "as your
  shell runs it" and forces agents into fragile workarounds (forever-running
  shell loops writing temp files, or OS-level cron jobs calling webhooks)
  whenever a watch needs to inspect subagents, attached devices or
  conversations.
* **Expose only a read-only subset of `jush` commands in watches.** Adds a
  second command manifest and a second policy surface to maintain, and still
  leaves surprises whenever a legitimate watch command (such as `jush
  browser` or `jush file`) is omitted. The agent that created the `--watch`
  already had its full `CommandSet` and can already run arbitrary shell
  commands on the device every interval.
* **Reject `jush agent` / `jush shell` when the tree is closed instead of
  restoring on demand.** A watch polling `jush agent list` on an idle
  conversation would suddenly change output from a JSON list to an error
  after 10 minutes of idleness or a backend restart, triggering a false
  wake.

## Open questions

None.
