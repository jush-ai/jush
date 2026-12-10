---
'@demicodes/provider-codex': patch
---

Send the system prompt as the first input item, a developer message, instead of the top-level `instructions` field, as the Codex CLI does. The Codex backend renders `instructions` after the conversation for gpt-6.2 models, so it never entered the cached prefix and every request billed the whole system prompt uncached.
