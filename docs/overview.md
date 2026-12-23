# Jush overview

Jush is a hosted, multi-user coding-agent product that people use in their own
web browser. The work divides as follows:

- The backend owns conversations and agent execution.
- Runners provide filesystem, process and shell operations on paired devices
  and on each user's managed Cloud.

The backend, the runner, the native command programs and the machine manager
are Rust programs. The web app is Vue and TypeScript.

Users configure model providers and choose where tools execute. A conversation
starts with Cloud selected, but selecting Cloud does not start a machine.

The execution host starts only when something needs it, as follows:

- File operations and processes acquire the execution host when needed.
- A provider that runs a process, such as Claude Code, acquires the
  Subscriptions machine.
- Reading history and using an HTTP provider do not require a running Cloud
  machine.

## System boundaries

The following diagram shows application processes and request directions.
Labels identify the transport, and responses travel over the corresponding
connection. Provider services are external to Jush.

```text
+--------------------+
| Web application    |
| in the user's      |
| browser            |
+--------------------+
          |
          | HTTP + synchronization and conversation WebSockets
          v
+--------------------+  Provider HTTPS   +--------------------+
| Backend            |------------------>| Provider service   |
| Agents and data    |                   | Model inference    |
+--------------------+                   +--------------------+
     |          |
     |          | JSON lines over a Unix socket
     |          v
     |   +--------------------+  runsc   +--------------------+
     |   | Machine manager    |--------->| Cloud sandbox      |
     |   | Linux host         |          | with its runner    |
     |   +--------------------+          +--------------------+
     |
     | MessagePack over WebSocket + HTTP byte pipes
     v
+--------------------+
| Runner             |
| Device operations  |
+--------------------+
```

A runner executes on a user's paired device or inside the user's Cloud
sandbox. In both places its outbound connection registers with the backend.
The arrow indicates who requests device operations, not who opens that
connection.

The following table lists what each part is responsible for:

| Part | Responsibility |
| --- | --- |
| Web application | Present conversations and product controls through shared `web-ui` components. |
| Backend | Authorize users, host agent sessions, persist conversations, resolve providers, and manage execution targets and each user's Cloud. |
| Providers | Implement each vendor's authentication and inference transport inside the backend. |
| Runner | Execute device operations and shell jobs, and dispatch declared commands. |
| Native command resident | Run independently released native operations beside the target's files. |
| Machine manager | Run each user's Cloud as a gVisor sandbox with persistent volumes on a Linux host. |

Most providers make HTTP requests from the backend. Claude Code instead runs
its CLI on the Subscriptions machine, whatever the conversation's execution
target is.
The two sides of that boundary work as follows:

- The provider in the backend exchanges stream-json with that process through
  the device process interface.
- The CLI contacts the vendor directly.

The following files define the boundaries:

- Providers: `crates/provider-registry/src/lib.rs`, with the server's
  credential vault in `crates/core-providers/src/lib.rs`
- Claude Code: `crates/provider-claude-code/src/lib.rs`
- Native command residents, which are separate from provider CLIs:
  `crates/command-protocol/src/lib.rs`

Rust types in a contract crate that both ends link define each wire between
these parts once. The command `bun run contracts` generates the web app's
schemas from those types ([Contracts](../ARCHITECTURE.md)).

[Crates and packages](../ARCHITECTURE.md) owns the responsibilities and
dependencies of every crate and package.

## A program that runs Jush's agents

The server runs one core for each user (`crates/core/src/lib.rs`). A program
runs the same cores in a process of its own, `jush-core`, which the
TypeScript SDK starts and speaks to over HTTP/2 on its standard input and
output. The process can also run on its own, `jush-core serve`, as a server
does: programs connect to it over TCP, several at once and across their
restarts, and runners dial it as they dial a server.

