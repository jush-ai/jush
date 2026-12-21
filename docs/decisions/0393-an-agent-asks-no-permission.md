---
status: proposed, superseded in part by 0443
---

# An agent asks no permission

Supersedes:

- 0071 (A call that waits for the user's permission holds until the user
  allows it), all of it.
- 0205 (A permission covers a whole capability), what 0250 and 0298 left of
  it.
- 0231 (A conversation another one reaches may answer it), all of it.
- 0298 (An agent sees every device and is allowed one at a time), the part
  that asks for each device.

## Problem

Alex asks a conversation to add a skill source and then to save the API
token it finds into a credential. The agent runs `jush skills add`, and a
card asks Alex to allow Manage Skills. Alex is in another conversation, so
the work waits until Alex comes back and clicks Allow. Then `jush credentials
save` stops for Use Credentials, and `jush device shell --device build-box`
stops for the build machine. A new conversation asks all of it again.

Each card asks about work Alex asked for. Meanwhile the same agent runs any
shell command on the device without asking: it can read `~/.ssh`, delete the
project or install anything. The cards guard less than the shell already
gives away, so Alex allows them without reading. They protect nothing and
cost every conversation that runs while Alex is away.

## Decision

No command of an agent asks the user for permission. The categories go, and
so does the device's allowance:

| Was asked for | Command |
| --- | --- |
| Use Credentials | every `jush credentials` command |
| Manage Providers | `jush providers` commands that change an entry |
| Manage Skills | `jush skills` commands that change a source or a skill |
| Change Subagent Profiles | `jush agent profiles create`, `edit`, `delete` |
| Change Its Workflow | `jush agent workflows use` |
| Use "build-box" | `jush device attach`, and `shell --device` on a device the conversation does not reach |

- An agent attaches any of the user's devices with `jush device attach` or
  by naming it in `shell --device`, as the user attaches one on the page.
  Detaching it on the page still takes it away from the conversation.
- A credential request stays. The agent asks the user to type a secret only
  the user has, so it is not a permission: the card is how the secret
  reaches Jush without passing through the conversation. Its call does not
  hold the agent's turn, as it never did: the call moves to the background
  after its window, and the answer ends the command, which wakes the agent.
- Settings › Notifications' switch "Jush needs permission" becomes "The agent
  asks for a credential", and keeps its value.
- A transcript keeps the rows of the decisions made before, such as "You
  allowed this conversation to manage skills". Nothing writes such a row
  anymore.

What remains of the requests is one kind, the credential request, and it
takes that name everywhere: in the database, the protocol, the routes, the
code and the notification switch.

### Design

- `command-declarations`: `Category`, a group's `permissions`, and a leaf's
  `permission`, `permissionField` and `bringsDevice` go, with their checks
  and the help's Permission note. `device-interface`'s builders lose
  `permission`, `permission_when` and `brings_device`, and `RpcInvocation`
  loses `brought`: a handler that acts on a named device resolves it itself.
- The held call goes: `PortRequest::AwaitsUser`, `RpcPort::awaits_user` and
  `ShellEnvironment::awaits_user`, with what the runner client kept of the
  calls that waited. A `shell` call's window and a command's silence report
  run as they do for any command.
- `backend-user-shard`: the dispatch runs the handler once the command set
  checked the call. A `shell` call that names a device the conversation does
  not reach attaches it and runs.
- `backend-permissions` becomes `backend-credential-requests`: a credential
  request, its answer and its withdrawal, and the agent's save and read of a
  credential. The check, the grants, the held calls, the denials a user's
  action made and the decisions' messages go.
- `backend-database`: `permissions.rs` becomes `credential_requests.rs`. The
  migration drops `permission_requests` and `permission_grants` and creates
  `credential_requests` with the columns a credential request needs: its
  conversation, name, ask, time and whether it was read. It copies
  nothing: every start withdraws the credential requests left, since their
  commands ended with the run before, and the calls the permission and device
  requests held ended when the backend stopped for the upgrade.
  `push_subscriptions.needs_permission` becomes `asks_for_credential`.
- `web-api-protocol`:

  ```rust
  pub struct CredentialRequest {
      pub id: CredentialRequestId,
      pub name: String,
      pub reason: String,
      pub fields: Vec<CredentialField>,
      pub keep: Keep,
      pub renewal: bool,
  }

  pub struct ConversationCredentialRequests {
      pub revision: u64,
      pub requests: Vec<CredentialRequest>,
  }

  /// `POST /conversations/:id/credential-requests/:request`, tagged by
  /// `answer`.
  pub enum CredentialRequestAnswer {
      Save { values: BTreeMap<String, String> },
      Decline,
  }
  ```

  `RequestedValues`, `PermissionDecision`, `DecidePermission` and
  `RequestingAgent` go, and the error code `permission_request_not_found`
  becomes `credential_request_not_found`. A credential request no longer
  keeps the command line and the agent that ran it: only the permission card
  showed them.

  A conversation's summary counts `credentialRequests` and
  `unreadCredentialRequests`, and its metadata carries
  `credentialRequests`. `PushMessage::Permission` becomes
  `PushMessage::CredentialRequest { conversationId, title, request, name }`,
  `PushAsk` goes, and `PushEvents.needsPermission` becomes
  `asksForCredential`.
- `shared-types`: `AgentMessageEvent::Permission` and `PermissionOutcome`
  stay, since transcripts hold them.
- `web-ui`: `permissions/` becomes `requests/`, holding the credential card
  and the card that asks to turn on notifications. `PermissionRequestCard`,
  `RequestCard` and the cards' title words go. The receipt rows keep their
  words for the categories they name, which move into the transcript's
  catalogue, a plugin's among them.
- `web`: a page's stored notification settings with `needsPermission` read
  it as `asksForCredential`.

An older page meets a newer backend only until it reloads, which the
release's version check asks for.

## Spike

None.

## Prior art

- [OpenHands](https://github.com/All-Hands-AI/OpenHands) runs every action
  without asking by default; its confirmation mode is off unless the user
  turns it on.
- Claude Code and Codex CLI ask before commands by default, and each has a
  mode that asks nothing (`--dangerously-skip-permissions`, `--yolo`) for
  work that should run while the user is away. Jush asks nothing about the
  commands it runs on a device already; this record extends that to the
  commands that act on Jush itself, with no mode to switch.

## Alternatives

- **A setting that turns the cards back on.** It keeps the whole mechanism
  for a switch that protects nothing the shell does not already give away.
- **Keep asking for devices only.** A device the agent attaches is one the
  user paired to Jush for work; the user sees it attached and detaches it.
  The card asked the same question for every conversation again.
- **Keep the old names for the credential requests.** One concept would keep
  a name that says something else.

## Open questions

None.
