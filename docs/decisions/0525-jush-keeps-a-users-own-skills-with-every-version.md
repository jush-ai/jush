---
status: accepted
---

# Jush keeps a user's own skills, with every version

## Problem

Alex's agent worked out how to print shelf labels: which driver to use, a
script, and a template. Alex asks it to keep that as a skill. Jush only takes
a skill from a Git repository, so Alex has to create one, give the agent a key
that can push to it, and add it as a source. Each correction is then a commit,
a push and `jush skills update`. The agent instead leaves the files in
`~/.agents/skills` on one laptop, where no other device has them, and where the
next agent's correction overwrites the last one with no way back.

## Decision

Jush keeps skills of the user's own. An agent saves a directory as a skill, and
each later save is a new version of the whole directory. Every version stays,
can be compared with any other, and can be brought back.

```text
$ jush skills save ./label-printer --note "Print shelf labels from a CSV file"
label-printer@1 saved in Global and on: 3 files, 4117 bytes

$ jush skills download label-printer
label-printer@4 is in /home/alex/label-printer: 3 files

$ jush skills save ./label-printer --base label-printer@4 --note "Wait for the printer between pages"
label-printer@5 saved in Global and on: 2 files changed

$ jush skills history label-printer
VERSION  SAVED                 BY     CONVERSATION  FILES CHANGED  NOTE
5        2026-03-04T15:10:00Z  agent  8d1c…         2              Wait for the printer between pages
4        2026-03-03T09:20:00Z  user   -             1              Restored version 2

$ jush skills diff label-printer@2 label-printer@5
$ jush skills restore label-printer@4
label-printer@6 saved in Global and on: 2 files changed
```

`name@number` names a version everywhere, by the name the skill has now. A name
alone is the newest, and `jush skills diff label-printer` shows what the newest
changed.

### What a version is

- **The whole directory at once**: `SKILL.md`, scripts, templates, and which
  files are executable, with a note, the time, and who saved it. An agent
  changes and tries its copy with the tools it has for any file, and saves once
  it works, so a version is a finished change and not every keystroke.
- **Never changed.** Versions count up from 1, and the newest is the one in
  use. Restoring version 4 saves its files as version 6, so nothing after
  version 4 is lost and the restore can itself be undone.
- **Not where the skill is or whether it is on.** Those are the user's
  settings. Restoring a version does not turn a skill on or move it.
- A save whose files are the same as the newest version's makes none.

### Two agents change one skill

`--base` says which version the copy came from. Two agents download version 4,
and the first saves version 5. The second's save is refused, changes nothing,
and prints the notes of the versions since and their diff. That agent puts its
change into what is there now and saves with `--base label-printer@5`. Jush
merges nothing: text that merges without a conflict can still be instructions
that contradict each other. A base stated wrongly loses nothing either, since
the version it replaces stays.

A save without `--base` is a new skill, and its name must be free among the
saved ones. A save with one whose `SKILL.md` has another name renames the skill
and keeps its history. `download` also takes a skill from Git. Saved without a
base, that copy is the user's own, which starts off while the other is on, as
any second skill of a name does.

### What an agent cannot do

It cannot delete a saved skill. No upstream has another copy, so deletion is
the one change that nothing undoes: the user does it in Settings, which asks
first and says how many versions go, and refuses when another was saved since.
An agent can turn the skill off. Whatever an agent does to a saved skill, the
user can undo.

### When an agent saves

An agent saves a new skill only when the user asks for it. Where work it just
did is worth keeping, it may ask the user whether to. It corrects a saved skill
without asking when following it showed that a step is wrong, and its reply
says so.

### Work in progress keeps its version

A skill's path on a device contains a hash of its files, so a new version has a
new path. Today the old directory goes as soon as a source is updated, and a
script that still runs from it fails. That is rare for a repository and would
be common here, since an agent often corrects the very skill it is using. So a
replaced version stays on the devices for a day. Each open conversation is told
the new path before its next request, as today, with the whole catalog of at
most 8,000 characters.

### What the user sees

Settings › Skills lists the saved skills of a place as its first pack. A row
opens the skill's history, laid out as the Changes window lays out commits: the
versions, the files a version changed, and the diff.

```text
Global
Available in every workspace
  ▾ Saved in Jush                                               2 skills  (on)
      label-printer                                              ⋯        (on)
      Version 5 · Prints shelf labels from a CSV file.
      invoice-check                                              ⋯       (off)
      Version 1 · Compares an invoice with its order.
  ▸ acme/skills              8f3a2c1                             ⋯        (on)

┌ History of “label-printer” ──────────────────────────────────────────────┐
│ Version 5 · Saved by an agent · March 4 at 3:10 PM     Open Conversation │
│  12   Print the first page.                       │ SKILL.md          M  │
│  13 + Wait until the printer reports idle.        │ scripts/print.sh  M  │
│  14   Print the next page.                        │──────────────────────│
│                                                   │ 5  Wait for the …  2h│
│                                                   │ 4  Restored ver…   1d│
│                                                   │ 3  Use the large…  1d│
│                                                     Restore This Version │
└──────────────────────────────────────────────────────────────────────────┘
```

The row's menu has History, Move To another place, which keeps the history, and
Delete. Settings has no editor for a skill's text: the user asks an agent for a
change, or restores a version.
A version an agent saved links to its conversation while that exists.
Deleting a workspace deletes its saved skills, as it does its conversations,
and its question says so.

### The design to build from

