# Architecture

This document is the map of the code and the rules that hold across it. The
[overview](docs/overview.md) describes what Jush is and follows one
conversation end to end. What one module decides lives in its entry comment
(`lib.rs`, `main.rs`, `index.ts`), next to the code. When this document and
the code disagree, the code is right and this document is fixed.

## Code map

The following diagram shows the programs and how they talk to each other:

```text
web app (packages/web)  --- HTTP, the page connection's lanes --->
ACP client, an editor   --- ACP on a WebSocket, /api/acp ------->
backend (crates/backend, backend-*)
   |   links the libraries: agent-* (the agent runtime),
   |   provider-* (model providers), plugin-* (capabilities),
   |   runner-client (the runner's driving end)
   |                                    |
   | runner wire                        | JSON lines on a Unix socket
   v                                    v
runner (crates/runner, runner-*)    machine manager (crates/machine-manager)
   |                                    | starts each Cloud with its runner
   | command invocations                v
   v                                 Cloud sandbox
command programs (command-package-*): jush-file, jush-browser,
jush-fetch, jush-mobile, jush-skydive, jush-subscription-cli
```

Each program's inside is drawn in its entry comment. The following table lists
the entry comments:

| Part | Entry comment |
| --- | --- |
| The backend's layers | `crates/backend/src/lib.rs` |
| The core | `crates/core/src/lib.rs` |
| Optional delegation | `crates/plugin-subagents/plugin/src/lib.rs` |
| A user's shard | `crates/backend-user-shard/src/lib.rs` |
| The runner | `crates/runner/src/main.rs` |
| The machine manager | `crates/machine-manager/src/lib.rs` |
| The plugin contract | `crates/plugin-interface/src/lib.rs` |
| The page API | `packages/plugin-sdk/src/index.ts` |

## Capabilities as plugins

A plugin contributes commands, context, device directories or a part of the
page through `plugin-interface`. An in-process plugin can also supply native
commands and check the work a conversation takes and when it can rest.

-   The agent runtime supplies the shell tool and `jush shell`.
-   The core supplies `jush history` and runs one conversation at a time per
    session. It links no plugin implementation.
-   The optional `subagents` plugin supplies `jush agent` and coordinates
    work between conversations.
-   The server adds its own plugins, including `jush device` and workflows.
    Only the server knows projects, worker pools and task boards.

### State on a device

A capability that keeps state on a device is also a command package behind the
runner's narrow port. The browser shows how this works:

-   `command-package-browser-protocol` holds the browser's operation types.
-   The `jush.browser` package (`command-package-browser` with `-chrome`)
    carries the operations out.
-   `plugin-browser` declares the operations as `jush browser` commands.
-   The package keys the browser's tabs by the conversation the runner names
    on every invocation. The generic conversation release ends the tabs.
-   No browser type or message exists in the runner crates,
    `runner-protocol`, `runner-client`, the agent or the lifecycle.

### Add a capability

To add a capability:

1.  Add a `plugin-<name>` crate, in `crates/plugin-<name>/plugin/`, and list
    it in `built-in-plugins` for programs and the server, or only in
    `plugin-registry` for the server.
2.  When the capability keeps device state, add a command package in
    `command/`, with its operation types in a contract crate in `protocol/`.
3.  When it shows something on the page, add its page package in `page/`.

Adding a capability changes none of the following:

-   The runner
-   `runner-protocol`
-   `runner-client`
-   The agent
-   `plugin-host`
-   The lifecycle

A message, adapter or lifecycle hook for one tool in any of them belongs at
the plugin contract or the runner's port instead.

A shared mechanism goes where its use decides:

-   A mechanism answered without knowing who asked or why goes in the runner
    wire. A file operation, a working-tree listing and a resident stream are
    examples.
-   A mechanism usable by any plugin goes in the plugin contract. A device
    directory is an example.

## Rules across modules

