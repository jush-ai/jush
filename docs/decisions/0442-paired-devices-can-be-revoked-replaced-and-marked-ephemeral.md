---
status: accepted
---

# Paired devices can be revoked, replaced, and marked ephemeral

## Problem

Alex runs build and GPU jobs on short-lived cloud VMs alongside a permanent
workstation. Three gaps force workarounds outside Jush:

1. **No remote CLI revocation.** When a disposable VM (`build-worker`) is
   destroyed externally, `jush-runner uninstall` can no longer run inside it,
   and `jush device` has no command to revoke it. The dead machine stays listed
   as `offline` until Alex removes it manually in Settings › Devices.
2. **No in-place replacement.** When a recurring VM (`gpu-box`) is recycled or
   a laptop is upgraded, pairing the new machine creates a new `DeviceId` with
   the VM's random hostname. Every conversation, project, and port forward
   pointing at `gpu-box` stays stranded on the offline record unless moved one
   by one, tempting agents to copy `~/.jush/runner/runner-token` across hosts.
3. **Disposable devices linger when a VM disappears.** A worker VM paired for a
   short job stays in the device list indefinitely if its host is preempted
   before cleanup runs.

## Decision

Extend paired device lifecycle with three capabilities that share Jush's
existing `revoke` and `pair` vocabulary: CLI revocation, in-place replacement
(CLI and Settings), and ephemeral auto-revocation after a device stays offline.

### What the model reads

* `jush device revoke <device>`: revokes a paired device by name or id from
  `jush device list`, whether online or offline, through the same revocation
  path as Settings › Devices. Its projects go with it while their files and
  conversations stay; if its runner is connected, the runner removes itself.
  Refused for the Cloud, for this conversation's primary device or the device
  running the command (move or run elsewhere first so the command does not
  terminate the runner serving it), for ambiguous device names (use the id
  from `jush device list`), and for subagents and side questions.
* `jush device pair <code> [--replace <device>] [--ephemeral]`:
  * Without flags, creates a new paired device and attaches it, as today.
  * `--replace <device>` binds the waiting runner into the existing paired
    device's slot. The device keeps its `id`, `name`, `route`, projects,
    conversations, attachments, and port forwards. Its token is rotated, its
    cached `installed` artifacts, storage report, workflows, worktrees, badge
    number, and machine facts are replaced by the new runner's report, and if
    the previous runner is still connected it is sent a revocation with an empty
    project list so it cleanly removes itself without claiming projects were
    deleted. Refused for the Cloud, for the device running the command, for
    ambiguous device names, and for subagents and side questions; validated
    before consuming `<code>`.
  * `--ephemeral` marks the paired device (new or replaced) as ephemeral. While
    connected it works like any paired device; once offline continuously for
    10 minutes it is revoked automatically. Reconnecting before 10 minutes
    cancels the timer.
* `jush device list` and `jush device show` include `ephemeral` (boolean in
  JSON, marked in text) while keeping `status` unchanged (`online`, `updating`,
  `offline`, or `stopped`).
* The `device` group's capability index entry reads:
  `Devices and their machines: list, show, stream bytes between two, attach, detach, move where you work, forward ports, pair, revoke.`

### What the user sees

In Settings › Devices › `<device>`, a paired device's bottom action group adds
**Replace…** above **Revoke…**, and an ephemeral device shows an **Ephemeral**
row in its Device group and an `Ephemeral` marker in the device list's
description:

```text
  Device
    Name              gpu-box                                  [ Rename… ]
    System            Linux · Ubuntu 24.04
    Runner            Up to date
    Lifecycle         Ephemeral · Revoked after 10 min offline
    Paired            Dec 21, 2026

  ------------------------------------------------------------------------
    Replace this device                                        [ Replace… ]
    Revoke this device                                         [ Revoke…  ]
```

Choosing **Replace…** opens the existing `DevicePairingDialog` (setup command →
pairing code → done) titled `Replace “gpu-box”`. Its setup hint states that the
new computer takes this device's place, keeps its name, projects, and
conversations, and removes the previous runner if connected. The **Add Device**
dialog does not add an Ephemeral checkbox so a user pairing a personal laptop
in Settings cannot accidentally enable auto-revocation.

`web` and `web-gallery` stay synchronized: `SettingsDevicePage`,
`SettingsDevices`, and `DevicePairingDialog` specimens show the Replace flow
and ephemeral device state.

### The design to build from

#### Protocol and HTTP API

Extend `Claim` and `DeviceDto` in `crates/web-api-protocol/src/devices.rs`:

```rust
pub struct Claim {
    #[garde(length(chars, min = 1))]
    pub code: String,
    /// Replace this paired device in place instead of creating a new one.
    #[serde(default)]
    pub replace: Option<DeviceId>,
    /// Revoke the device automatically after staying offline past the grace window.
    #[serde(default)]
    pub ephemeral: bool,
}
```

