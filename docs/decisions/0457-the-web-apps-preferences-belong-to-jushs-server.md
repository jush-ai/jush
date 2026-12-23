---
status: proposed
---

# The web app's preferences belong to Jush's server

Supersedes in part:

- 0443 (The core runs agents; Jush's product is built on it): its series, which
  gains this package.
- 0367 (Every capability of a core is a typed method of the SDK): the fields of
  `core.updatePreferences`.

## Problem

A program calls `core.updatePreferences` to set the time zone its agents'
commands run in. The type offers it 27 fields. Among them are the shortcuts of
Jush's web app, its color theme, the windows pinned to its taskbar and the width
of its file tree. The program's core stores and syncs all of them, and none does
anything there.

0443 moved the features of the web app out of the core one by one. The settings
of those features stayed behind.

## Decision

The core keeps the preferences it acts on. The others move to Jush's server. A
user of the web app sees no change.

| Stays in the core | What it does there |
| --- | --- |
| `commandLocale`, `colorScheme` | What commands and the browser run with |
| `resumeAtRetry`, `resumeAfterRestart` | Whether an interrupted turn goes on by itself |
| `compactIdle`, `idleCompactionLifetime`, `idleCompactionContext` | When an idle conversation compacts |
| `contextLimits` | How much context a model gets |
| `smallModel`, `smallModelSameProvider` | Which model `core.models.ask` uses |
| `hiddenProviders`, `hiddenModels` | Which models the lists that agents choose from leave out (0456) |
| `storage` | What is kept on devices, until 0443's eighth package |

| Moves to the server | |
| --- | --- |
| How the page looks | `appearance`, `language`, `outputSpeed`, `fileTree`, `taskbarPins` |
| How it reacts | `shortcuts`, `sendWhileRunning`, `enterOnPhone`, `showUnexpectedErrors` |
| What it remembers | `lastModel`, `lastProjectDevice`, `multiAccountWarned` |
| What the server does | `suggestedReplies` |
| What the browser reported | `locale` |

`locale` and `commandLocale` are one setting today, written by two parties: the
web app reports the browser's time zone, and a program names its own. The core
keeps one, `commandLocale`, and works in UTC and English without it. The server
writes it when a browser reports its time zone, and takes it from no page.

- The server keeps its part in the user's `list.sqlite`, which already holds
  what else the web app remembers. The database is then called `product.sqlite`,
  and its crate `backend-product-store`.
- The page keeps one route and one value, `preferences`. The server joins both
  parts in its answer, and writes each field of a change where it belongs.
- In the SDK, `core.updatePreferences` and `core.state.preferences` lose the
  fields that move.

### Data

- The split of the server's database, which no server has run yet, writes the
  two parts.
- A core that a program made with an earlier version drops the fields that move
  when it opens. A `locale` without a `commandLocale` becomes `commandLocale`.

## Spike

None run. Every reader of `preferences()` in `crates/` was read to fill the
tables.

## Prior art

- [Codex](https://developers.openai.com/codex/config-basic) keeps the shortcuts
  of its terminal interface in a table of their own, `tui.keymap`, apart from
  the agent's settings, in one file.
- The [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/typescript)
  takes options for the agent alone.

## Alternatives

- **Leave them, since an unused field does no harm.** Each new setting of the
  web app would still change the core's type and its stored form, and reach
  every program's release notes.
- **Rename the core's part to `settings`.** The name would be clearer, and every
  program would have to change a call that otherwise still works.

## Open questions

None.