-   The conversation's side of the page asks only the backend, never a device
    through it. What it shows from a device, such as a directory's instruction
    files or workflows, the backend keeps: the runner watches exactly what each
    fact depends on and reports a change, the backend reads the fact again,
    stores it with when it was read and announces a new value, and a request
    takes what is held, without waiting on or waking a device
    (`crates/core-device-access/src/kept.rs`). Files and Changes, which show
    a device's own files and changes, read the device when shown.
-   To a core every device is the same thing, an id behind a runner. Whether it
    is paired or the user's Cloud, and how it starts and stops, is known to
    whoever runs the core (`crates/core-device-access/src/keeper.rs`), and the
    server tells the two apart only where the design says they differ (pairing,
    revocation, lifecycle). Anything that reaches a conversation's
    device goes through the conversation's device access (`with_device` in
    `core-device-access`, see `crates/core-device-access/src/lib.rs`), which
    resolves the target and takes the file gate. What the agent and the user
    start there (a turn's tool, an upload, a download) starts a stopped device
    and holds the gate for the operation; what the user only reads (the Files
    window's files) lets the gate go before it calls the device, so a slow device
    holds no transition, message or deletion; and restoring a conversation
    admits no device and starts none. Nothing a page asks for and no step of a
    conversation waits for a device. There is no other way to a conversation's
    device, and every other way to a device is named in that comment; if the device
    access does not fit, change it first.
-   Every reusable UI behavior lives in `web-ui` as a component or primitive,
    and a plugin's feature UI lives in its plugin package, written only against
    `@jush-agent/plugin-sdk` (`packages/plugin-sdk/src/index.ts`); `web-ui` knows
    no plugin, and `web` and `web-gallery` supply only data, state, services and
    handlers. A behavior first built for one surface (a control's affordance, a
    page's interaction, a dialog flow) is generalized into `web-ui` in the same
    commit, never left local to the gallery, the product or one plugin.

## Dependency direction

Dependencies point down. The following rules apply:

-   A crate or package never knows the products, adapters, user interfaces,
    providers or machines above it, in production code or in tests.
-   A compaction test reaches a fake through the `testing` feature of the crate
    that owns what it fakes.
-   A crate's public items are the ones its entry comment names. The rest is
    `pub(crate)` or private.

### Backend layers

Inside the backend, each layer knows only the layers beneath it. A domain that
needs another domain's state follows these rules:

-   The domain defines the narrow trait of what it needs (`CloudShard`,
    `DeviceShard`), as the plugin host, a library, defines `ProductPort`.
-   `backend-user-shard` implements the trait.
-   No crate below `backend-user-shard` sees `Shard` or `Services`.

### Runner crates

The runner is one executable of several crates, so a change recompiles only
its part. `runner-protocol` and `runner-client` hold the runner's wire, not the
executable. Only `runner-shell` links the shell and its utilities, and nothing
below the executable depends on it. Each job's shell runs in a process of its
own, the runner's executable as `jush-runner shell`, which outlives the runner
and speaks the job shell contract to it over a local socket.

### Graphs and manifests

The [dependency graphs](#dependency-graphs) list the required crates and
packages and the edges between them. Manifests follow the graphs. When a
`Cargo.toml` or `package.json` disagrees with its line, either the manifest
changes, or the graph changes first with the work package that needs it.

Both graphs stay acyclic. They leave out external and vendored crates.

## Names and layout

The following sections cover where code lives, how to name it, when to split
it, how to organize a crate and how many test binaries a crate has.

### Directories

Code lives in these directories:

-   Rust crates live in `crates/`.
-   A plugin keeps all of its parts in its own directory,
    `crates/plugin-<name>/`, and has only the parts it needs: `plugin/`, the
    backend plugin; `command/`, its command package on devices; `protocol/`, the
    command package's protocol; and `page/`, its page package. The browser's
    also holds its Chrome driver, `command-chrome/`.
-   What no single plugin owns stays a directory of its own: the plugin
    framework (`plugin-interface`, `plugin-host`, `runner-command-packages`,
    `plugin-sdk`), the list of the plugins a release builds in
    (`built-in-plugins`), the server's list (`plugin-registry`), the
    subscription providers'
    `command-package-subscription-cli`, and the media library the image, video
    and audio plugins share (`plugin-media`).
-   The other TypeScript packages live in `packages/`.
-   Vendored crates live in `vendor/<upstream>/<crate>/`.

### Names

A crate directory is `<owner>-<part>`. The owner is `device-`, `plugin-` or one
of the following:

-   `backend-`, `runner-` and `machine-manager-` name one program each;
    `runner-` also names the runner's wire.
-   `agent-` names the conversation runtime.
-   `provider-` names model providers.
-   `command-` names the command wire.
-   `command-package-<name>-` names one package, released as `jush.<name>`.
-   `shared-` names code with no single owner.

A program is named by its owner alone. A library's package is
`jush-<directory>`, and a program's package is its executable's name. A
plugin's part keeps the name its kind gives it, as though it were a directory
of `crates/` itself: `crates/plugin-browser/protocol/` holds
`jush-command-package-browser-protocol`, and `crates/plugin-browser/page/`
the page package `@jush-agent/plugin-browser`.

A suffix tells what a crate holds:

-   `-protocol` holds the types of one wire or data family, and the decode
    function of each boundary that receives them. It has no IO and no async
    runtime.
-   `-sdk` holds the end of a wire a program is written with, as
    `command-sdk` is for a command.
-   `-client` holds the end of a wire that drives a program, as
    `runner-client` drives a runner.
-   `-interface` holds traits, and nothing that implements them.

Words whose meaning differs outside stay out of names: `service`, `extension`,
`edge` and `core`. The word `plugin` names only a plugin, `browser` appears
only in the browser's own crates (`command-package-browser*` and
`plugin-browser`), and `shell` appears only for the shell.

### When to split

A separate crate or package needs one of these reasons:

-   Independent use
-   Distribution
-   Dependency isolation
-   Build isolation

Code that changes together is modules of one crate. Never split it because it
is long.

Cargo rebuilds every crate above a changed one, so a split saves build time
only when the part split off is not above the code that changes. Place code
accordingly:

-   Code that changes often belongs above.
-   Types many crates read belong below.

### Inside a crate

Inside a crate, these rules apply:

-   Each executable has one composition root (`main.rs`, `Backend::start`, the
    web app's `main.ts`). The root constructs, injects, mounts and returns,
    and never branches on business state.
-   Modules follow responsibilities. There is no `misc`, `helpers` or `utils`
    module.
-   Generic Rust comes from std or an established crate, generic web code
    comes from `@jush-agent/utils`, and a domain helper sits beside its module.
-   Generated TypeScript (`src/generated/` directories) stays uncommitted.
-   A vendored crate keeps its upstream metadata and licenses. Its
    `[package.metadata.jush]` names each change from upstream with its reason,
    and `bun xtask vendor diff` compares the crate with crates.io.

### Test binaries

A crate whose tests [Testing](docs/delivery/testing.md) admits keeps them in
one test binary of its own, so that no crate's tests make another crate's
binary depend on it. There are four: the compaction tests'
(`crates/agent-session/tests/agent-session`), the live view's rate
control's (`crates/live-view/tests/live-view`), the databases'
migrations' (`crates/backend-database/tests/backend-database`) and the
video makers' (`crates/backend/tests/backend`). These rules apply:

-   The library and every executable set `test = false`. Every library sets
    `doctest = false` and `bench = false`. Otherwise, `--all-targets` compiles
    each library twice.
-   A test gets a second binary in its crate only when it changes or exhausts
    process-wide state (such as the open-file limit), or needs what others
    must not have (such as root). Its file says so at the top.

## Contracts

Define every message and stored document that crosses a process boundary once,
as a Rust type. Its JSON Schema, TypeScript type and validator derive from it
(`bun run contracts`). A second declaration of the same shape is a defect, even
while the two agree.

The encoding conventions are in `crates/shared-types/src/lib.rs`. The
generator is in `crates/xtask/src/contracts/`.

The following table shows where each wire or data family is defined:

| Wire or data | Defined in |
| --- | --- |
| The web app's HTTP routes | `web-api-protocol` |
| Conversation lane frames, blocks, patches | `conversation-lane-protocol`, `shared-types` |
| The Agent Client Protocol messages Jush serves | the `agent-client-protocol-schema` crate |
| Runner wire, its manifests and the managed boot record | `runner-protocol` |
| Command invocations | `command-protocol` |
| One command package's operations | its `command-package-<name>-protocol` |
| Live view frames and input | `live-view-protocol` |
| Plugin manifests, requests and replies | `plugin-interface` |
| A plugin's page state and calls | the plugin's crate |
| Machine manager socket, Cloud image manifest | `machine-manager-protocol` |
| A container's service supervisor socket | `supervisor-protocol` |
| JSON stored in the databases | the crate that owns the data |

Contracts follow these further rules:

-   The runner wire and the machine manager socket have both ends in Rust and
    fixed encodings. A golden corpus of every message kind pins them.
-   A vendor's API is not a Jush contract. Each provider crate declares only
    what it reads.
-   A boundary decodes a value from outside a process at its entry, against
    its type. After that, nothing checks the value again. Before that, nothing
    looks inside it.
-   A boundary refuses corrupt data and never repairs or defaults it.

## Concurrency

The following sections cover where work runs, how it shares state, how
blocking work leaves the async threads, how cancellation works and how tests
handle time.

### Where work runs

All programs use Tokio.

State that one user or one connection owns lives on one single-threaded
runtime, so it needs no lock and a test's paused clock reaches it. The
following run on such a runtime:

-   A backend shard thread
-   The runner's control loop
-   The machine manager's loop

Bytes, and work across users, run in parallel at the edge.

Each runtime builds its own `reqwest::Client`, because a pooled connection's
task is tied to the runtime that made it.

### Shared state

Shared state follows these rules:

-   Shared state has one owner that answers requests.
-   Work that must not overlap across awaits takes a named gate from
    `shared-gates`.
-   An owner publishes read-mostly data as a snapshot through `watch`.
-   Code never holds a lock guard or `RefCell` borrow across an `.await`.

### Blocking work

CPU work over about a millisecond, and every blocking call, runs off the async
threads, through `spawn_blocking` or a thread of its own.

### Cancellation

Cancellation follows these rules:

-   Cancellation follows ownership, through a `CancellationToken` tree.
-   Guards release on drop, on success, failure and cancellation alike.
-   Cancelling stops waits and never a commit. Code never races a store save.
-   A release that must wait is an explicit `close()`. Drop is the fallback,
    and it kills.

### Tests and time

Tests handle time by these rules:

-   Timer logic inside one process runs on Tokio's paused clock, so a test
    asserts exact times.
-   Wall time comes from an injected `Clock`.

## Dependency graphs

Each graph lists every member once, as `name -> dependency, dependency`, or as
`name -> none`. Whoever changes a manifest changes its line, and each graph
stays one fenced `text` block in this form.

### Rust crates

A line names a workspace member by its directory. The following graph lists the
Rust crates:

```text
shared-types -> none
command-protocol -> none
conversation-lane-protocol -> shared-types
command-sdk -> shared-artifacts, command-protocol, shared-types
command-declarations -> command-protocol
command-package-file-protocol -> shared-types
command-package-fetch-protocol -> shared-types
command-package-browser-protocol -> shared-types, live-view-protocol, shared-recording-protocol
command-package-mobile-protocol -> shared-types, live-view-protocol, shared-recording-protocol
command-package-skydive-protocol -> shared-types, live-view-protocol
live-view-protocol -> shared-types
command-package-subscription-cli-protocol -> command-protocol
runner-protocol -> command-protocol, command-declarations, device-paths, shared-types
machine-manager-protocol -> command-protocol, runner-protocol, shared-types
supervisor-protocol -> none
web-api-protocol -> conversation-lane-protocol, command-protocol, shared-types, runner-protocol
shared-gates -> none
shared-tcp -> none
shared-lanes -> none
shared-local-socket -> command-sdk
shared-artifacts -> none
shared-recording-protocol -> shared-types
shared-openh264 -> shared-artifacts
shared-h264 -> shared-openh264
shared-recording -> shared-h264, shared-openh264, shared-recording-protocol
shared-cli -> none
shared-processes -> none
provider-common -> shared-types, shared-gates, shared-artifacts, shared-tcp
provider-anthropic-api -> shared-types, provider-common
provider-openai-api -> shared-types, provider-common
provider-google -> shared-types, provider-common
provider-bytedance -> shared-types, provider-common
provider-elevenlabs -> shared-types, provider-common
provider-minimax -> shared-types, provider-common
provider-codex -> shared-types, provider-common, shared-artifacts
provider-grok-build -> shared-types, provider-common
provider-relay -> shared-types, provider-common
provider-subscription-cli -> command-package-subscription-cli-protocol, shared-types, provider-common, device-interface, shared-artifacts
provider-claude-code -> command-package-subscription-cli-protocol, shared-types, provider-common, device-interface, shared-artifacts, provider-subscription-cli
provider-antigravity -> command-package-subscription-cli-protocol, shared-types, provider-common, device-interface, provider-subscription-cli, shared-artifacts
provider-registry -> shared-types, provider-common, provider-anthropic-api, provider-openai-api, web-api-protocol, provider-subscription-cli
device-paths -> none
device-interface -> command-protocol, command-declarations, device-paths, shared-types
agent-store -> conversation-lane-protocol, command-protocol, shared-types, provider-common, device-interface, device-paths
agent-transcript -> conversation-lane-protocol, agent-store, shared-types, provider-common
agent-session -> conversation-lane-protocol, agent-store, agent-transcript, command-protocol, shared-types, shared-gates, provider-common, device-interface
agent-tools -> conversation-lane-protocol, agent-session, agent-store, agent-transcript, command-protocol, shared-types, provider-common, device-interface
agent-server -> conversation-lane-protocol, agent-session, agent-store, agent-tools, agent-transcript, shared-types, shared-gates, provider-common, device-interface, device-paths
plugin-interface -> command-declarations, shared-types, device-interface, device-paths, web-api-protocol
plugin-host -> plugin-interface, command-declarations, shared-types, device-interface, device-paths, web-api-protocol, provider-common
conversation-list-protocol -> plugin-interface, web-api-protocol
plugin-file -> plugin-interface, command-declarations, command-package-file-protocol, device-interface
plugin-attachments -> plugin-interface, device-interface, shared-types
plugin-browser -> plugin-interface, command-declarations, command-package-browser-protocol, device-interface, web-api-protocol, shared-types
plugin-mobile -> plugin-interface, command-declarations, command-package-mobile-protocol, device-interface, live-view-protocol, web-api-protocol
plugin-skydive -> plugin-interface, command-declarations, command-package-skydive-protocol, device-interface, shared-types, web-api-protocol
plugin-skills -> plugin-interface, device-interface, device-paths, shared-types, web-api-protocol, conversation-list-protocol
plugin-web -> plugin-interface, command-declarations, command-package-fetch-protocol, device-interface, shared-artifacts
plugin-media -> plugin-interface, device-interface, shared-types
plugin-image -> plugin-media, plugin-interface, device-interface, shared-types
plugin-video -> plugin-media, plugin-interface, device-interface, shared-types
plugin-audio -> plugin-media, plugin-interface, device-interface, shared-types
plugin-changes -> plugin-interface
plugin-file-browser -> plugin-interface
plugin-widget -> plugin-interface, command-declarations, command-package-browser-protocol, command-protocol, device-interface, shared-types
plugin-conversations -> plugin-interface, conversation-lane-protocol, device-interface, shared-types, web-api-protocol, conversation-list-protocol, shared-gates
plugin-providers -> plugin-interface, device-interface, shared-types, web-api-protocol
plugin-credentials -> plugin-interface, device-interface, shared-types, web-api-protocol
plugin-instructions -> plugin-interface, device-interface, device-paths, shared-types
plugin-notifications -> plugin-interface, device-interface, shared-types, web-api-protocol, conversation-list-protocol
plugin-persistent-mode -> plugin-interface, shared-types
plugin-devices -> plugin-interface, command-declarations, device-interface, runner-protocol, shared-types, web-api-protocol
plugin-pins -> plugin-interface, device-interface, device-paths, shared-types, web-api-protocol
plugin-schedules -> plugin-interface, device-interface, shared-types, web-api-protocol, conversation-list-protocol, shared-gates
plugin-subagents -> agent-server, agent-session, agent-store, agent-tools, conversation-lane-protocol, core, core-device-access, core-store, core-sync, device-interface, plugin-host, plugin-interface, provider-registry, shared-gates, shared-types, web-api-protocol
plugin-workflows -> plugin-interface, device-interface, device-paths, shared-types, web-api-protocol, conversation-list-protocol, backend-product-store, core-store, plugin-host, plugin-subagents
plugin-registry -> built-in-plugins, plugin-conversations, plugin-credentials, plugin-devices, plugin-file-browser, plugin-instructions, plugin-interface, plugin-notifications, plugin-persistent-mode, plugin-pins, plugin-providers, plugin-schedules, plugin-workflows
built-in-plugins -> plugin-interface, plugin-attachments, plugin-audio, plugin-browser, plugin-changes, plugin-file, plugin-image, plugin-mobile, plugin-skills, plugin-video, plugin-web, plugin-widget, plugin-skydive, plugin-subagents
runner-client -> command-protocol, command-declarations, shared-types, shared-gates, runner-protocol, device-interface, device-paths
core-store -> agent-store, conversation-lane-protocol, device-interface, device-paths, plugin-host, plugin-interface, runner-client, runner-protocol, shared-artifacts, shared-gates, shared-types, web-api-protocol
runner-process -> shared-artifacts, command-protocol, command-sdk, runner-protocol, shared-lanes, shared-local-socket
runner-device -> shared-artifacts, command-protocol, command-sdk, runner-process, runner-protocol
runner-direct -> live-view-protocol, runner-protocol
runner-command-packages -> shared-artifacts, command-protocol, command-sdk, runner-process, runner-protocol
runner-shell -> command-protocol, command-sdk, runner-process, runner-protocol, shared-local-socket
runner-jobs -> shared-artifacts, command-protocol, command-sdk, command-declarations, runner-process, runner-protocol, runner-command-packages, shared-local-socket
live-view -> command-sdk, live-view-protocol, shared-local-socket, shared-types
live-view-coding -> live-view, shared-h264, shared-openh264
command-package-browser-chrome -> command-package-browser-protocol, command-protocol, command-sdk, live-view, live-view-protocol, shared-artifacts, shared-recording, shared-recording-protocol, shared-types
core-sync -> web-api-protocol, plugin-host, core-store
core-devices -> command-protocol, core-store, core-sync, device-interface, runner-client, runner-protocol, shared-gates, web-api-protocol
backend-database -> backend-product-store, shared-artifacts, agent-store, conversation-lane-protocol, shared-types, shared-gates, runner-client, machine-manager-protocol, runner-protocol, device-interface, device-paths, web-api-protocol, plugin-interface, plugin-host, core-store
backend-product-store -> core-store, device-paths, shared-types, web-api-protocol
core-blobs -> agent-store, shared-types, web-api-protocol
backend-accounts -> backend-database, command-protocol, shared-types, web-api-protocol, core-store
core-providers -> core-sync, shared-types, provider-common, provider-registry, web-api-protocol, core-store
backend-runners -> shared-artifacts, core-blobs, command-protocol, runner-client, runner-protocol, device-interface, web-api-protocol, core-devices, core-store
core-idle-watch -> shared-gates
backend-cloud -> core-idle-watch, backend-database, backend-product-store, core-sync, shared-gates, shared-types, runner-client, machine-manager-protocol, runner-protocol, device-interface, web-api-protocol, core, core-device-access, core-devices, core-store, plugin-host
core-device-access -> agent-store, agent-tools, core-blobs, command-protocol, command-declarations, shared-types, shared-gates, runner-client, runner-protocol, device-interface, web-api-protocol, plugin-interface, device-paths, core-devices, core-store
core -> agent-server, agent-session, agent-store, agent-tools, agent-transcript, command-declarations, command-package-subscription-cli-protocol, command-protocol, conversation-lane-protocol, core-blobs, core-device-access, core-devices, core-idle-watch, core-providers, core-store, core-sync, device-interface, device-paths, plugin-host, plugin-interface, provider-claude-code, provider-common, provider-registry, provider-relay, runner-client, runner-protocol, shared-gates, shared-types, web-api-protocol, provider-anthropic-api, provider-bytedance, provider-codex, provider-elevenlabs, provider-google, provider-grok-build, provider-minimax, provider-openai-api, provider-subscription-cli, provider-antigravity
core-api -> agent-session, agent-store, command-protocol, conversation-lane-protocol, built-in-plugins, core, core-blobs, core-device-access, core-devices, core-idle-watch, core-providers, core-store, core-sync, device-interface, plugin-host, plugin-interface, provider-claude-code, provider-common, provider-registry, provider-relay, runner-client, runner-protocol, shared-artifacts, shared-cli, shared-gates, shared-lanes, shared-types, web-api-protocol, provider-subscription-cli, provider-antigravity, plugin-subagents
backend-user-shard -> agent-server, agent-session, agent-tools, agent-transcript, conversation-lane-protocol, backend-accounts, backend-cloud, core-device-access, core-blobs, plugin-host, core-providers, backend-runners, backend-database, core-sync, shared-artifacts, shared-types, plugin-interface, plugin-conversations, plugin-credentials, plugin-devices, plugin-notifications, plugin-providers, plugin-schedules, runner-client, machine-manager-protocol, provider-common, runner-protocol, web-api-protocol, provider-registry, provider-relay, core, core-devices, core-store, core-api, backend-product-store, conversation-list-protocol, device-interface, shared-gates, plugin-subagents, plugin-workflows
backend-http -> conversation-lane-protocol, shared-artifacts, backend-accounts, backend-cloud, backend-runners, backend-user-shard, backend-database, core-sync, command-protocol, shared-types, runner-client, provider-common, runner-protocol, shared-lanes, web-api-protocol, plugin-host, plugin-notifications, plugin-schedules, provider-registry, provider-relay, core, core-device-access, core-devices, core-store, core-api, core-providers, machine-manager-protocol, backend-product-store, plugin-workflows
backend -> backend-accounts, core-blobs, backend-cloud, backend-database, backend-product-store, core-device-access, backend-http, core-providers, backend-runners, backend-user-shard, command-declarations, command-package-browser-protocol, plugin-interface, provider-antigravity, provider-claude-code, provider-codex, provider-bytedance, provider-common, provider-minimax, provider-google, provider-openai-api, runner-protocol, shared-artifacts, shared-cli, shared-gates, shared-types, web-api-protocol, provider-registry, provider-relay, core, core-devices, core-store, core-api, plugin-registry
machine-manager -> shared-artifacts, shared-cli, shared-processes, shared-types, machine-manager-protocol, runner-protocol, supervisor-protocol, shared-gates
server -> backend-database, machine-manager-protocol, runner-protocol, shared-artifacts, shared-cli, shared-processes, shared-types, supervisor-protocol, web-api-protocol, core-store
runner -> command-protocol, command-sdk, runner-direct, runner-device, runner-jobs, runner-process, runner-protocol, runner-command-packages, runner-shell, shared-artifacts, shared-cli, shared-recording-protocol, shared-local-socket, shared-types, shared-tcp
command-package-file -> shared-artifacts, command-protocol, command-sdk, shared-types, command-package-file-protocol, shared-gates, shared-cli
command-package-fetch -> command-protocol, command-sdk, command-package-fetch-protocol, shared-cli, shared-types, shared-artifacts
command-package-browser -> command-package-browser-chrome, command-package-browser-protocol, command-protocol, command-sdk, shared-cli, shared-openh264, shared-recording, shared-recording-protocol
command-package-subscription-cli -> command-package-subscription-cli-protocol, command-protocol, command-sdk, shared-cli
command-package-mobile -> command-package-mobile-protocol, command-protocol, command-sdk, live-view, live-view-coding, live-view-protocol, shared-artifacts, shared-cli, shared-h264, shared-openh264, shared-recording, shared-recording-protocol, shared-types
command-package-skydive -> command-package-skydive-protocol, command-protocol, command-sdk, live-view, live-view-coding, live-view-protocol, shared-cli, shared-h264, shared-local-socket, shared-openh264, shared-types
xtask -> conversation-lane-protocol, shared-artifacts, command-package-browser-protocol, command-package-mobile-protocol, command-package-skydive-protocol, live-view-protocol, command-package-subscription-cli-protocol, command-protocol, shared-types, command-package-file-protocol, command-package-fetch-protocol, machine-manager-protocol, runner-protocol, shared-lanes, web-api-protocol, provider-registry, provider-common, plugin-interface, plugin-registry, plugin-widget, plugin-workflows
```

### TypeScript packages

A line names a workspace package by its name without the `@jush-agent/` scope.
The following graph lists the TypeScript packages:

```text
protocol -> none
utils -> none
conversation-client -> protocol, utils
sdk -> conversation-client, protocol
web-ui -> conversation-client, protocol, utils
plugin-sdk -> web-ui
plugin-browser -> plugin-sdk, utils
plugin-mobile -> plugin-sdk, utils
plugin-skydive -> plugin-sdk
plugin-changes -> plugin-sdk
plugin-file-browser -> plugin-sdk
plugin-widget -> plugin-sdk
plugin-skills -> plugin-sdk
plugin-web -> plugin-sdk
plugin-credentials -> plugin-sdk
plugin-instructions -> plugin-sdk
plugin-notifications -> plugin-sdk
plugin-devices -> plugin-sdk
plugin-pins -> plugin-sdk
plugin-schedules -> plugin-sdk
plugin-workflows -> plugin-sdk
web -> conversation-client, plugin-browser, plugin-changes, plugin-credentials, plugin-devices, plugin-file-browser, plugin-instructions, plugin-mobile, plugin-notifications, plugin-pins, plugin-schedules, plugin-sdk, plugin-skills, plugin-web, plugin-widget, plugin-workflows, protocol, utils, web-ui, plugin-skydive
web-components -> conversation-client, plugin-widget, protocol, sdk, web-ui
browse -> web, protocol, web-ui
web-gallery -> conversation-client, plugin-browser, plugin-changes, plugin-credentials, plugin-file-browser, plugin-instructions, plugin-mobile, plugin-notifications, plugin-pins, plugin-schedules, plugin-sdk, plugin-skills, plugin-web, plugin-widget, protocol, utils, web-ui, plugin-skydive, plugin-workflows
site -> protocol, web-gallery, web-ui
```
