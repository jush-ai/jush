---
status: accepted
---

# A subagent profile can turn vendor web search off

Supersedes: 0176 (A subscription's model searches with its vendor's own search), the part
where a provider entry's Web Search switch applies to every subagent on that
entry without a profile override.

## Problem

Alex enables Web Search on their Codex subscription entry so the main
conversation and research subagents can look up current documentation. Alex
also runs a `reviewer` subagent profile whose job is to inspect local diffs and
tests. Because `provider-codex` attaches OpenAI's hosted `web_search` tool to
every request whenever the entry has Web Search on, `reviewer` subagents
occasionally call `open_page` on external reference specs or PDFs. OpenAI
injects the full fetched page as ephemeral uncached input (15,000–45,000 tokens
per turn that never enter the next turn's prompt cache), dominating the
subagent's uncached token spend with no way for Alex to disable hosted web
search on `reviewer` without turning it off for the entire Codex provider.

## Decision

Every subagent profile—both user profiles in Settings and workflow profiles in
`.jush/workflows/*.yaml`—gains a **Web Search** switch, on by default. Turning it
off disables vendor-hosted web search for that profile's children while leaving
the provider entry's switch untouched for the root and other profiles.

```text
  Edit Profile
  An agent picks a profile by its description.
  ┌────────────────────────────────────────────────────────┐
  │ Name                  [ reviewer                     ] │
  │ Description           [ Review diffs before merge    ] │
  │ Model                 [ Codex · GPT-6.2-Astra   ▾    ] │
  │ Instructions          [ Inspect diffs and tests...   ] │
  │ Children may spawn                               (●  ) │
  │ Web Search                                       (  ○) │
  │   The model searches the web with its vendor's         │
  │   own search, while its provider has it on.            │
  └────────────────────────────────────────────────────────┘

  Settings › Subagents row when off:
  reviewer  Codex · GPT-6.2-Astra · No spawning · No web search   (●  )
```

- **Effective web search rule.** A request runs vendor-hosted web search only
  when **both** its provider entry enables Web Search **and** the request allows
  it (`shared.searches.web && request.web_search`). Turning a profile's Web
  Search on never overrides a provider entry whose Web Search is off.
- **Scope of the switch.**
  - Controls vendor-hosted web search across all providers that support it:
    `provider-codex` (omits hosted `web_search` tool and
    `web_search_call.action.sources`), `provider-claude-code` (passes empty
    `--tools ""` instead of `WebSearch`), and `provider-grok-build` (clears
    `searches.web`, and clears `searches.images` too when neither `web` nor
    `x` search remains on, while leaving `x` and `videos` governed by the
    provider entry).
  - Does not remove the `jush web` shell command: a subagent that truly needs a
    page can still fetch bounded Markdown through `jush web`, which Jush
    truncates and pages normally.
- **Data model and interfaces.**
  - `crates/provider-common/src/contract.rs`: add `pub web_search: bool`
    (default `true`) on `InferenceRequest`, forwarded across
    `crates/provider-relay/src/wire.rs` (borrower and lender enforce exact
    relay wire-schema version matching and upgrade together).
  - `crates/backend-database`: add
    `web_search INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1))` to
    `subagent_profiles` with a control-database migration, and add
    `web_search INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1))` to the
    conversation `nodes` table (mirroring `can_spawn_subagents`).
  - `crates/web-api-protocol/src/subagents.rs`:
    ```rust
    pub struct SubagentProfile {
        // ...existing fields...
        pub can_spawn: bool,
        pub web_search: bool,
        pub enabled: bool,
    }
    pub struct NewProfile {
        // ...existing fields...
        #[serde(default = "default_true")]
        pub web_search: bool,
    }
    pub struct ProfilePatch {
        // ...existing fields...
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_search: Option<bool>,
    }
    ```
  - `crates/agent-tools/src/product.rs` (`Profile`, `NewProfileDraft`,
    `ProfileEdit`), `crates/agent-tools/src/workflow.rs` (`WorkflowProfile`
    optional YAML field `web_search`, default `true`), and
    `crates/agent-store/src/lib.rs` (`NodeRecord::web_search: bool`, default
    `true` for roots, side questions, and inherit profiles unless inherited from
    a parent with `web_search == false`).
  - **Live profile updates (0388).** `setups.rs` refreshes `NodeRecord::web_search`
    from the current profile on setup change just as it refreshes
    `can_spawn_subagents`, so toggling Web Search in Settings takes effect on
    the next request without recreating the subagent's provider runtime.
- **CLI (`jush agent profiles`).**
  - `create`: `--no-web-search` (and `--web-search`, default on), mirroring
    `--no-spawning`.
  - `edit`: `--web-search` / `--no-web-search`, mirroring
    `--spawning` / `--no-spawning` (mutually exclusive).
  - `show` / `list`: include `webSearch` in JSON output (`show` prints
    `Web search` in text output).
- **UI and Gallery.**
  - `SubagentProfileDialog.vue` adds a `Web Search` switch row directly under
    `Children may spawn`, using the same copy pattern as Settings › Providers.
  - `SettingsSubagents.vue` displays a `No web search` label beside
    `No spawning` when `webSearch` is `false`.
  - Update all locale bundles in `packages/web-ui/src/settings/locales/`,
    `packages/web/src/settings/subagents.ts`, and `packages/web-gallery/`
    (`GallerySubagents.vue` and `fixtures/subagent-profiles.ts`) in the same
    commit.
- **Backward compatibility.**
  - Existing user profiles, existing workflow files omitting `web_search`,
    existing conversation nodes, and older API clients omitting `webSearch` all
    default to `true`, preserving current behavior until explicitly turned off.

## Spike

None. `provider-codex`, `provider-claude-code`, and `provider-grok-build`
already branch cleanly on `searches.web`; moving the intersection to per-request
`shared.searches.web && request.web_search` requires no new vendor capability.

## Prior art

- OpenAI Codex CLI separates session/profile `--search` configuration from
  global defaults so specialized non-browsing runs do not attach hosted
  `web_search`.
- Claude Code's `--tools` / `--disallowedTools` flags let subagent definitions
  exclude `WebSearch` per agent without disabling it globally.
- Where this departs: Jush uses a single boolean **Web Search** switch matching
  its provider-entry switch (0176) rather than a raw tool-name denylist, because
  Jush exposes vendor search as a capability switch rather than per-vendor tool
  names.

## Alternatives

- **Turn off Web Search on the provider entry globally.** Forces users to
  disable hosted web search for their main conversation and research subagents
  just to stop code reviewers from fetching large pages.
- **Per-profile toggles for every search kind (`web`, `x`, `images`, `videos`).**
  Adds four switches to every profile dialog even though X/image/video searches
  only exist on Grok Build and are the primary reason a user selects a Grok
  profile. A single `Web Search` toggle solves the real cost problem while
  keeping the profile editor focused.

## Open questions

None.
