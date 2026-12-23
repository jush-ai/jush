---
status: proposed
---

# A program adds the Jush plugins it wants

Supersedes in part:

- 0443 (The core runs agents; Jush's product is built on it): "optional
  packages" are plugins that a program names, not npm packages of their own.
- 0455 (The attachment commands are a plugin): `attachments` is always on in
  Jush's server, and in a program only when the program adds it.
- 0370 (A conversation names the commands its agents have): the Jush commands
  that a program's agents have without a list.

This is 0443's ninth package.

## Problem

A program runs a team's chat bot in a Linux container and starts Jush with one
plugin of its own:

```ts
const jush = await Jush.start({ plugins: [chat] })
```

Its agent reads about ten more groups of commands, which nobody asked for:
`jush attachment`, `audio`, `browser`, `file`, `image`, `mobile`, `skills`,
`video`, `web` and `widget`. It can try to open an iOS simulator in the
container. It can answer a question with a chart, which the chat shows as the
text `<widget … />`.

The program can name the commands of each conversation with `commands`. It then
has to know Jush's groups to leave them out, and to repeat the list for every
conversation.

## Decision

A program's core has no plugin of Jush's until the program adds it, in the list
that holds its own:

```ts
import { Jush } from '@jush-agent/sdk'
import { browser, file, web } from '@jush-agent/sdk/plugins'

const jush = await Jush.start({ plugins: [browser, file, web, chat] })
```

Without them, an agent has `jush agent`, `jush history`, `jush shell` and the
program's own commands. A user of the web app sees no change, since Jush's
server adds every plugin.

### The plugins

| Import | What it gives |
| --- | --- |
| `file` | `jush file edit` and `view` |
| `web` | `jush web`: searches the web and fetches pages |
| `browser` | `jush browser`, and the browser window |
| `mobile` | `jush mobile`: simulators and emulators, and their window |
| `image`, `video`, `audio` | `jush image`, `jush video`, `jush audio` |
| `skills` | `jush skills`, and the skills an agent reads of |
| `attachments` | `jush attachment`: files between a device and the conversation |
| `widget` | `jush widget`: charts and small pages in a reply |
| `changes` | The Changes window, and `changes.of(conversation)` |
| `fileBrowser` | The Files window |

`widget`, `changes` and `fileBrowser` show something only on a page with
`<jush-conversation>`. A window that such a page may show needs its plugin, too:
`allow: ['browser']` without `browser` shows none.

- A plugin that a program adds is on in every core of the process.
  `core.plugins.enable` still turns one off in one core, except `attachments`,
  which has no switch (0455).
- `commands` still narrows a conversation. Without a list, its agents have every
  command of the plugins that the program added.
- The model sees a file a user sent when it can read that kind of file, as
  before. For an agent to open one with a command, the program adds
  `attachments`, or a command of its own that sends `save_attachment`.

### `conversation.changes`

It moves to the plugin that shows it, with the same methods:

```ts
import { changes } from '@jush-agent/sdk/plugins'

const tree = await changes.of(conversation).status()
```

The core refuses these calls with `plugin_disabled` while the plugin is not
there or is off. Only `branches` answers either way: in Jush's web app, the
status bar of a subagent names the branch of its folder, also for a user who
turned Changes off. `conversation.files` stays, since it reads the machine an
agent works on.

### Where the plugins are

```text
 jush-core, a program's process           Jush's server
 +----------------------------------+     +----------------------------+
 | built-in-plugins: each waits for |     | built-in-plugins: all on   |
 | PUT /plugins/{id} {builtIn:true} |     | and the server's own       |
 +-----------------+----------------+     +--------------+-------------+
                   |                                     |
                   v                                     v
 +----------------------------------------------------------------------+
 | the core: links no plugin                                            |
 +----------------------------------------------------------------------+
```

- The list of plugins leaves the crate `core` for a crate of its own,
  `built-in-plugins`, which the server and `jush-core` link. A change of the
  browser plugin no longer recompiles the core.
- The SDK declares a built-in plugin on the route that declares a program's own,
  with `{ "builtIn": true }` in place of a manifest. The process registers its
  own code for that id.
- Several programs of one `jush-core serve` share what each of them adds, as
  they share their own plugins today. A plugin nobody adds any more leaves when
  the process starts again.
- `pluginVersion` applies to a program's own plugins. A built-in one is always
  its process's.
- A program cannot give a plugin of its own the id of a built-in one, as today,
  since both would read the same stored values. It can name a group of commands
  `browser` while it does not add Jush's.

The code and the device programs of all twelve stay in the SDK's platform
package. See "Alternatives" for a package of each.

### Data

Jush's server stores nothing new.

A core that a program made with an earlier version opens without the plugins
that the program does not add:

- Nothing of theirs is deleted. A program that adds `skills` later finds the
  skills its core had.
- A conversation that is forked or deleted meanwhile takes what such a plugin
  keeps of it along, as with a plugin that a user turned off: a fork keeps its
  widgets.
- A conversation whose `commands` name `browser` keeps the name. Its agents have
  the command once the program adds `browser`.
- A window or a block of a plugin that is not there shows as one of a plugin
  that a user turned off.

To keep what its agents had, a program adds the ten plugins that have commands.
The release notes say so with the line to copy.

## Spike

- **What an agent reads today.** On this branch, with the device programs of
  the published SDK 0.3.6551, the first request of a conversation without
  `commands` names the ten groups above and has 4,921 characters. With
  `commands: []` it has 2,852.
- **What the plugins weigh.** The published package for Linux on x86-64 is a
  download of 68.4 MB. The device programs of `browser`, `mobile`, `web` and
  `file` are 19.7 MB of it. The other eight plugins have none.
- **Adding a plugin while a process runs.** Read in the code: the registry
  (`crates/plugin-host/src/registry.rs`) already takes a program's plugin at any
  time, and every open core adopts it. A built-in plugin has the same type.
- **A list that names a command nobody has.** A conversation created with
  `commands: ['nope', 'browser']` in a process without the browser ran as one
  without either.

## Prior art

- The [OpenAI Agents SDK for
  JavaScript](https://openai.github.io/openai-agents-js/guides/sandbox-agents/concepts/)
  has `filesystem()`, `shell()`, `skills()` and others as functions of its own
  package, which a program lists in an agent's `capabilities`. A list replaces
  the default, which is the file system, the shell and compaction.
- The [Claude Agent
  SDK](https://code.claude.com/docs/en/agent-sdk/typescript) takes the names of
  its built-in tools in `tools`, or a preset with all of Claude Code's.

Jush departs from both in having no default beyond the shell. Its shell is the
one tool, and a default list would change under a program with a release of
Jush, which is what 0443 ends.

## Alternatives

- **An npm package for each plugin**, such as `@jush-agent/browser`. Four of
  them have programs for six platforms, which makes 36 packages to publish at
  one version beside the SDK. A program would save at most 19.7 MB of 68.4 MB,
  and could install a browser that does not fit its core.
- **Everything on, and a list to leave out.** The next plugin of Jush's would
  reach every program again.
- **A small default, such as `file` and `web`.** A chat bot that never edits a
  file would still have to turn it off.
- **Keep `conversation.changes` in the core.** It would be the one method of a
  built-in plugin that works without the plugin.

## Open questions

None.
