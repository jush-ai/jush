---
status: accepted
---

# Antigravity keeps agy's steps on the transcript's blocks

Supersedes: 0375 (Antigravity keeps agy's own session record, and Jush
compacts within agy's limit), its section **A new process loads the session
the last one left** (the context limits and usage reporting stay). 0387 (An
Antigravity session goes on from what its last runtime left), in full.

## Problem

Alex works with Gemini 4 Neon through Antigravity on a 250,000-token
refactor. Midway through, the server restarts for an upgrade, or a process
ends while a shell command runs, or Alex edits a late message.

The parked copy of `agy`'s SQLite database that 0375 and 0387 keep in
backend memory is gone after a restart, never saved on a mid-turn exit, and
rejected after an edit or fork. The next `agy` process starts a new session
and writes its history from Jush's transcript blocks alone (`history.rs`).

That written history differs from `agy`'s native steps from the very first
user message:

- User steps have no `metadata.created_at` (omitting `<ADDITIONAL_METADATA>`
  with its timestamp) and no `user_config` (omitting the first message's
  `<USER_SETTINGS_CHANGE>` block, which `agy` then inserts on the new
  process's prompt instead).
- Model steps omit every historical thinking signature (both message-level
  and tool-call-level) and thinking text.
- Tool results are always written as `DONE` with Jush's text rather than
  `ERROR`/`INVALID` statuses or `agy`'s truncated preview (which embeds the
  original process's `HOME` path).
- Uploaded images become placeholder lines instead of `media` parts.
- Historical `SYSTEM_MESSAGE` (101) restart notices that `agy` inserted on
  earlier loads are missing.

Because the request diverges at the first user message, Google's prompt
cache misses the conversation history and bills the entire 250,000 tokens
uncached. Keeping `agy`'s database in backend memory also leaves two
separate owners of conversation history, and everything in memory is lost
whenever the backend restarts.

## Decision

Jush's conversation blocks are the single source of truth for Antigravity
sessions, as they already are for Claude Code (`claude-code:`). Each live
`agy` process reads the steps `agy` wrote incrementally from `agy`'s SQLite
database on the Subscriptions machine and stores them on the transcript's
blocks as `antigravity:` entries (`ProviderEvent::Entries`). Whenever a new
`agy` process opens with history, it writes those recorded steps verbatim
into a fresh session database and synthesizes only blocks that carry no
recorded steps.

The in-memory parked database (`Parked`, `Parking`, `LeftSessions`,
`LeftKey`, `Placement::left`, `HeldProcess::close_keeping_dir`, and
`left_database`) is removed.

### Incremental reads from the Subscriptions machine

While `agy` runs, its session database stays in SQLite WAL mode whose
`-wal` file grows by roughly 1 to 4 MiB per model request because
`gen_metadata` records the full prompt on every call. Pulling `.db` and
`-wal` back to the backend after every run would transfer megabytes to read
a few kilobytes of `steps`.

Instead, the Subscriptions machine runs read-only SQLite queries locally
through the existing resident package `jush.subscription-cli`
(`crates/command-package-subscription-cli`), which stays CLI-agnostic:

```rust
// crates/command-package-subscription-cli-protocol
pub enum Operation {
    Ensure,
    Status,
    QuerySqlite, // "subscription-cli.query-sqlite"
}

pub struct SqliteQueryRequest {
    pub path: PathBuf,
    pub sql: String,
    pub params: Vec<SqliteValue>,
}

#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum SqliteValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(String), // standard base64
}

pub struct SqliteRows {
    pub rows: Vec<Vec<SqliteValue>>,
}
```

- `jush-subscription-cli` links bundled `rusqlite`, opens `path` with
  `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` and a 2,000 ms
  `busy_timeout`, rejects any statement whose `readonly()` is false, and
  returns the rows.
- `ConfigDir` (`crates/provider-subscription-cli`) gains:

  ```rust
  fn query_sqlite<'a>(
      &'a self,
      name: &'a str,
      sql: &'a str,
      params: &'a [SqliteValue],
  ) -> LocalBoxFuture<'a, Result<Vec<Vec<SqliteValue>>, String>>;
  ```

- `MachineDir` resolves `name` strictly inside its process directory
  (rejecting absolute paths and `..`) and calls `jush.subscription-cli`
  with an answer cap of 64 MiB (`MAX_SQLITE_ANSWER_BYTES`)—large enough for
  a prompt carrying multiple `MAX_MEDIUM_BYTES` (16 MiB) images
  base64-encoded while bounding backend memory against a runaway query.
  `RemoteDevice::call_resident` switches from inline stdout (`RESIDENT_ANSWER_BYTES`,
  1 MiB) to a `from_device` output pipe whenever `max_bytes` exceeds the
  inline limit so large steps do not hit `AnswerTooLarge`. `RelayedDir`
  forwards the order.
- `live.rs::last_step()` switches from pulling `.db` and `.db-wal` to
  `query_sqlite` (`SELECT step_type, step_payload FROM steps ORDER BY idx
  DESC LIMIT 1`), eliminating all live full-database reads and removing
  `tempfile` from `provider-antigravity`.

### Entries kept on transcript blocks

Entries use owner tag `"antigravity:"` (`RECORD_OWNER`) and hold one of
three shapes:

```rust
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoredEntry {
    /// One finished row of agy's `steps` table, verbatim except for image
    /// bytes stripped into block blob references.
    Step {
        step_type: u64,
        status: u64,
        payload: String, // base64 of step_payload
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        media: Vec<MediaRef>,
    },
    /// Links a Jush ToolCall block to Google's call id inside the preceding
    /// PLANNER_RESPONSE step, recorded while the tool is still RUNNING.
    CallLink {
        agy_call_id: String,
    },
    /// Marks a block whose content was folded into the next block's recorded
    /// step (for example a context block sent in the same prompt as a user
    /// message, or text before a tool call in the same response).
    CoveredByNext,
}

struct MediaRef {
    /// Zero-based index among `user_input.media[]` (field 19.9) entries.
    index: usize,
    /// `BlobRef` of the stripped `inline_data` (field 19.9.2).
    blob: String,
}
```

- **Media deduplication.** Before emitting a `USER_INPUT` (14) step, any
  `media[].inline_data` (field `19.9.2`) whose `BlobRef::of(&bytes)` matches
  a medium in `request.items` is stripped from `payload` and recorded in
  `media`, the same way Claude Code keeps `demiBlob` references so images
  are never stored twice.
- **When steps are read and emitted.** Steps are queried at the end of each
  successful run (`Next::Called` and `Next::Answered`), after the run's
  output blocks (including `ProviderEvent::ToolCall`) have been yielded and
  before `ProviderEvent::response(...)`. Failed (`Next::Failed`) and
  cancelled (`Next::Cancelled`) runs emit no entries, so aborted or
  provider-error steps never enter the transcript. On account rotation,
  `providers.rs` already holds `ProviderEvent::Entries` until output is
  shown and discards them if the attempt rotates.
- **Cursor and attribution.** Both Antigravity's `Recorder` and Claude
  Code's `Mirror` share `jush_provider_common::OutputBlocks` to count
  output blocks under the same rule `agent-session` uses when writing them.
  A live Antigravity process tracks `high_water` (initial loaded step count,
  or 0 for a new session), `pending_prompts` (a FIFO queue of prompts
  waiting for their `USER_INPUT` step), and `pending_calls` (a map of
  `step_idx -> (item_spot, agy_call_id)` for non-terminal tool steps). Each
  query reads `SELECT idx, step_type, status, step_payload FROM steps WHERE
  idx >= ?1 ORDER BY idx` starting from the minimum pending index or
  `high_water`:
  - `USER_INPUT (14)`: attached to the last user/steer block sent in the
    prompt (`EntriesOf::Item`); any earlier user/steer blocks folded into
    that same prompt receive `CoveredByNext`. For a pure tool-result image
    prompt (0395, no user messages after the result), attached to the tool
    call's block right after its tool step.
  - `SYSTEM_MESSAGE (101)` (restart notice): attached immediately after the
    `USER_INPUT` it followed, on the same block. `agy` unconditionally
    inserts one on the first prompt after any non-empty `session/load`, and
    keeping historical notices verbatim is required to preserve the cached
    prefix across later restarts.
  - `PLANNER_RESPONSE (15)` and any internal non-MCP steps (such as
    `manage_task` calls and results): attached in order to the run's last
    output block (`EntriesOf::Output(last)`); any earlier output blocks of
    the same run receive `CoveredByNext`.
  - Tool steps carrying `metadata.tool_call.id` (`5.4.1`, typically
    `GENERIC` 132): while `status` is not terminal (terminal statuses are
    `DONE` 3, `INVALID` 4, `CLEARED` 5, `CANCELED` 6, `ERROR` 7, and
    `INTERRUPTED` 12), emit `CallLink` onto the yielded `ToolCall` block and
    keep `idx` in `pending_calls`. On a later run when its status becomes
    terminal, remove it from `pending_calls` and attach the finished `Step`
    to that `ToolCall` block (`EntriesOf::Item`).

### Rebuilding a session database from blocks

When a new `agy` process opens with history (`input > 0`), `make_session`
runs a maker process (`session/new`) to produce an empty database with the
installed `agy` version's schema and Jush agent metadata, then
`history::fill(&database, &request.items[..input], &request.blocks)` fills
`steps`:

1. Lazily build a `BlobRef -> &[u8]` map across `request.items` only when a
   recorded step actually references stripped media.
2. Walk the `RequestBlock`s covering `items[..input]`:
   - Ignore `antigravity:` entries on any block with
     `kept_past_summary == true` (pre-compaction steps no longer match the
     post-summary prefix) or on a `ToolCall` block whose tool is no longer
     declared in `request.tools` (which replays as assistant text).
   - On user/steer/context blocks—which Retry and Regenerate retain while
     `Entry` rows are append-only—read only from the latest `CoveredByNext`
     or `USER_INPUT` entry onwards so earlier attempts do not duplicate
     user steps.
   - Honor `CoveredByNext` only when the next block carries a usable
     recorded `Step` (so editing the later block cleanly re-synthesizes
     both).
   - For a block with recorded `Step` entries: restore any stripped
     `media[].inline_data` from the media map (falling back to synthesis
     for that block if a referenced blob is missing), adjust only
     `metadata.source_trajectory_step_info.step_index` (`5.20.2`) if the
     step's new sequential `idx` shifted (for example after a turn from
     another provider), and emit `(idx, step_type, status, step_payload)`.
     **Do not rewrite `cascade_id` or `trajectory_id` inside
     `step_payload`**: those IDs appear inside truncated tool-output
     previews (`140.2.1`) and image upload paths (`19.9.5`) that `agy`
     sends verbatim to Google, and rewriting them breaks the cache prefix.
   - Insert only `(idx, step_type, status, step_payload)` into `steps`; the
     redundant `metadata`, `error_details`, and `permissions` columns stay
     `NULL`.
   - For a `ToolCall` block that has a `CallLink` and a `ToolResult` item
     but no recorded `GENERIC` (132) step (mid-turn crash before `agy`
     received the result): locate the matching `ChatToolCall` bytes (with
     its `thinking_signature`) in the preceding recorded `PLANNER_RESPONSE`
     (`20.7`) by `agy_call_id` and synthesize a `GENERIC` (132) step—`DONE`
     (3) with `140.2.1` for a normal result, or `ERROR` (7) with field `31`
     (`short_error` / `full_error`) for an error result.
   - If a recorded `PLANNER_RESPONSE` declared additional parallel
     `tool_calls[]` that are not answered by any remaining step or later
     block (for example a crash while the first of two parallel calls was
     running), synthesize an `ERROR` (7) step for each unmatched call so
     every `functionCall` stays paired with a `functionResponse`. Calls
     answered after an interleaved steer or tool-result image stay open
     until their own block replays them, and orphan tool steps whose
     `PLANNER_RESPONSE` fell back to synthesis are skipped so synthesis
     writes the pair cleanly.
   - For any other block without recorded entries (older conversations,
     turns from other providers, post-compaction summaries, edited
     messages), synthesize steps as `history.rs` does today (renaming the
     step-type constant `MCP_TOOL` to `GENERIC` and naming
     `TOOL_SOURCE_CUSTOMIZATION = 3`).

### Resilience, compatibility, and logging

- **Existing conversations:** blocks written before this change carry no
  `antigravity:` entries; they synthesize as today on first reopen, and new
  turns record steps from then on. No database migration is needed.
- **Read failure:** if `query_sqlite` fails (for example `agy` changes its
  schema or an older resident lacks the operation), disable recording for
  the rest of that process, log `antigravity.steps_unread`, and continue
  without emitting entries so a later run cannot misattribute earlier rows
  to newer blocks.
- **Load refusal:** if a future `agy` release refuses `session/load` on a
  database containing recorded steps—or its first model request on a
  newly loaded recorded session fails with an untyped error before emitting
  output—log `antigravity.recorded_history_refused` and retry once with
  synthesized steps only. Placement, authentication, and MCP startup errors
  are not treated as load refusals.
- **Observability:** `antigravity.session_opened` logs `recorded_steps`,
  `synthesized_steps`, and `fallback` instead of `source` / `differs`.

## Spike

Measured with unmodified `agy` 1.5.26 (`gemini-4-neon-high`, Jush's agent
config with `excludeDefaultComponents: true` and an MCP `shell` tool) on
Linux x86_64.

First, a 3-turn, 6-request baseline session (`S`, ~50,300 tokens total, of
which ~49,700 tokens were in the conversation history and 610 tokens in the
system prompt and tools) exercised: a 19.2 KB tool output truncated by
`agy` with its `HOME` path (10,238-byte preview), an 8 KB normal tool
output, a failing MCP tool (`isError: true` → `status = 7 ERROR`), a
36.7 KB PNG image upload, and a `RUNNING` tool call captured mid-execution.
`S`'s entire `HOME` directory was then deleted from disk before every
write-back test so no `.user_uploaded/` file or `steps/*/output.txt`
existed.

| Point | Result |
| --- | --- |
| Blindly replacing `old_sid -> new_sid` across `step_payload` | Cache dropped to **610 / 50,602 (1.2%)** across 5/5 runs. Diffing `gen_metadata` showed `old_sid` inside `140.2.1` (truncated output path) and `19.9.5` (`media.uri`), both sent verbatim to Google. |
| Verbatim 4-column insert `(idx, step_type, status, step_payload)`, zero byte rewriting, old `HOME` deleted | `session/load` succeeded; `gen_metadata` had **0 diffs** across all 13 messages; cache hit **48,255 / 50,554 (95.5%)**. The model named image details never stated in prior text, proving `agy` reads `media.inline_data` and not `.user_uploaded/`. |
| Double-reopen chain (`S -> R1 -> R2`, 2 restart notices accumulated), zero rewriting | `gen_metadata` had **0 diffs**; cache hit **48,255 / 51,052 (94.5%)**. |
| Mid-tool-call `SIGKILL` (uncheckpointed 1.6 MiB `-wal`), then write-back with a brand-new unseen synthesized `DONE` result (4 columns only) | Model read the new result; cache hit **49,012 / 51,376 (95.4%)**. |
| Same `SIGKILL` recovery with a brand-new unseen synthesized `ERROR` (`status = 7`, field `31`) result | Model read the new error; cache hit **49,327 / 51,383 (96.0%)**. |
| Live SQLite behavior and concurrent incremental polling | `PRAGMA journal_mode` stayed `wal` while running; `-wal` grew to **8.6 MiB** in 3 turns (main `.db` 425 KB), checkpointing to 1.08 MiB on clean exit. 459 read-only queries (`SELECT ... WHERE idx > ?`) at 50 ms intervals had **0 `SQLITE_BUSY` errors**, **0.22 ms median**, **0.34 ms p95**, and **0.79 ms max** latency. |
| Step payload sizes (50,300-token session, 13 steps) | 331 KB raw total: `PLANNER_RESPONSE` 0.9–1.5 KB each (signatures 281–721 bytes), `user_config` 1.0 KB per user step, `media.inline_data` 36.7 KB (stripped to a `BlobRef` in Jush). |

## Prior art

- **Claude Code** (`crates/provider-claude-code/src/session.rs` and
  `mirror.rs`): keeps the CLI's own session lines on Jush's transcript
  blocks as `claude-code:` entries, deduplicates media via `BlobRef`, and
  rebuilds the CLI's session file from blocks whenever a new process opens.
  This decision adopts the exact same ownership model for Antigravity,
  differing only in transport: Claude Code prints its record on stdout,
  whereas `agy` writes it to SQLite, so Jush reads new rows incrementally
  through `jush.subscription-cli`.
- **[magpie `agy-cli`](https://github.com/magpie-community/plugins)**,
  **[`pi-antigravity-thin-client`](https://github.com/patlux/pi-antigravity-thin-client)**,
  and **[`pi-agy-bridge`](https://github.com/timmyjl12/pi-agy-bridge)**:
  keep `agy`'s own SQLite files on disk and resume them with
  `session/resume` (or fork via `VACUUM INTO`), falling back to uncached
  text replay when the file is gone or diverges. None stores `agy`'s steps
  inside the host's own transcript, so none survives host restarts or
  partial-prefix edits cleanly.

## Alternatives

- **Keep `Parked` / `LeftSessions` (0375 and 0387) alongside block steps.**
  Parking saves one ~0.5 s `maker` process (`session/new`, zero model
  calls) when a process reopens after idling cleanly, at the cost of a
  second mechanism for the same purpose, multi-megabyte databases pinned in
  backend memory, and extra divergence checks. Removing it leaves one
  owner and one code path.
- **Reconstruct `agy` steps from Jush's semantic fields alone.** Not
  possible: thinking signatures, `agy`'s truncated tool-output previews
  (which embed the original process's `HOME` path), and exact receipt
  timestamps exist only in `agy`'s database.
- **Read `.db` and `.db-wal` from the backend.** `-wal` grows to 8.6 MiB in
  3 turns (and tens of megabytes in a 400,000-token session) because of
  `gen_metadata`; transferring it after every run is prohibitive.
- **Install the `sqlite3` CLI in `cloud-guest-image/rootfs/packages.txt`
  and call `ConfigDir::output`.** Adds ~2.3 MiB unpacked (~870 KB
  compressed) to every Cloud image, requires rebuilding the base image,
  spawns a process on every run, hex-encodes blobs (2× wire size), and
  assumes `sqlite3` is on `PATH` on dev hosts. `jush.subscription-cli` is
  already resident on the Subscriptions machine and built with the backend.
- **Strip `SYSTEM_MESSAGE` (101) restart notices when replaying.** Measured
  to break Google's prompt cache at the first omitted notice, while `agy`
  unconditionally inserts a notice on every non-empty `session/load`. With
  0396 keeping processes across steers and context changes, reopenings—and
  therefore accumulated notices—are infrequent.

## Open questions

None.
