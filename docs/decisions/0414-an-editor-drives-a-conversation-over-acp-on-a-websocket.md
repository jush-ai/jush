---
status: proposed
---

# An editor drives a conversation over the Agent Client Protocol on a WebSocket

## Problem

Alex writes code in Zed on a laptop and runs Jush on a server. To ask Jush
for a change, Alex leaves the editor, opens the conversation in a browser
tab, sends the message there, and comes back to the editor to read the diff.
Zed's agent panel, which shows a plan, each tool call and each edit as it
happens, speaks the Agent Client Protocol (ACP, <https://agentclientprotocol.com>),
and Jush does not.

Jush already speaks ACP, as a client: `crates/provider-antigravity` drives
`agy acp` over its standard input and output. No route lets anything drive a
Jush conversation except the page, and nothing outside a browser can sign in.

## Decision

A signed-in ACP client drives Jush conversations over a WebSocket at
`/api/acp`. The transport is the WebSocket profile of ACP's remote transport
draft ([RFD](https://agentclientprotocol.com/rfds/streamable-http-websocket-transport)),
and Jush adds only what the draft leaves to each implementation:
authentication, keepalive, and which device a session runs on. Every message
is ACP's own, so once the draft settles, aligning with it changes the
handshake module alone.

### What the user sees

Alex signs Zed in once (the sign-in is below) and opens Zed's agent panel on
`~/src/shop`, a folder of the paired laptop:

1.  Alex asks: "Make the cart total include tax."
2.  Zed shows Jush's reply as it streams, the commands it runs and the diff of
    `cart.ts`. The edit is already on the laptop, made by its runner.
3.  The conversation is in Jush's sidebar, under the project `shop`. Alex
    opens it on a phone, reads the same transcript and sends the next
    message from there.
4.  Alex quits Zed in the middle of a turn. The turn goes on. When Alex opens
    the conversation in Zed again, Zed loads it, with the end of the turn.

What Zed shows comes from the conversation's root agent. A subagent shows as
the root's tool call that started it, with its answer as the call's result.

### Signing in: a session, as a browser's

An ACP client signs in as a browser does: it holds a web session. Nothing new
holds an account's authority.

-   The client's session is in **Settings › Account › Signed-In Browsers**,
    named for the client and computer it signed in from, such as *Zed on
    alex-laptop*, with when it signed in and was last active. **Sign Out…**
    ends it and closes its connections with `session_ended`, as it closes a
    page's.
-   The client sends the session's token as `Authorization: Bearer <token>`
    on the upgrade. A cookie is never set or read on `/api/acp`.
-   The upgrade renews the session, as a request does: an ACP client makes no
    other request, so a session that only upgrades would otherwise expire 30
    days after it signed in.
-   An upgrade without `Origin` passes the origin check already, as every
    non-browser request does (`crates/backend-http/src/gate.rs`). One with an
    `Origin` other than the product's is refused, so a web page cannot use a
    token it does not have anyway.

Why a session and not a new token: the agent behind an ACP connection runs
any command on any of the user's devices and uses their credentials, without
asking (0393). A token limited to ACP would therefore hold everything a
session holds, under a second name, a second list in Settings and a second way
to revoke it.

A client gets its session by a sign-in code, the way a runner gets its device:

```text
$ jush-runner acp sign-in --server https://jush.example.com
To sign in, open https://jush.example.com/sign-in-client#k3J9-x7Qp
and confirm "Zed on alex-laptop". Waiting…
Signed in as alex@example.com.
```

The page at that address asks a signed-in browser, verified in the last five
minutes as a handoff code requires, to confirm the client's name. It says
that whoever started the sign-in gets the account, and to cancel a code that
a website or another person gave, since a device code is how an account is
phished. The
confirmation opens the session and hands its token to the waiting client,
which stores it in a file only its user reads. The waiting client and the code
follow a runner's pending claim (`crates/backend-runners/src/claims.rs`): 128
random bits, single use, short-lived, ten tries a minute per user. The client
side of the sign-in is `jush-runner acp`'s (0415).

### The transport

The WebSocket profile of the draft, as Jush serves it:

| Point | Jush |
| --- | --- |
| Endpoint | `GET /api/acp` with `Upgrade: websocket`, under `/api` as every route is, behind the session gate. |
| Version | No subprotocol: the official SDK's client negotiates none, so requiring one would refuse it. The protocol's version is `initialize`'s, and the transport's is the draft's `Acp-Protocol-Version` header once the draft defines it. |
| Connection | `Acp-Connection-Id` in the 101 response, a random id the connection logs under. |
| Framing | One JSON-RPC message per text frame. A binary frame is ignored. A batch (a JSON array) is answered `-32600` with `id: null`. |
| Order | `initialize` first. Anything before it is answered `-32600`. |
| Keepalive | A WebSocket ping after 30 seconds of silence, the page connection's heartbeat interval (`crates/backend-user-shard/src/tuning.rs`), which keeps a proxy's idle timeout from closing a quiet turn's connection. |
| A dropped connection | The connection's sessions stop being followed. Their conversations go on. Messages in flight are lost, as the draft's v1 allows, and `session/load` brings the client up to date. |
| Loaded sessions | A connection follows a session while a prompt of it runs, and the latest one it loaded or created; it lets an idle one go when another is loaded, and on `session/close`. |
| Sign-out | The connection closes with code 4401 and reason `session_ended`. |

### What ACP maps to

An ACP session is a conversation; its id is the conversation's id. The ACP
connection is a client of the conversation lane, as the creation of a
conversation with its first message already is
(`crates/backend-user-shard/src/conversation/lane.rs`): it hands the
conversation's agent connection the frames a page's lane would, and turns
the root's transcript patches into ACP's updates. No second implementation of
a send, a stop or a restore exists.

| ACP | Jush |
| --- | --- |
| `initialize` | Protocol version 1. Agent capabilities: `loadSession`; prompts take images and embedded context. No `authMethods`: the upgrade authenticated. |
| `session/new { cwd, mcpServers, _meta }` | The id of a conversation that does not exist yet: as on the page, a conversation is created with its first message, so an editor that opens its panel and sends nothing leaves nothing in the sidebar. Its target is the device `_meta["jush.dev/device"]` names, a device of the user's, at `cwd`; without it, the Cloud. Its model and workflow are the starting choices, which the backend owns and the page reads; when the remembered model is no longer offered, or none was ever chosen, `session/new` is refused with the reason, and no other model takes its place. A remembered workflow the directory no longer has is No Subagents, as on the page. The backend remembers the model a conversation's first message is sent with, where it accepts the send from the page or an editor, as ChatGPT and Claude remember one, so a user who has sent one message has a choice to start from. `mcpServers` is ignored: Jush's capabilities are its plugins. |
| `session/load` | The conversation, restored as an `open` restores it, its root transcript replayed as updates, then the answer. For a conversation on a paired device or in a project, a `cwd` other than its directory is refused with the device and directory it works in. A Cloud conversation outside a project has no directory an editor could name, so its `cwd` is not compared. A failed follow fails the load. |
| `session/prompt` | A `send` with a new message id, which is its turn's id. Text is the message; an image is an attachment; an embedded resource is an attachment named by its file's name, its path in the text. The answer waits until its own turn has ended and the conversation's whole tree is idle, so a subagent's report and the root's answer to it come within the prompt: `end_turn`, `cancelled` after a stop, or the turn's error. |
| A prompt while a turn runs | Queued, as the page's send is queued. A stop also takes this client's queued prompts away, each answered `cancelled`. |
| A rewritten answer | A provider that retries after streaming part of an answer drops that part from the transcript. ACP cannot take text back, so the editor gets a line saying the answer starts over, then the new answer; `session/load` shows the final one alone. |
| `session/cancel` | `abort`. |
| Session settings | The model and its effort as session config options, from the model menu's catalog. A choice made in the editor is remembered as the page remembers one. |
| `session/request_permission` | Never sent: an agent asks no permission (0393). |
| A credential request | An `agent_message_chunk` with the conversation's link, where the page's card takes the secret: ACP has no channel for one. |
| Client `fs` and `terminal` | Never called. Files and commands are the target's, through device access, as for the page. |

Transcript blocks become updates as follows:

| Block | `session/update` |
| --- | --- |
| `Text` | `agent_message_chunk`, one per appended piece |
| `Thinking` | `agent_thought_chunk` |
| `ToolCall` | `tool_call`, then `tool_call_update` as it runs and ends. Its kind comes from the command: `execute` for a shell, `edit` with a diff for a file change, `read`, `search`, `fetch`, else `other`. |
| `User`, `Steer` | `user_message_chunk`, during `session/load` and for a message sent from elsewhere, such as the phone |
| `Error` | `agent_message_chunk` with the error's text; a failed turn answers its prompt with a JSON-RPC error. |
| Every other block | Nothing: they are hidden from the user on the page too, or show usage the panel has no place for. |

### Where the code goes

-   ACP's messages are the official `agent-client-protocol-schema` crate's
    (Apache-2.0), and follow upstream by a version bump.
    `provider-antigravity` keeps its own reader of `agy`'s messages for now:
    it reads them tolerantly, as a client reads a server's, and the schema
    refuses shapes it accepts today. Moving it is its own change, once it has
    run against `agy`.
-   `backend-http/src/acp.rs`: the upgrade, the bearer session and the
    transport table above, on axum's WebSocket as the page connection's.
-   `backend-user-shard/src/acp/`: the connection, its sessions and the
    mapping above, served on the user's shard as a conversation lane is.

An older page meets nothing new. A client whose session is signed out or
expired is refused with 401 at the upgrade and signs in again.

## Spike

-   **Whether the official server can carry Jush's connections.**
    `agent-client-protocol-http`'s `AcpHttpServer::new` takes a factory
    `Fn() -> C` that receives nothing of the request, so the session the edge
    resolved cannot reach the connection it makes, except through a
    task-local beside the router. The router also serves the Streamable HTTP
    methods on the same path. The edge serves the WebSocket itself, as it
    serves the page connection, and takes only the schema crate: the
    WebSocket profile is the upgrade, a header and one message per text frame.
-   **Whether Zed draws a remote session's diffs.** Not run here, for want of
    Zed on the build machine. A tool call's `diff` content carries its path,
    old and new text, so it does not depend on the file being open; the
    acceptance checks it in Zed on a paired laptop.

## Prior art

-   **Goose** ([`block/goose`](https://github.com/block/goose)), the draft's
    reference implementation, serves `/acp` with the official
    `agent-client-protocol-http` server (2.2.0) and schema crate.
    -   It authenticates with one shared secret in `X-Secret-Key` or
        `?token=` (`crates/goose/src/acp/transport/auth.rs`), and checks a
        WebSocket upgrade's `Origin` against loopback or a list. Jush uses
        the account's sessions instead, since it has many users, and keeps
        tokens out of URLs, which access logs hold.
    -   It sends no ping, and the SDK's server ignores them. Jush pings,
        because a quiet turn behind a proxy would otherwise be cut.
    -   A dropped connection detaches its sessions, which `session/load`
        resumes, but cancels a turn in progress
        (`crates/goose/src/acp/server.rs`). Jush lets the turn go on: the
        conversation has other clients, the page and the phone, and a turn
        never depends on who watches it.
    -   It takes the client's `cwd` when it exists on the server, and imposes
        its own when the path means nothing there
        (`crates/goose/src/acp/server/new_session.rs`). Jush names the device the
        path belongs to instead.
-   **The official Rust SDK**
    ([`agentclientprotocol/rust-sdk`](https://github.com/agentclientprotocol/rust-sdk),
    5.9.0): transports are a separate crate, `agent-client-protocol-http`,
    whose server is an axum router that sets `Acp-Connection-Id` and ignores
    binary frames, with no authentication hook. Its client negotiates no
    subprotocol, which is why Jush requires none.
-   **acpremote** ([`vcoderun/acpkit`](https://github.com/vcoderun/acpkit)),
    what people use while editors take no URL: `Authorization: Bearer`, or a
    `bearer.<token>` subprotocol for browsers, which cannot set headers. It
    predates the draft (`/acp/ws`, no `Acp-Connection-Id`).
-   **Sign-in**: `gh auth login`
    ([`cli/cli`](https://github.com/cli/cli/blob/trunk/internal/authflow/flow.go))
    and `codex login --device-auth`
    ([`openai/codex`](https://github.com/openai/codex/blob/main/codex-rs/login/src/device_code_auth.rs))
    print a link and a one-time code that the user confirms in a signed-in
    browser, while the program waits. Codex warns to cancel a code someone
    else gave. Jush's runner pairing already works this way, and the client's
    sign-in follows it.

## Alternatives

-   **Our own protocol on the page connection's lanes.** No editor speaks it,
    and every ACP client would need a translator outside Jush.
-   **Streamable HTTP first.** The draft requires HTTP/2 and two levels of SSE
    streams, and leaves the SSE framing unwritten. Servers may offer the
    WebSocket profile alone.
-   **An access token for ACP only.** See Signing in: it would hold what a
    session holds.
-   **The runner's device token.** Any process of the computer's user can read
    it, and today it only lets the backend command the computer; using it to
    drive the account's agents would let anything on one paired computer
    reach every device and credential of the account.

## Open questions

-   **Signed-In Browsers** would list editors too. Keep the name, or rename it,
    by the products that list both (for example *Where You're Signed In*)?
    *Devices* is taken by paired computers.
-   Should a conversation an ACP client started be marked in the sidebar?
-   `session/list`, for a client that offers past sessions: the sidebar's
    conversations, all of them or only those an ACP client started?
