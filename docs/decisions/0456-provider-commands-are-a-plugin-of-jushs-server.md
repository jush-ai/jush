---
status: proposed
---

# The provider commands are a plugin of Jush's server

Supersedes in part:

- 0443 (The core runs agents; Jush's product is built on it): a provider's
  **Test** stays in the core, and so does what turns a provider or a model off.

This is the second half of 0443's seventh package. 0455 is the first.

## Problem

A program runs a support chat and pays for its models. A customer writes "use a
cheaper model from now on", and the agent finds `jush providers` in its index.
With it, the agent can turn off the program's provider entry, reorder its
accounts or delete it, for every conversation of the core.

The commands exist for one case: in Jush, the user who talks to the agent can
also change the entries, and may ask for that in the chat instead of opening
Settings › Providers. In a program, those are two people.

## Decision

`jush providers` becomes a plugin of Jush's server. A user of the web app sees
no change: the same commands, with the same words, do the same things. The
agents of a program have none of them.

The core keeps the provider entries, their keys and accounts, and the model
catalogs. A program manages them with `core.providers`, which stays whole.

```text
 jush providers edit "Team Gateway"
        |
        v
 plugin `providers`:  reads the arguments, prints the answer
        |  starter message
        v
 the server ──► the core's provider operations ◄── Settings › Providers
```

- The plugin holds what is about a command: its arguments, its help and what it
  prints. It asks the server for each step, as `conversations` does (0453).
- The server makes a change through the operation that Settings uses, so both
  keep one set of checks and words.
- The plugin is always on, as the commands are today.

### What stays in the core

0443 counted two more things among the provider commands. They stay:

- **Test.** `core.providers.test` sends one real request with an entry's key. A
  program wants it when it sets an entry up, and cannot build it: only the core
  can make a request with a key it holds.
- **What is turned off.** An entry or a model that the user turned off is left
  out of the model menu. The core also refuses it when an agent chooses the
  model of a subagent profile, and never picks it by itself for a title or an
  image. That is a rule on what agents choose, and a program can keep an
  expensive model from them with it. A profile that already names the model
  keeps running on it.

### The core's own words

Some refusals of the core sent the agent to `jush providers`, such as that of
`jush agent profiles create --model nope`. A program's agents no longer have
that command, so the refusal gives the answer itself:

```text
no provider entry offers the model "nope"; Alpha offers one, two; Beta offers two, three
```

### Data

Nothing stored changes. A conversation whose `commands` list names `providers`
keeps opening; in a program, the name then matches no command.

## Spike

None run. Read in the code before writing:

- Each command already goes through the operations that the settings page uses:
  `crates/core/src/provider_settings.rs`, the vault's for accounts, and the
  preferences for what the model menu shows.
- The subagent profiles (`jush agent profiles`) and the media commands, such as
  `jush image models`, share the lookup of an entry by its name with the
  provider commands. The lookup stays in the core with them.

## Prior art

- [OpenCode](https://opencode.ai/docs/providers/) sets up providers with a
  command that the user runs, `opencode auth login`, and in its configuration
  file.
- The [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/typescript)
  takes the model as an option of the program.

Jush keeps the commands for its own users, because its entries can be changed
from a phone, where the chat is quicker than the settings.

## Alternatives

- **Let programs leave `providers` out of `commands`.** They can today, and each
  has to know that it must.
- **Move the operations too, and give the core a list of ready providers**, as
  Demi did. 0443 decided against it: every application then built its own store
  of keys.

## Open questions

None.
