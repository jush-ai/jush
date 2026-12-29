---
status: accepted
---

# Antigravity Compat is a provider whose sessions `agy` keeps

Supersedes: nothing. 0375, 0376 and 0397 stay true of the `antigravity`
family.

## Problem

Alex talks to Gemini 4 Neon through Antigravity and comes back after lunch.
The `agy` process closed after five idle minutes, so Jush makes an empty
session, writes the whole history into `agy`'s own database, and has a new
process load it. The same happens after a restart, a Stop, an edit and a
compaction.

Google's terms allow running the unmodified harness through its supported
interfaces, with custom agents and MCP servers, and forbid "modifying or
bypassing the Antigravity runtime". Writing its private database is no
supported interface, and Alex's account may be suspended for it.

## Decision

A second subscription family, `antigravity-compat`, stands beside
`antigravity`. Its sessions are `agy`'s: `agy` keeps the history, compacts it
and opens it again, and Jush reaches them only through the Agent Client
Protocol (ACP). Jush's transcript is what the user sees, and no longer what
the model is sent. Jush still reads `agy`'s files, for the tokens of a
request and the sources of a search, and writes none of them.

```text
                     antigravity             antigravity-compat
history sent         Jush's blocks           agy's session
compaction           Jush                    agy
a new process        writes a database       session/load
an edit or a Fork    writes a database       session/fork at a message
agent prompt         Jush's alone            agy's, then Jush's
tools                Jush's shell            Jush's shell
models               Gemini and Claude       Gemini
```

### The mode is the provider

The user chooses the mode by choosing the provider, in the model menu. No
switch exists, so no conversation can have its history's owner changed under
it, and a runtime's answer to "who keeps the context" is a constant. A user
has one subscription entry of each family, so the two stand side by side
without a schema change. Moving a conversation between them is a model
switch.

Settings lists *Antigravity Compat* after every other subscription until an
account signs in. `FamilyRegistry` lists the families in the order they were
registered, no longer by name, and this one is registered last.

### One new fact in the provider contract

```rust
/// Who keeps what the model reads within the model's window.
pub enum ContextKeeper {
    /// Jush sends the history, and compacts it.
    Jush,
    /// The vendor's harness holds the history, and compacts it.
    Vendor,
}

pub trait ProviderRuntime {
    fn context_keeper(&self) -> ContextKeeper {
        ContextKeeper::Jush
    }
}
```

`agent-session` asks nothing else, and names no vendor. For `Vendor`:

- no threshold, refusal or idle time starts a compaction;
- the user's `compact` is refused, with the reason;
- leaving for a model whose window is too small still compacts first: the
  summary request runs on `for_compaction()`, which forks the session, asks
  there and lets the fork go.

### One new fact of a provider family

`ProviderFamily::keeps_sessions` says that an account's machine holds what its
conversations need to go on. Three things follow from it, and the pages read
it instead of a family's name:

- the provider has no Share, since a borrower's conversations would depend on
  the lender's machine;
- it has no Rotation: a session belongs to one account, and another account
  cannot go on in it;
- a sign-in or a proxy that gets the account a new machine asks first, and
  says that its conversations cannot go on.

### Inside `provider-antigravity`

One crate serves both families, since the process, the protocol, the MCP
channel, the sign-in, the models and the quota are the same. What differs is
one value, matched where a session opens, where a run ends and where `agy`
compacts:

```rust
enum Sessions {
    /// Written from Jush's blocks: `history.rs`, `record.rs`.
    Written,
    /// `agy`'s own: `kept.rs`.
    Kept,
}
```

`kept.rs` is new and holds two things. The first is the anchor, kept on the
transcript's blocks as an entry, the mechanism `record.rs` uses, under an
owner tag of its own:

```rust
struct Anchor {
    session: String,
    /// The agent whose session it is in Jush: a Fork copies the anchor to
    /// another one, which must not go on in the same session.
    node: String,
    /// The hash of the agent prompt the session was made with.
    agent: String,
    /// How many texts the user's side sent the session so far.
    texts: usize,
    /// The model's latest message of the turn.
    message: Option<String>,
    point: Point,
}

enum Point { Sent, Called, Ended }
```

The second is a pure function from a request's blocks, and from the number of
the user's texts that `session/load` replayed, to what to do:

```rust
enum Opening {
    /// No history: `session/new`.
    New,
    /// The session holds what the last anchor says and no more.
    Continue { session: String, texts: usize, from: usize },
    /// The session went on after the blocks end, belongs to the conversation
    /// this one was forked from, or has another agent prompt.
    Fork { session: String, at: Option<String>, texts: usize, from: usize },
    /// No session of `agy` holds the history.
    Refuse(Reason),
}
```

`from` is the first item the session was not given; the items after it are the
prompt. The number of texts only grows in a session, so it alone tells whether
the session went further than the blocks. It says nothing of an answer to the
last message: when that message has none on the transcript, as after
Regenerate, the session may still hold the old one. The message is then sent
again to a fork made where the last turn ended.

The blocks stay the only record of which session a conversation has. An edit
cuts the anchors with the blocks, and a Fork copies them, so neither needs
code of its own.

`Refuse` ends the request with an error of its own code, which no retry
follows and the page words in the user's language:

