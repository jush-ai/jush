---
status: proposed
---

# Credentials are a plugin of Jush's server

## Problem

Alex's agent needs a key for an API:

```text
$ jush credentials request "Example API" --field 'token:secret:API token' \
    --reason "To read the build reports"
```

Alex's phone shows "Save the credential Example API". The sidebar marks
the conversation, and a card above the composer takes the key. When Alex
saves it, the command returns, and later commands pipe it with
`jush credentials read "Example API" token`. Settings › Credentials lists it.

All of this is in the core (0443 says it moves out): the
`user_credentials` and `credential_requests` tables, the
`jush credentials` group, the commands that wait for an answer, the
expiry of a credential kept for a while, the `/credentials` routes and the
SDK's `core.credentials`, `conversation.credentialRequests` and
`credential_request` event. A program's agents get `jush credentials`
whether the program asks the user for anything or not.

## Decision

Alex sees no change in the web app. A program's agents have no
`jush credentials`, the SDK has no credential methods or events, and a
program's page has no `decide` operation.

### The plugin

The server registers a plugin, `credentials` (`crates/plugin-credentials`),
after the built-in ones. The `jush-core` process does not.

- **The same commands.** `jush credentials list`, `show`, `request`,
  `save`, `read` and `remove` keep their arguments, help and output.
- **Storage.** Each credential is a value of the plugin, `credential.<id>`,
  that holds its name, note, fields, `keepUntil`, `lastUsedAt`, `createdAt`
  and `updatedAt`. Its values are the plugin's secret `<id>`, which the
  plugin host seals as it seals every plugin secret. A rename changes the
  value alone.
- **Requests.** A request lives in the plugin's memory while its command
  waits, as the wait does. When the server restarts, the commands end and
  so do their requests.
- **Expiry.** The plugin keeps one timer for the nearest `keepUntil`, as
  the core did.
- **The web app reads it as it reads any plugin.** The plugin's user state
  is the list that Settings › Credentials shows, with no secret value. Its
  user methods are `create`, `update`, `remove` and `reveal`. Its
  conversation state is the conversation's waiting requests, and its
  conversation method `answer` saves or declines one. Settings, the card
  and the `<credential>` block in a reply stay in the web app and read
  these, not the core's routes. The plugin's page package holds only the
  types generated from its manifest.

### What the core gains

Each of these is an interface that any program's plugin can use. None of
them knows about credentials. A program declares `fixed` and `opened` in
`definePlugin`, and sends the port messages with `call.ask`.

| Interface | What it does |
| --- | --- |
| `fixed` in a manifest | Every user has the plugin on, and Settings › Plugins does not list it. |
| `Request::Opened` | A plugin whose manifest says `opened` is asked once, as its user's core opens. The credentials plugin removes what expired while the server was down and starts its timer. |
| `PortMessage::WaitForUser { title }` | A plugin's command says that it waits for the user, until the plugin says it no longer does (`title: null`), the command ends, the conversation is archived or the core opens again. Until the user reads the conversation, the sidebar marks it and an ACP client that follows it is told the title with a link. The conversation's summary counts these as `waitsForUser` and `unreadWaitsForUser`, which replace `credentialRequests` and `unreadCredentialRequests`. |
| `PortMessage::Starter { message }` | A plugin asks whoever runs its core, the server or a program (`Starter::plugin_message`). The server answers its own plugins. A credential request reaches Alex's browsers as `notify` through it, by the same rules as before. A program's process refuses it. |
| `proved_lately` on a page method | A call of the method needs a caller who proved itself lately: a server session verified in the last five minutes, and never a program's page. The plugin's `reveal` is one, as the route it replaces was. |

### Data

- The server has not yet split its database into one core per user. The
  split writes each user's credentials as the plugin's values and secrets,
  and seals each one again for the plugin's secret.
- A core made by an SDK of 0.2.6483 or earlier drops its credentials and
  credential requests when it opens, as 0443 says.

## Spike

- **A command that waits for a person.** A plugin command whose `run`
  waited 150 seconds for an answer from outside returned it to the agent,
  and an abort of the turn reached the command's signal. The core limits
  only the wait for a plugin's lane, not a call.
- **Secrets.** A plugin command wrote a value with `write_secret` and read
  it back with `read_secret` in the same turn, and again after the core was
  closed and opened.

## Prior art

- MCP's [elicitation](https://modelcontextprotocol.io/specification/2025-11-25/client/elicitation)
  lets a server ask the user for input through the client, and requires
  URL mode for a secret: the user types it on a page of the server's, and
  it never passes through the client or the model. Jush's card is that
  page: the secret goes from the web app to the plugin, and the agent's
  command pipes it on without the model reading it.
- The [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/user-input)
  leaves every question to the user to the program's callback, which may
  wait as long as the user takes.

## Alternatives

- **The server's own tables and routes**, beside the core. The server would
  seal values on a second path, and the agent's commands would still need
  the plugin contract.
- **A card and a settings section in the plugin's page package.** The card
  would need a new place for a page to draw over the composer, which no
  program needs. The web app is Jush's product and may read its own
  plugin's state directly.
- **The sidebar's mark from the plugin's state.** The read marks and ACP
  are still in the core until their own packages, and both would then need
  the plugin.

## Open questions

None.
