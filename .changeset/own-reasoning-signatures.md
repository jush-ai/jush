---
'@demicodes/provider-codex': patch
'@demicodes/provider-openai-api': patch
---

Replay only reasoning the provider itself issued. Codex tags its reasoning signatures with `codex:` and OpenAI-compatible Responses providers with `<provider id>:`; each replays only signatures carrying its own tag, so switching a session between providers no longer sends another provider's encrypted reasoning (which OpenAI rejects with `invalid_encrypted_content`).