```rust
/// A saved skill, the plugin's value `saved/<id>`. Its id never changes, so a
/// rename keeps its history.
struct SavedSkill {
    added: u64,
    workspace: Option<WorkspaceId>,
    enabled: bool,
    current: Version,
}

/// One version. Each earlier one is a value `versions/<id>/<number>`, written
/// once, which names its files' blobs and so keeps them.
struct Version {
    number: u32,
    saved_at: Timestamp,
    by: Author,
    note: String,
    /// The version whose files it brought back.
    restores: Option<u32>,
    // name, description, disable_model_invocation, warnings and files, as a
    // skill of a source has them
}

enum Author { User, Agent { conversation: String } }

// crates/plugin-interface/src/port.rs
/// Every value whose key starts with `prefix`.
ListValues { prefix: String },
/// Makes every change in one transaction, or none when one's revision is not
/// the stored one. Replaces WriteValue and RemoveValue.
ChangeValues { changes: Vec<ValueChange> },
/// The files below `path` on the command's device, stored as the user's
/// blobs, without those named in `except`. Only a command may ask.
ReadJobDirectory { path: String, except: Vec<String> },
/// Writes `files` as the new directory `path` on the command's device, and is
/// refused where something is. Only a command may ask.
WriteJobDirectory { path: String, files: Vec<DirectoryFile> },
```

- **One change at a time.** Saves, switches and the end of a source's fetch each
  read which names are on and then write, so a user's instance runs them one
  after another. Two skills of one name are never both on.
- **A save** is one `ChangeValues`: the version in use becomes a value of its
  own, and `saved/<id>` takes the new one. When only the switch or the place
  moved meanwhile, the save tries again; when the version did, it is refused.
- **A deletion** removes the record and its versions in one `ChangeValues`, and
  the collection removes the blobs no other value names.
- **Reading a directory** hashes each file on the device and sends only what
  the user's blobs lack, as `jush attachment upload` does. It leaves out what a
  tool makes again or what belongs to one machine, such as `.git`,
  `node_modules`, `.venv`, `__pycache__` and `.env`, and names each on stderr. It refuses a symbolic link. Windows has no executable bit, so there a
  file keeps its base's, and a new file has none. The runner does not change.
- **On devices**, a plugin's set may hold two directories of one name with
  different contents. The replaced ones less than a day old are in it; an older
  one leaves with the set's next change. An instance sets it once as it starts,
  since a backend can end between a save and the set.
- **Stored data.** One schema step puts the Git sources under `sources/<id>`
  and adds the digest to the key of `plugin_directories`. The page's state
  gains `saved`, which an older open page ignores.
- **The history's window** is made of the Changes window's parts: its frame,
  its tree of files and its diff. `ChangeView` itself also holds a branch menu,
  a repository menu, uncommitted changes and the conversation's requests, none
  of which a skill has.
- **A page** learns a conversation's title and opens it through
  `PageContext.conversations`, for the link from a version.
- **Commands** treat the saved skills as the source `jush`:
  `jush skills disable jush --skill label-printer`.

## Spike

- **Does the order of writes hold?** A model ran every interleaving of two
  saves, a switch and a deletion, with one of them stopped after any step. With
  a write for each key, a crash could leave versions whose skill is gone. With
  one transaction, every end held each version exactly once or nothing, and two
  saves of one base never both succeeded.
- **Does history slow the catalog, which is read before every request?** A
  script filled a table of the same shape with 100 skills of 100 versions.
  Reading and parsing every value took 68 ms, the current ones alone 0.44 ms,
  and one skill's history 0.88 ms. So history has keys of its own, and
  `ListValues` takes a prefix.
- **What does keeping everything cost?** The 54 skills of a
  [public repository](https://github.com/obra/superpowers) have 399 versions.
  With one copy of each content they take 8.0 MB, half the versions add less
  than 8 KB, and nine in ten less than 27 KB. Git's packs take 1.8 MB for the
  same. So no version is ever removed to save space.

## Prior art

- **[Open WebUI](https://github.com/open-webui/open-webui/blob/8f8ff29/backend/open_webui/models/skill_history.py)**
  stores a snapshot per version, with its parent and a commit message, and a
  save names the version it expects, as here. Restoring moves a pointer back,
  so the newest version need not be the one in use. Here it always is.
- **[Hermes Agent](https://github.com/NousResearch/hermes-agent/blob/44d0c2d4/tools/skill_ledger.py)**
  logs the files before and after each change, by content. The log is not the
  write: a change whose log entry fails still happens, without a way back. Here
  the version is the write. Its list of directories to leave out, added after a
  virtual environment put gigabytes into the log, is where this one's starts.
- **[Letta Code](https://github.com/letta-ai/letta-code/blob/eafcee4/src/agent/memory-repair.ts)**
  keeps an agent's memory and skills in Git, with a worktree for each agent. A
  merge that conflicts starts another agent to repair the repository.
- **[OpenAI's skills](https://developers.openai.com/api/docs/guides/tools-skills)**
  are whole directories in numbered versions that never change, as here, with a
  pointer to the default one.

## Alternatives

- **A Git repository inside the server.** It would give history, diffs and
  packs, 6 MB smaller in the case above. It would also be a second store beside
  the blobs, with its own collection, backup and repair, and no transaction
  with the record of what is on. Branches and merges, its strength, are what
  this leaves out.
- **`jush skills edit` with SEARCH and REPLACE blocks on the server.** A second
  editor beside `jush file edit`, which cannot run the script it just changed
  or add a template that is no text.
- **A hidden file in the copy that remembers the base.** It saves the agent an
  option, but must be rewritten after each save and each merge, and a copied
  directory carries a wrong one.
- **One path for all versions.** No open conversation would need to be told of
  a save, but a script could change halfway through its run, and a conversation
  could follow old instructions with new scripts.
- **Keeping the last N versions.** It saves little, as measured, and loses the
  version that worked when an agent saves often.

## Open questions

None.
