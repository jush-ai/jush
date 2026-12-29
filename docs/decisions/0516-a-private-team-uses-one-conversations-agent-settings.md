---
status: accepted
---

# A private team uses one conversation's agent settings

Extends 0370 (A conversation names the commands its agents have), 0371 (A
program writes its conversations' system prompt), 0381 (A conversation runs
on a version of a program's plugin) and 0492 (Subagents are an optional
built-in plugin). Supersedes 0465 (Every subagent is a conversation) only
where a private member could set those three fields independently.

## Problem

Alex moves a print desk from the morning shift to the evening shift. The
writer gets the evening instructions and its commands go to the evening
printer. A proofreader the writer started yesterday still sends work to the
morning printer. Even a new assistant the proofreader starts does so. Each
member kept its own copy of the settings the writer had at the time.

## Decision

A program sets `systemPrompt`, `commands` and `pluginVersions` on the main
conversation. A private member at any depth reads those settings, including
a return to the defaults. Its profile still supplies its own model and
instructions. A change applies from the next model request and the next
command. A call already sent finishes where it started.

- `get` shows the effective settings. An `update` on a private member fails
  each of these fields with `setting_unavailable` and names the conversation
  to change. It doesn't redirect a write. Other fields keep their own results.
- A private member uses the original root, not the caller of its latest
  assignment. A shared worker is independent. Neither a loan nor a report
  grants access to the borrower's settings. A separate fork starts with the
  effective values at the fork, not a link to the original team.
- `subagents` supplies the settings scope on the index connection. It alone
  knows the membership and sharing rules. The store asks for the owner when
  reading settings or committing a change. The prompt, command selection,
  plugin routing and hooks, and metadata all use that owner. The core never
  reads plugin tables. Without a scope, a conversation owns its settings.

```text
member ID --> settings scope --> owner ID --> conversation settings
                                      |
                         change on the owner
                                      |
                  refresh live, opening and subscribed readers
```

A change waits for a member already opening with old settings. A later open
reads the new settings. A subscriber to metadata alone sees the change
without opening the member's tree. Don't visit unrelated transcripts or
write copies to descendants. A private member created or imported now needs
no local values. Old copies, including explicit edits, have no effect while
the member inherits. No schema migration, new wire field, runner change or
extra save by the program is needed.

## Spike

Two connections registered different versions of one plugin. On a private
team, the main conversation and its new member changed versions; a member
already working, a reopened member, and its new assistant ran the earlier
version's actual handler. Reopening a copy of a stopped core reproduced it,
as did importing an older core and then changing the main conversation.
Updating a member directly changed its handler alone. The existing index
already identifies the root independently of the caller and the profile.

## Prior art

- [tmux](https://github.com/tmux/tmux/blob/3.5a/options.c#L214-L227) looks up
  an option through its parent rather than copying every value on creation.
- [VS Code](https://github.com/microsoft/vscode/blob/1.100.0/src/vs/platform/configuration/common/configurationModels.ts#L895-L907)
  resolves the configuration for a resource and applies policy last.

Jush needs neither a chain of lookups nor local overrides for these three
settings. The plugin already knows the one owner.

## Alternatives

- Copy each edit into every member. That writes to idle conversations, can
  race creation, and leaves old copies wrong until another edit.
- Redirect edits to the main conversation. An application changing one
  proofreader would also change every other member without asking.
- Refresh only the prompt. A command might still run on the wrong node.

## Open questions

None.