`DeviceDto` adds `#[serde(default)] pub ephemeral: bool`. `POST /api/devices/claim` stays the
single claim endpoint:

* When `replace` is `None`: creates a new `DeviceKind::User` device with
  `ephemeral`.
* When `replace` is `Some(id)`: verifies `id` exists, belongs to the caller,
  and has `kind == DeviceKind::User` (otherwise returns `404 device_not_found`
  or `409 device_managed` without consuming the pairing code), then replaces it
  in place.

#### Database and migration

Add `ephemeral INTEGER NOT NULL DEFAULT 0 CHECK (ephemeral IN (0, 1))` to
`devices` in `crates/backend-database/src/schema/control.sql` with a control
schema migration.

In `crates/backend-database/src/devices.rs`:

* `create_device` takes `ephemeral: bool`.
* `replace_device(user, device, platform, token_hash, ephemeral)` runs in one
  transaction: verifies ownership and `kind = 'user'`, snapshots the prior row
  (including `token_hash`, `mark_number`, and `storage`) for rollback, updates
  `token_hash`, `platform`, `claimed_at = now`, `last_seen_at = NULL`,
  `installed = '[]'`, `os = NULL`, `runner_version = NULL`,
  `runner_instance = NULL`, `mark_number = NULL`, `hardware = NULL`,
  `elevation = NULL`, `autostart_unavailable = NULL`, `storage = NULL`,
  `ephemeral`, and preserves `id`, `name`, `route`, and `home` (keeping `home`
  non-null so `set_device_runner` does not treat the replacement as a
  pre-migration device and still bumps `conversations.context_version` when the
  new runner reports a changed `os` or `home`).
* `restore_replaced_device(snapshot, expected_token_hash)` restores the prior
  row only if `token_hash` still matches `expected_token_hash`, used when the
  waiting runner disconnects before receiving `Inbound::Claimed`.
* `clear_replaced_device_state(device)` clears `running_jobs` (returning their
  `ConversationId`s), `device_workflows`, and `directory_worktrees` in one
  transaction once replacement commits.
* `ephemeral_devices(user)` and `owners_of_ephemeral_devices()` let startup
  schedule or reap offline ephemeral devices that outlived a backend restart.

#### Replacement handover without races

In `crates/backend-runners/src/devices.rs`, track pending `Inbound::Revoked`
frames per specific `Link` (`Vec<(Link, Vec<String>)>`) with bounded farewell
write timeouts so a newly bound connection on a replaced slot never consumes
its predecessor's revocation, back-to-back revocations never overwrite each
other, and a stalled TCP peer never hangs `settled()`.

On `Shard`, a per-device `KeyedSerialGate<DeviceId>` (`device_gates`) serializes
runner reconnection (`adopt_runner`, which re-verifies the presented token hash
under the gate), in-place replacement (`adopt_claimed`), manual revocation
(`revoke_device`), and ephemeral auto-revocation (`ephemeral_expiry_timer`).

In `crates/backend-runners/src/claims.rs` and
`crates/backend-user-shard/src/shard/adoption.rs`:

1. `PendingClaims::claim` rate-limits attempts, validates `replace` before
   consuming the pairing code, and hands `ClaimGrant { user, options, bound }`
   to the waiting runner's independent socket task so cancelling an HTTP or CLI
   request mid-flight cannot abort DB handover or rollback.
2. Inside `Shard::adopt_claimed` (under `device_gates` when replacing):
   * Perform `replace_device` (or `create_device`), draw a fresh session number
     without altering any live session, and send `Inbound::Claimed` to the new
     socket *before* touching any previous connection.
   * If `send` fails, call `restore_replaced_device` (re-arming ephemeral
     expiry if the restored device was ephemeral and offline) or `delete_device`
     and return `UnknownCode`.
3. Delivering `Inbound::Claimed` is the irreversible commit point (never rolled
   back afterwards, even during shard shutdown). If replacing:
   * Call `revoke_for_replacement`: queues `Inbound::Revoked { projects: [] }`
     for the superseded link, calls `DeviceJobs::lose_all` (never
     `lose_for_good`, which would permanently mark the reused slot gone), ends
     the old session, and clears update state.
   * Await `settled(&device.id)` so the superseded driver finishes tearing down
     its pipes and link before starting the new session.
   * Call `clear_replaced_device_state` and `self.take_up(running)` so orphaned
     commands settle as lost immediately.
4. Call `session.begin_numbered`, `self.bind` (which runs `set_device_runner`,
   assigns a collision-free `mark_number`, bumps `context_version` if `os` or
   `home` changed, and cancels any ephemeral expiry timer), notify plugins via
   `package_lost(..., Lost::Every)`, refresh the DTO, answer `bound`, and drop
   the gate before serving the socket.

#### Ephemeral offline expiry

