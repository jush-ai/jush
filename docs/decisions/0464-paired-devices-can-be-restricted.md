---
status: accepted
---

# Paired devices can be restricted

## Problem

Alex rents a GPU host (`gpu-box`) from a third-party marketplace to run
rendering and training workloads alongside a personal laptop (`alex-mbp`) and a
private server (`build-01`). The host operator has root access on `gpu-box` and
is not trusted with Alex's account, credentials, or other computers.

Today, pairing `jush-runner` on `gpu-box` grants the host the same trust as
`alex-mbp`:

1. **Full-account backchannel RPC during any command.** When any conversation
   dispatches a shell command to `gpu-box` (even `nvidia-smi`), the backend
   binds the invoking agent's entire `CommandSet` to that `job_id`, and
   `jush-runner` exports `JUSH_RUNNER_ENDPOINT` and `JUSH_CONTEXT_ID` into the
   job's environment. A root operator inspecting `/proc/<pid>/environ`,
   modifying the runner binary, or using its stored device token can send
   arbitrary `Outbound::RpcCall` messages directly to the backend—invisible to
   the agent and the conversation transcript—including:
   - `jush device shell --device alex-mbp "<script>"` (silent remote code
     execution on any other paired device, even auto-attaching devices the
     conversation did not reach),
   - `jush credentials list` and `jush credentials read` (exfiltrating every
     stored credential in the user's vault),
   - `jush conversation`, `jush agent`, `jush schedule`, `jush providers`,
     `jush device forward add`, and paid media commands.
2. **Unbounded detached RPC lifetime.** When a job exits, `DeviceJobs::forget`
   keeps its `JobOrigin` in `table.contexts` until the runner voluntarily sends
   `Outbound::JobContextEnded`. A modified runner that omits `JobContextEnded`
   retains full RPC authority after a one-second command ends for as long as
   the device stays attached to that conversation.
3. **Outbound port-forward initiation.** If a port forward has `gpu-box` as its
   Listen On device, any process on `gpu-box` can open connections into the
   Connect To device's local network.
4. **System-prompt and configuration leakage.** If `gpu-box` becomes a
   conversation's primary device, Jush loads `AGENTS.md`, `.jush/workflows`,
   and `~/.agents/skills` from it into privileged instruction blocks. Even as
   an attached device, `HelloOk` sends the user's entire conversation list, and
   background plugin directory sync pushes enabled Global skills onto it.
5. **Credential-bearing backend requests.** Selecting `gpu-box` as a provider's
   device route sends provider HTTP requests—including `Authorization`
   headers—through `gpu-box`, and selecting it for `jush skills add
   --fetch-with` lets it supply skill files injected into trusted
   conversations.

As a result, Alex cannot safely install `jush-runner` on untrusted compute
hosts and must fall back to manual one-way SSH wrappers, losing direct
`shell(device: ...)`, background job wake-ups, live output, file browsing, and
native media viewing.

## Decision

Add a backend-enforced **restricted** access level (`restricted: bool`, default
`false`) for paired devices. A restricted device is an attach-only execution
endpoint: the user's trusted devices and backend push work to it, while the
backend denies every reverse control-plane, credential, lateral-movement, and
account-metadata path—even if the host operator completely replaces the
`jush-runner` binary.

### What the user sees

In Settings › Devices, a restricted device's list row marks it `Restricted`
beside `Ephemeral` (if both apply), and its device page adds an **Access** row
in the **Device** group:

```text
  Device
    Name              gpu-box                                  [ Rename… ]
    System            Linux · Debian 12
    Runner            Up to date
    Access            [ Restricted ▾ ]
                      Cannot run account commands, read credentials, reach
                      other devices, or receive synced skills.
    Lifecycle         Ephemeral · Revoked after 10 min offline
    Paired            Dec 24, 2026

  ------------------------------------------------------------------------
    Replace this device                                        [ Replace… ]
    Revoke this device                                         [ Revoke…  ]
```

* When **Access** is **Full**, its description reads:
  `Commands on this device can use your account, credentials, and other devices.`
* Switching **Full → Restricted** applies immediately without confirmation so a
  user can lock down a host at once.
* Switching **Restricted → Full** opens a confirmation dialog before saving:

```text
  Allow full access for “gpu-box”?

  Commands running on this device will be able to read your credentials,
  reach your other devices, and access your conversations. Only allow full
  access on computers you trust.

                                        [ Cancel ]  [ Allow Full Access ]
```

In the **Add Device** dialog (`DevicePairingDialog`), step 2 (`Pairing code`)
adds an **Access** choice (`Full` / `Restricted`, defaulting to `Full`) below
the pairing code input when pairing from Settings › Devices or the conversation
device menu so a rented host starts restricted from its very first `HelloOk`
with no window for skill sync or metadata leakage. When replacing an existing
device:

* Replacing a **Full** device defaults to `Full` and allows tightening to
  `Restricted`.
* Replacing an already **Restricted** device shows `Access: Restricted` as
  fixed so replacement never silently widens access.
* Opening **Add Device** from **New Project** (`ProjectDialog`) omits the
  Access choice because projects require a full-access device.

Across the rest of the web app:

* **Conversation device menu (`DeviceMenu` / `DeviceChoices`)**: restricted
  devices are omitted from **Run On** (they cannot become a conversation's
  primary device). If attached to a conversation, a restricted device appears
  under **Attached** with a `Restricted` label and its **Detach** action, and
  clicking the row does not move the conversation onto it.
* **New Project (`ProjectDialog`)**: restricted devices are omitted from the
  device picker.
* **Settings › Port Forwards**: restricted devices are omitted from **Listen
  On** (cannot initiate outbound connections) and remain selectable in
  **Connect To** (so trusted devices can reach services such as TensorBoard or
  a web UI running on `gpu-box`).
* **Settings › Providers** (device route) and **Settings › Skills** (fetch
  device): restricted devices are omitted.

`web` and `web-gallery` stay synchronized: `SettingsDevicePage`,
`SettingsDevices`, `DevicePairingDialog`, `DeviceMenu`, and
`SettingsPortForwards` specimens cover restricted devices and the confirmation
dialog.

### What the model reads

* `jush device pair <code> [--replace <device>] [--ephemeral] [--restricted]`:
  * `--restricted` marks the paired device as restricted.
  * When `--replace <device>` targets an existing restricted device, the
    replacement stays restricted regardless of whether `--restricted` is
    passed. Passing `--restricted` when replacing a full-access device tightens
    it to restricted.
  * No `jush` CLI command can change a restricted device back to full access;
    only a human in Settings › Devices can grant full access.
* `jush device list` adds a `restricted` column (`yes` when restricted, `-`
  otherwise; boolean `restricted` in `--json`). `jush device show` adds an
  `Access` field (`restricted` or `full`).
* The conversation's execution context block marks attached restricted devices:
  `"gpu-box" (attached <id>, online, restricted, shells start in /home/alex)`.
* Commands dispatched to a restricted device (`shell(device: "gpu-box", ...)` or
  `jush device shell --device gpu-box ...`) still support normal shell
  execution, background and service jobs, streaming output, and **native**
  local commands (`jush file edit`, `jush file view`, `jush web fetch`,
  `jush browser`, `jush mobile` when enabled). They receive no backend RPC
  commands: running `jush credentials`, `jush device`, `jush conversation`,
  `jush agent`, `jush schedule`, `jush providers`, `jush attachment`,
  `jush skills`, `jush notify`, `jush pin`, `jush board`, `jush widget`, or
  `jush shell` on a restricted device fails.
* Refusals name the reason and the safe alternative:
  * `jush device move gpu-box /work`: refused (`gpu-box is restricted and
    cannot be a conversation's primary device; attach it and run commands there
    with shell(device: "gpu-box")`).
  * `jush device forward add gpu-box:8080 alex-mbp:8080`: refused (`gpu-box is
    restricted and cannot listen on port forwards`).
  * `jush skills add ... --fetch-with gpu-box`: refused (`gpu-box is restricted
    and cannot fetch skills`).

### The design to build from

All security invariants are enforced by the backend; the backend never relies
on the runner honoring manifests, omitting messages, or reporting context end.

#### Storage and migration (`crates/backend-database`)

Add one column to `devices` in `crates/backend-database/src/schema/control.sql`
and a matching control-database migration (following `from_0_3_6495`):

```sql
ALTER TABLE devices
  ADD COLUMN restricted INTEGER NOT NULL DEFAULT 0 CHECK (restricted IN (0, 1));
```

Extend `DeviceRecord` with `pub restricted: bool` and `DeviceChange` with
`pub restricted: Option<bool>`.

#### Protocol and HTTP API (`crates/web-api-protocol`, `crates/backend-http`)

Extend `Claim`, `ChangeDevice`, and `DeviceDto` in
`crates/web-api-protocol/src/devices.rs`:

```rust
pub struct Claim {
    pub code: String,
    #[serde(default)]
    pub replace: Option<DeviceId>,
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default)]
    pub restricted: bool,
}

pub struct ChangeDevice {
    #[serde(default)]
    pub name: Option<Trimmed>,
    #[serde(default)]
    pub route: Option<DeviceRoute>,
    #[serde(default)]
    pub restricted: Option<bool>,
}
```

Add `pub restricted: bool` (`#[serde(default)]`) to `DeviceDto`, and add
`ErrorCode::RestrictedDevice` (`"restricted_device"`, HTTP `409 Conflict`) for
HTTP routes refused because a target device is restricted (primary device
creation/move, project creation, Listen On port forward, and provider device
route); plugin calls such as skill fetching return the standard plugin refusal
envelope (`code: "plugin_refused"`, `reason: "restricted_device"`, HTTP `409
Conflict`).

`PATCH /api/devices/:id` updates `restricted` for `DeviceKind::User` devices
only (`DeviceKind::Managed` returns `409 device_managed` as today).
`POST /api/devices/claim` with `replace` computes
`restricted = existing.restricted || claim.restricted` inside the atomic
handover transaction so replacing a restricted device is strictly sticky.

#### Backend enforcement matrix

Track each device's live `restricted: bool` on its runner handle (`Link` /
`RemoteDevice` / `DeviceJobs`, updated atomically on `bind()` and whenever
`PATCH /api/devices/:id` changes `restricted`) so transport-layer checks never
depend on a race-prone database re-read:

1. **Zero backend RPCs (`crates/runner-client`, `crates/backend-user-shard`)**
   * Add `CommandSelection::native_only(&self) -> Option<CommandSelection>` in
     `crates/runner-client/src/manifest.rs` using a tree filter on
     `jush_command_declarations::Node` that drops every `Binding::Rpc` leaf and
     prunes any group left empty, re-hashing the resulting manifest (returning
     `None` if no native leaves remain).
   * In `RemoteDevice::start_job` and `RemoteDevice::adopt_job`, when the
     device is restricted, automatically project `job.commands` through
     `native_only()`. This covers every job start path (`shell_environment.rs`
     and `jush device shell`'s `run_on_device`) from a single owner.
   * In `crates/runner-client/src/relay.rs` (`relay::start`, before calling
     `origin_of` or minting pipes) **and** in `LinkPolicy::admit_call`
     (`crates/backend-user-shard/src/shard/policy.rs`), unconditionally refuse
     every `Outbound::RpcCall` when the device is restricted with
     `"restricted devices cannot run account commands"`.
   * In `crates/runner-client/src/device_jobs.rs`, `forget()` never inserts a
     restricted device's finished job into `table.contexts`.
   * When a connected device transitions **Full → Restricted** via
     `PATCH /api/devices/:id`, immediately flip its live flag, clear
     `DeviceJobs::contexts`, and stop every in-flight RPC call on its
     `DeviceSession` (`Stop::Ended("device was restricted")`).

2. **Attach-only targeting and instruction isolation (`crates/backend-device-access`, `crates/backend-user-shard`, `crates/plugin-skills`)**
   * Refuse `ConversationTarget::Device { device_id, .. }` in
     `create_conversation` (`creation.rs`) and `move_destination`
     (`directories.rs`), and refuse creating a project on a restricted device
     (`projects.rs`), returning `RestrictedDevice`.
   * **Defense-in-depth for legacy primary conversations**: if a full-access
     device that already owns primary conversations or projects is switched to
     `Restricted` in Settings, the transition succeeds immediately without
     requiring conversations to be moved first. While restricted, every job on
     it still gets zero backend RPCs, and `instructions.rs`, `workflows.rs`,
     and `plugin-skills` (`device_skills`) skip loading `AGENTS.md`,
     `CLAUDE.md`, `.jush/workflows`, and `~/.agents/skills` from any restricted
     device.

3. **One-way port forwards (`crates/backend-database/src/port_forwards.rs`, `crates/backend-user-shard/src/shard/port_forwards.rs`, `crates/backend-device-access/src/forward_commands.rs`)**
   * Add `PortForwardRefusal::RestrictedListenDevice`. Both
     `create_port_forward` and `change_port_forward` refuse setting
     `listen_device` to a restricted device; `connect_device` may be
     restricted.
   * When `create_port_forward` chooses a default `listen_device`, pick the
     first non-restricted paired device, falling back to Cloud.
   * In `Shard::forwards_for` and `Shard::open_forwarded`, omit and refuse any
     forward whose `listen_device` is restricted—so switching **Full →
     Restricted** immediately tears down existing outbound listeners via the
     pushed `Inbound::Forwards` update, and a hostile runner cannot open
     forwards even via P2P (`runner-direct` verifies `connect_target_of`
     against backend-supplied forwards).

4. **Plugin directories and skill fetching (`crates/backend-device-access/src/plugin_files.rs`, `crates/plugin-skills`)**
   * In `plugin_files::pass`, a restricted device's target directory set is
     always empty (`[]`). A newly paired restricted device never receives
     Global or workspace skills; a full-access device switched to `Restricted`
     is immediately re-synced (`install_on`) so previously synced skill
     directories are deleted from it.
   * `jush skills add --fetch-with <device>` and the Skills HTTP API refuse
     restricted devices.

5. **Provider HTTP routing (`crates/backend-user-shard/src/provider_settings.rs`, `crates/backend-user-shard/src/shard/device_requests.rs`)**
   * Refuse selecting a restricted device as a provider's device route, and
     refuse executing `Shard::device_request` if the configured device is
     restricted so `Authorization` headers never leave for an untrusted host.

6. **`HelloOk` metadata minimization (`crates/backend-user-shard/src/shard/adoption.rs`)**
   * For a restricted device, compute `held` strictly from conversations that
     currently reach that device (`conversations_on` and
     `conversations_with_agents_on`, excluding `interrupted_turns` and
     `restart_resumes` of unrelated conversations), send `conversations = held`
     and `archived = []`. The runner still removes scratch directories of
     detached, archived, or deleted conversations via `scratch.keep_only`
     without learning unrelated conversation IDs.

7. **Other `Outbound` messages (verified safe as-is)**
   * `Outbound::PipeDone` / HTTP pipes are already device-bound
     (`End::Device(device_id)` in `crates/runner-client/src/pipes.rs`).
   * `Outbound::ArtifactResolve` only resolves public release command-package
     executables referenced by a live job's manifest or open stream.
   * `Outbound::NumbersReserve`, `Outbound::PackageMessage`, and
     `Outbound::DirectStream` already enforce `reaching(&shard, &conversation,
     &device)` in `policy.rs`, so a restricted runner can affect only
     conversations currently attached to it.
   * `Outbound::JobMedium` is bounded by `MAX_MEDIUM_BYTES` (16 MiB) and
     media-type sniffing and scoped to the running job.

#### Security boundary (what restriction does not eliminate)

Restricted mode eliminates `jush-runner`'s privilege-escalation surface and
brings it to parity with one-way SSH, while three risks inherent to running on
an untrusted host remain:

* **Host visibility of local data.** The host's root user can read any file,
  input, model weight, or command sent to that machine. Keep confidential data
  and private credentials off restricted devices.
* **Output tampering.** A malicious host can alter compiled binaries or scripts
  produced there; do not sign releases on or blindly execute unverified
  artifacts fetched from a restricted device.
* **Indirect prompt injection.** Command output, files, and media returned from
  a restricted device enter the model's context on the trusted conversation and
  could attempt to steer the agent.

#### Compatibility with older runners, pages, and data

* **Older runners:** no wire protocol change (`wire::VERSION` stays unchanged).
  Existing runners already honor narrower manifests (or `manifest_hash: None`),
  clean scratch directories from `HelloOk.conversations`, remove deleted
  forwards from `Inbound::Forwards`, delete emptied plugin directories, and
  surface `RpcExit` refusals. Even an outdated or modified runner is fully
  contained by backend enforcement.
* **Older pages:** `Claim.restricted`, `ChangeDevice.restricted`, and
  `DeviceDto.restricted` default cleanly (`false` / `None`), so older clients
  continue working unchanged.
* **Existing databases:** the migration adds `restricted DEFAULT 0`, preserving
  full access for all previously paired devices.

## Spike

None. Every enforcement point—`relay::start`, `LinkPolicy::admit_call`,
`DeviceJobs::forget`, `Manifest::build` / `CommandSelection`, `adoption.rs`
`HelloOk`, `plugin_files::pass`, `port_forwards`, `device_requests`, and
`runner-direct`'s `connect_target_of`—was inspected directly in the codebase
and requires no wire-protocol change.

## Prior art

* **Kubernetes `NodeAuthorizer` and `NodeRestriction`**
  ([`plugin/pkg/auth/authorizer/node`](https://github.com/kubernetes/kubernetes/tree/master/plugin/pkg/auth/authorizer/node),
  [`plugin/pkg/admission/noderestriction`](https://github.com/kubernetes/kubernetes/tree/master/plugin/pkg/admission/noderestriction)):
  the API server restricts each kubelet strictly to resources bound to its own
  node and blocks a node from modifying its own restriction labels. Jush adopts
  control-plane-only enforcement and non-self-escalation, and goes further for
  restricted devices by denying *all* account RPCs and credentials rather than
  granting job-scoped secrets.
* **Tailscale and Headscale tagged nodes and ACLs**
  ([`hscontrol/policy`](https://github.com/juanfont/headscale/tree/main/hscontrol/policy)):
  tagging a server detaches it from a human user's personal trust, enforces
  one-way access (`user -> tag:worker` while denying `tag:worker -> user`), and
  prevents the node from removing its own tag. Jush mirrors this one-way
  relationship across shell execution, `jush device shell`, and port forwards,
  and makes `restricted` sticky on replacement.
* **OpenSSH `ForwardAgent no`**
  ([`ssh_config(5)`](https://man.openbsd.org/ssh_config#ForwardAgent)):
  warns that forwarding `SSH_AUTH_SOCK` to an untrusted host lets root on that
  host silently authenticate to every other server, so untrusted hosts run
  without agent forwarding or reverse tunnels (`-R`). Jush's
  `JUSH_RUNNER_ENDPOINT` + `JUSH_CONTEXT_ID` plays the exact role of
  `SSH_AUTH_SOCK`; restricted mode closes that backchannel for all account RPCs
  and forbids outbound Listen On port forwards.
* **VS Code Workspace Trust**
  ([Workspace Trust](https://code.visualstudio.com/docs/editing/workspaces/workspace-trust)):
  names the low-trust state *Restricted* (`Restricted Mode`), giving users an
  immediate, familiar signal that work can proceed while privileged execution
  and secrets stay off until explicitly allowed.

## Alternatives

* **Rely on agent instructions ("do not read credentials on rented hosts").**
  Ineffective against a malicious host operator, who can hijack
  `JUSH_RUNNER_ENDPOINT` or impersonate the runner during any benign command
  such as `nvidia-smi`.
* **Allowlist selected RPC commands (such as `jush attachment upload`) on
  restricted devices.** Widens the attack surface (for example, unbounded blob
  uploads from a compromised runner) and risks future RPC commands leaking by
  omission. Blanket refusal of `Outbound::RpcCall` with native-only `jush file`
  commands is fail-closed and still lets agents edit files and view rendered
  media directly on the restricted host.
* **Allow restricted devices as a conversation's primary device.** Exposes
  privileged `<project_instructions>`, `.jush/workflows`, and `~/.agents/skills`
  to poisoning by the untrusted host, and leaves the agent's default `shell`
  unable to run control-plane `jush` commands.
* **Make `restricted` immutable after pairing.** Prevents locking down an
  already-paired device in an emergency without losing its slot and runs
  counter to keeping settings editable; requiring human confirmation in
  Settings to switch Restricted → Full protects against accidental or
  prompt-injected escalation while allowing instant Full → Restricted lockdown.
* **Force `Route: Relay Only` for restricted devices.** Conflates network
  privacy with account trust; P2P is valuable for moving large datasets and
  renders, and users who also want to hide their IP address can set `Route` to
  `Relay Only` independently.

## Open questions

None.
