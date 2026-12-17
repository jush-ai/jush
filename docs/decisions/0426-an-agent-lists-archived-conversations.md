---
status: accepted
---

# An agent lists archived conversations

Supersedes: 0088 (An agent sends a message to another conversation), the part
that leaves archived conversations out of `jush conversation list`; 0250 (Using
other conversations asks nothing), the same.

## Problem

Alex asks an agent to tally what past conversations about the checkout service
cost and what they decided. Most of those conversations are already archived.

`jush conversation history` and `jush conversation cost` already accept an
archived conversation's id, and the user's search index already indexes archived
conversations alongside active ones. Yet `jush conversation list` omits every
archived conversation—both when listing pages and after searching with words—so
the agent has no way to find an archived conversation's id. When searching with
words, archived hits also count toward the fifty-result search cap before `list`
discards them, which can drop active matches.

## Decision

`jush conversation list` lists all of the user's conversations—active and
archived—by default, newest change first, and shows when each archived
conversation was archived. Passing `--archived` lists only archived
conversations, last archived first, matching the sidebar's Archived list.

```text
$ jush conversation list checkout
ID        TITLE                   WORKSPACE  PROJECT  STATUS     ARCHIVED              CHANGED
6f1c…     Fix the cart total      Work       shop     idle       -                     2026-10-21T18:04:12Z
2a9e…     Cache the checkout      Work       shop     completed  2026-10-14T11:06:12Z  2026-10-14T10:55:03Z

$ jush conversation list --archived
ID        TITLE                   WORKSPACE  PROJECT  STATUS     ARCHIVED              CHANGED
8c4d…     Migrate billing table   Work       shop     completed  2026-10-19T09:12:40Z  2026-10-11T16:20:00Z
2a9e…     Cache the checkout      Work       shop     completed  2026-10-14T11:06:12Z  2026-10-14T10:55:03Z
```

* **Default (`jush conversation list [words]`)** includes both active and
  archived conversations across every workspace, ordered by last change newest
  first (`updated_at DESC, id ASC`).
* **`--archived` (`jush conversation list --archived [words]`)** includes only
  archived conversations, ordered by when they were archived newest first
  (`archived_at DESC, id ASC`), as the sidebar's Archived list does.
* **Both modes work with and without search words.** With words, the archive
  filter applies before the fifty-result search cap (`RESULTS_MAX`), so active
  matches never displace archived hits under `--archived`, and every matching
  conversation is kept in default mode.
* **Archived conversations stay read-only.** `jush conversation history` and
  `jush conversation cost` read them as any other conversation. `jush
  conversation send` and `jush schedule create --when-done` still refuse
  archived conversations ("only the user restores it"). The `ARCHIVED` column
  (and `archivedAt` in JSON) tells an agent which conversations are archived
  before it tries to message one.
* **Paging preserves `--archived`.** When more pages follow, stderr's `next:`
  command includes `--archived` whenever it was given.

### The design to build from

* In `crates/backend-user-shard/src/conversation/organize.rs`:

  ```rust
  /// The input of `jush conversation list`.
  #[derive(Deserialize, JsonSchema)]
  #[serde(deny_unknown_fields)]
  struct ListArgs {
      /// Words the title or the messages hold, as the app's Search finds them
      words: Option<Vec<String>>,
      /// List only archived conversations, last archived first
      archived: Option<bool>,
      /// The page, from 1; twenty conversations to a page
      #[schemars(range(min = 1))]
      page: Option<u64>,
  }

  /// A conversation as `jush conversation list` lists it.
  #[derive(Serialize, JsonSchema)]
  #[serde(rename_all = "camelCase")]
  struct ListedConversation {
      id: ConversationId,
      /// Null while it has none.
      title: Option<String>,
      /// The name of the workspace it is in.
      workspace: String,
      /// The name of its project; null when it runs in none.
      project: Option<String>,
      /// Where it stands, as its sidebar row shows it.
      status: ConversationStatus,
      /// When it was archived; null while it is not.
      archived_at: Option<Timestamp>,
      /// When it last changed.
      changed_at: Timestamp,
  }
  ```

  * The table prints columns `ID`, `TITLE`, `WORKSPACE`, `PROJECT`, `STATUS`,
    `ARCHIVED`, `CHANGED`. Active conversations print `-` in `ARCHIVED`;
    archived ones print their archive timestamp in UTC, formatted as `CHANGED`
    is.
  * Without words: when `--archived` is absent, load both active and archived
    conversations in one snapshot (`control.conversations(user, None)`) and sort
    by `updated_at DESC, id ASC`; when `--archived` is set, load only archived
    conversations (`control.conversations(user, Some(true))`) and sort by
    `archived_at DESC, id ASC`.
  * `LIST_SUMMARY` and the module's entry comment describe the new default,
    `--archived`, and that archived conversations can be read with `history`
    and `cost` while `send` reaches only unarchived ones.
* In `crates/backend-user-shard/src/conversation/search.rs`:
  * Factor candidate loading and ranking out of `search` so both `GET
    /api/search` and `jush conversation list` share one search path:
    * Default (`archived_only = false`): load active and archived records, rank
      by `updated_at DESC, id ASC`, search up to `RESULTS_MAX`.
    * Archived only (`archived_only = true`): load only archived records, rank
      by `archived_at DESC, id ASC`, search up to `RESULTS_MAX`.
  * Return the matched `ConversationRecord`s directly to `list` instead of
    re-reading each record from the control store one by one.
* No database schema change and no page UI change are needed. An existing
  runner receives the updated command schema from the backend's manifest.

## Spike

None: the search index already indexes archived conversations, `control`
already lists archived conversations with `archived_at`, and `history` and
`cost` already read archived conversations by id.

## Prior art

* [GitHub CLI's `gh repo list`](https://cli.github.com/manual/gh_repo_list)
  lists active and archived repositories together by default and narrows to
  archived repositories alone with `--archived` (and also exposes `archivedAt`
  in JSON). Jush adopts the same default and `--archived` flag without adding a
  separate `--no-archived` flag, because active conversations are already
  distinguished by an empty `ARCHIVED` column (`archivedAt: null`).
* Jush's own app Search (`GET /api/search`) already searches active and
  archived conversations together and marks each archived result.

## Alternatives

* **Default to active conversations and add both `--archived` and `--all`.**
  Introduces a second flag and keeps archived history hidden unless the agent
  remembers to ask for `--all`, even though reading past conversations is the
  main reason to search them and `send` already blocks messaging archived ones.
* **Add a separate `jush conversation archived` command.** Duplicates paging,
  keyword search, columns, and JSON shape for the same conversation records.
* **Sort `--archived` by last change instead of archive time.** Conflicts with
  the sidebar's Archived list, where the conversation the user archived most
  recently appears first even if its last message was older.

## Open questions

None.
