# Codex Provider

The Codex provider owns the client version used to request the backend model
catalog. Its default is Codex CLI 0.156.1. Applications use this default without
installing or spawning the Codex CLI; `clientVersion` remains an explicit override
for integrations that need a different catalog version. Backend model visibility
also depends on the authenticated account.

## System prompt

A request carries the system prompt as the first `input` item: a `developer`
message whose id derives from its text, as the Codex CLI sends its base
instructions. The request has no top-level `instructions` field. The backend
renders that field after the conversation for some models (gpt-6.2), where it
never joins the cached prompt prefix and every request bills it uncached; as the
first input item it is part of the stable prefix on every model.

## Tests

`packages/provider-codex/src/__tests__/models.test.ts` uses injected fetch and auth
implementations to cover the default catalog request version, explicit version
overrides, authentication headers and refresh, model capability mapping, hidden
models, and stale-cache fallback. It does not call a real model.