`EPHEMERAL_OFFLINE_GRACE = Duration::from_secs(10 * 60)` (10 minutes). This
fixed bound exists so dead disposable VMs do not accumulate forever while
surviving transient network drops, runner self-updates, and quick VM restarts.

In `crates/backend-user-shard/src/shard/adoption.rs`, track one
generation-stamped `AbortOnDropHandle<()>` per ephemeral device:

* **Cancel** only after `bind()` succeeds (never earlier on socket accept).
* **Schedule** when an ephemeral device goes offline (after `serving.serve`
  ends without being superseded by a newer connection) and when a shard starts
  for any persisted offline ephemeral device using `max(grace - (now -
  COALESCE(last_seen_at, claimed_at)), RETURN_GRACE, returning)` so an ephemeral
  device that was online continuously before an unclean backend crash always
  has at least `RETURN_GRACE` (30 s, 3× the runner's 10 s max reconnect
  backoff) after the listener opens to reconnect.
* **Fire**: acquire `device_gates`, verify the generation still matches,
  `!self.devices().connected(&id)`, `self.devices().returning(&id).is_none()`,
  and DB `ephemeral == true`, then revoke atomically while holding the gate.
  Transient storage errors retry after a 30 s backoff instead of dropping the
  timer.
* On backend startup (`crates/backend/src/backend.rs`), run
  `start_ephemeral_expiry` after `listening.open(...)` so reconnecting runners
  can reach the backend before startup grace timers expire.

#### CLI (`crates/backend-device-access`)

* Add `revoke_device(&self, device: DeviceId)` to `DeviceShard` and wire
  `jush device revoke <device>` (main agent only; refuses Cloud and the
  conversation's current primary device).
* Extend `PairArgs` with `replace: Option<String>` and `ephemeral: bool`
  (resolving `replace` by name or id via `resolve_device`; `--replace` is
  refused for subagents and side questions). Attach the device if not already
  primary or attached.

#### Compatibility with older runners, pages, and data

* **Older runners**: no wire protocol change. An online superseded runner
  already handles `Inbound::Revoked { projects: [] }` by cleanly removing
  itself (`Ending::Removed`), and an offline superseded runner that later
  reconnects with its rotated token already receives
  `HelloErrorCode::UnknownDevice` and exits 0 without retrying.
* **Older pages**: `Claim.replace` and `Claim.ephemeral` default to `None` and
  `false`; existing `POST /api/devices/claim` requests work unchanged.
* **Existing databases**: migration adds `ephemeral DEFAULT 0`, leaving all
  existing devices persistent.

## Spike

None: `revoke_device`, `Inbound::Revoked`, `HelloErrorCode::UnknownDevice`,
`set_device_runner`'s `context_version` update, and `AbortOnDropHandle` expiry
timers already exist in the backend and runner.

## Prior art

* **GitHub Actions Runner**
  ([`ConfigurationManager.cs`](https://github.com/actions/runner/blob/main/src/Runner.Listener/Configuration/ConfigurationManager.cs)):
  `--replace` updates an existing runner registration in place
  (`ReplaceRunnerAsync`), rotating its key while preserving its slot;
  `--ephemeral` registers a single-job runner that deregisters on exit. Jush
  departs by requiring an explicit `--replace <device>` target instead of
  silently matching by hostname (cloud VMs often boot with random or generic
  hostnames), and by keeping ephemeral devices alive across multiple commands
  until they remain offline for the grace window.
* **Tailscale and Headscale**
  ([`hscontrol/db/node.go`](https://github.com/juanfont/headscale/blob/main/hscontrol/db/node.go),
  [`hscontrol/poll.go`](https://github.com/juanfont/headscale/blob/main/hscontrol/poll.go),
  PRs [#3383](https://github.com/juanfont/headscale/pull/3383) and
  [#3539](https://github.com/juanfont/headscale/pull/3539)): ephemeral nodes are
  collected by a generation-stamped inactivity timer after disconnecting; PR
  #3383 cancels collection only after connection succeeds, and PR #3539 checks
  that no live session exists before deleting. Jush adopts both invariants,
  shortens Headscale's 30-minute default to 10 minutes for faster cleanup of
  disposable workers, and schedules persisted offline ephemeral devices on
  backend startup.

## Alternatives

* **Copy `runner-token` and `runner.json` onto replacement VMs**: leaks a
  long-lived device secret onto another host, leaves no audit trail, and fails
  if the old runner still answers ping during proactive rotation.
* **Add `jush device remove` alongside Settings' `Revoke`**: introduces two
  names for the same operation, violating one concept, one name.
* **Auto-replace by matching hostname on `jush device pair`**: risks
  overwriting an unrelated machine when two hosts share a default hostname.
* **Expose an Ephemeral checkbox in Web UI Add Device**: makes it too easy to
  mark a personal laptop ephemeral and lose its pairing after closing the lid.

## Open questions

None.