```text
+--------------------+  HTTP/2 on stdio   +--------------------+
| Program            |------------------->| jush-core          |
| @jush-agent/sdk    |  the web API, the  | the cores the      |
| and its plugins    |  lanes, runners'   | program opened     |
+--------------------+  channels          +--------------------+
   ^           |
   |           | starts it and carries its channel
   |           v
   |    +--------------------+
   |    | Runner             |
   |    | run --stdio        |
   |    +--------------------+
   |
   | its own routes: what it chooses to show of a conversation
   |
+--------------------+
| The program's page |
+--------------------+
```

- A program drives a core with the web app's own API and clients
  (`packages/sdk/src/index.ts`).
- A program's plugins answer their requests on lanes of the core's
  connection (`crates/core-api/src/plugin_lanes.rs`).
- A runner reaches the core over a channel the program gives it, such as a
  container's standard input and output (`crates/runner-process/src/backend.rs`).
- A program's page is the program's own: its server gives it the events and the
  data it chooses, and `<jush-transcript>` draws an agent's transcript from them
  (`packages/web-components/src/index.ts`).

## A conversation using a device

For example, a user opens a conversation, selects a paired laptop, and asks the
agent to edit a file:

1. The page sends the conversation action to the backend.
2. The backend runs the agent and selects the authorized execution target.
3. The runner executes the shell job. A declared native command calls a
   resident command on the laptop, and an application callback returns
   to the backend.
4. The backend records the conversation result and streams updates to the
   page.

The edited file stays on the laptop. Switching the conversation's target
changes where subsequent operations run. It does not move files or the
transcript.

Two files own the rules around a target:

- Sessions and targets (`crates/core-device-access/src/lib.rs`) owns switching
  and attachment rules.
- Execution coordination (`crates/backend-cloud/src/uses.rs`) owns admission
  while agent nodes or device operations are active.

Keeping the agent in the backend and the files on the target has two
benefits:

- Keeping the agent in the backend gives the transcript and orchestration one
  owner.
- Keeping file operations on the target avoids transferring an entire file
  merely to edit it.

The tradeoff is trust. A paired device executes authorized backend requests, so
the backend is part of that device's execution trust boundary.

## Data and credentials

Conversation records live in backend storage. Working files and full shell
output live on their execution targets. Data moves between them as follows:

- The backend receives bounded shell output views and can request target files
  when needed.
- Runner messages carry requests, replies and small values.
- HTTP pipes stream file contents and command IO.

The following files define persistence and lifetimes:

- Persistence: `crates/backend-database/src/lib.rs`
- Output and pipe lifetimes (runner IO): `crates/runner-jobs/src/tasks.rs`

The backend vault stores configured provider credentials, encrypted with the
instance secret.

The Claude Code CLI keeps the account's sign-in in the account's directory on
the Subscriptions machine, where no user has a shell. The backend holds none,
and it never reaches a user's Cloud or a paired device.

The web app uses backend APIs rather than receiving stored provider secrets.

## Terms

The following table defines the terms this page uses:

| Term | Meaning |
| --- | --- |
| Conversation | Backend-owned transcript, agent state, and product settings. |
| Execution target | The conversation's selection of Cloud, a device directory, or a project. |
| Device | A machine the conversation's work runs on, the user's Cloud or a paired one, and the filesystem and process abstraction its runner serves. |
| Device access | The one way the backend reaches a conversation's device: it resolves the target, wakes a stopped Cloud and holds the conversation's file gate (`crates/core-device-access/src/access.rs`). |
| Guest | A managed gVisor/systrap sandbox running a runner. |
| User shard | The part of the backend that holds everything belonging to one user, such as conversations, runner connections and Cloud state, on a single thread ([The user shard](../crates/backend-user-shard/src/lib.rs)). |
| Core | Everything Jush does for one principal's agents, on one thread: one for each user in the server, and each a program opens in its process ([The core](../crates/core/src/lib.rs)). |
| Backend machine | The machine that runs the backend or the machine manager. |

The [reading index](README.md) lists every design document by the question it
answers.