| Code | When |
| --- | --- |
| `history_foreign` | Another provider's model answered in the conversation |
| `history_gone` | The account has no such session, or not all of it |
| `history_inside_turn` | The history ends inside a turn the session went on from, as after editing a message sent while the model worked |

Jush never replays a history as text instead.

### Where the sessions live

A process's directory goes with the process, so the sessions' directories,
`conversations` and `brain`, are kept for the account and linked into each
process's directory as its sign-in is. `CliStart` gains the directories a
process shares with its account's others, which the placement makes and links.

They stand beside the account's directory, not in it:

```text
<home>/accounts/<account>/    the sign-in; signing in again replaces it whole
<home>/sessions/<account>/    conversations/ and brain/; signing in again keeps it
```

`<home>` is the home volume of the machine the account runs on.

ACP has no way to delete a session, so Jush deletes its files. Each process
leaves an empty marker, `of/<conversation>/<session>`, for the session it
opened. When the machine next starts a process after it connects, it deletes
the sessions of the conversations that are gone. The fork made for a
compaction's summary goes with its process.

What becomes of a session:

| What happens | The session |
| --- | --- |
| The process ends, the machine stops when idle, the backend restarts or Jush is upgraded | Stays |
| The sandbox or the backend dies | Stays: the manager checks the working disk and keeps it, and never boots an older one over it |
| The server loses power | Stays, but for what was not yet synced. One that lacks the last message Jush recorded is refused |
| The account signs in again on the Subscriptions machine | Stays |
| The account signs in again on a machine of its own, or moves to one | Goes: that sign-in makes a new machine (0411). Jush asks before it, and says so |
| The home volume is full | Stays, and the request fails |
| The conversation is deleted | Goes, once the machine next starts a process |
| The account or its provider is removed | Goes |

A session that is gone costs the conversation what the model remembers, not
what Jush shows. The conversation can still go on with a model of another
provider, which Jush sends its own blocks.

### Signing in

`agy`'s own login in a web browser is the only way. The family takes no
refresh token.

## Spike

Measured with `agy` 1.6.4 through `agy acp` with Gemini 4 Neon (Low), each
process in a `HOME` of its own with only `conversations` shared.

| Point | Result |
| --- | --- |
| A new process in another `HOME` | `session/resume` went on; the model knew every fact and tool result. |
| Killed (SIGKILL) during a tool call | Went on; the model knew the message, and that the command did not finish. |
| Canceled with `session/cancel` | The same. |
| `/compact`, then a new process | Went on from the summary. |
| Another system prompt | `session/resume` keeps the session's old prompt. `session/fork` takes the new one. |
| `session/fork` at a message | The new session holds the history up to the end of that message's turn and nothing after. The source stays. |
| What `session/load` replays | Every message in order, the model's with the ids a fork takes. 2.5 s for a short session, MCP server included. |
| The ids of the model's messages | The same live and replayed. |
| `/compact`, then `session/load` | Every message is replayed, those before the summary too. |
| Images of the user's messages | Not replayed, but a new process's model still sees them. |
| A tool call whose process was killed | Replayed as failed. |
| `session/fork` while another process has the session open, and without loading it first | Works. |
| A session that does not exist | Error `-32002`. |
| `tools: []` without `excludeDefaultComponents` | The model has the same tools as with it: Jush's shell, `list_resources`, `read_resource` and `manage_task`. Asked to read a file of the machine by any tool, it called only Jush's shell. The first request is 1,865 tokens longer. |

Not measured: `agy`'s own compaction as the window fills, how long
`session/load` takes for a long session, whether Google's cache serves the
first request after it, and Claude models, whose reloaded sessions fail in
[antigravity-cli#1281](https://github.com/google-antigravity/antigravity-cli/issues/1281).
The family offers Gemini models only until that is settled.

## Prior art

- **T3 Code** and **Zed** run `agy acp` as an ACP client and leave the
  session to it.
- **Google** answered a client with a custom agent, a local MCP server and
  `session/resume` that its base setup fits the terms
  ([antigravity-cli#2301](https://github.com/google-antigravity/antigravity-cli/issues/2301)).
  For an agent with none of `agy`'s own tools and one MCP server, it named the
  custom agent's `tools` and `mcpServers` as the way
  ([antigravity-cli#2690](https://github.com/google-antigravity/antigravity-cli/issues/2690)).
  For runs nobody starts, such as a schedule's, it advises an API key
  (antigravity-cli#2301). It has not judged Jush's setup, and says that a
  permitted one may still be suspended by mistake.

This departs from an ACP client in one way: the tools are Jush's, since the
machine `agy` runs on is not the user's device.

## Alternatives

- **A switch on the `antigravity` entry.** An open conversation would change
  its history's owner with it, and each layer would have to ask which mode
  the conversation, not the provider, is in.
- **A crate of its own.** It would copy the process, the protocol, the tools
  and the sign-in.
- **One such mode for Claude Code and Codex too.** Claude Code's terms
  name no such rule, and Codex runs no harness. `ContextKeeper` is all they
  would share, and is there when one needs it.
- **Read the session's last step from `agy`'s database.** `session/load`
  gives the same through the protocol.
- **Replace `antigravity`.** It loses edits inside a turn, account rotation,
  sharing, and moving a conversation in from another provider.
- **Move the sessions to the new machine at a sign-in.** Two machines would
  have to run at once, for a sign-in few accounts do. The warning comes first.

## Open questions

None.
