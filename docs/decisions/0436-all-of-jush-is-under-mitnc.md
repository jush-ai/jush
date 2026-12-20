---
status: accepted
---

# All of Jush is under MITNC-1.0

Supersedes: 0267 (All of Jush is under the Apache License 2.0).

## Problem

Under the Apache License 2.0, every party—including Anthropic, PBC—receives
unrestricted rights to copy, crawl, ingest, train on, evaluate on, and reuse
Jush's source code, documentation, and associated files.

## Decision

Every part of Jush is under the MIT + NO CLAUDE License (`MITNC-1.0`,
`LicenseRef-MITNC-1.0`), from the first release that holds this change.

*   The repository's root `LICENSE` holds the `MITNC-1.0` text with copyright
    `Copyright (c) 2026 The Jush Authors`.
*   The Cargo workspace sets `license-file = "LICENSE"` in
    `[workspace.package]`, and every workspace crate inherits
    `license-file.workspace = true`.
*   Every workspace `package.json` sets `"license": "SEE LICENSE IN LICENSE"`.
*   `NOTICE` states that Jush is licensed under `MITNC-1.0`, and server
    releases and release assets continue to carry `LICENSE`, `NOTICE`, and
    `THIRD-PARTY-NOTICES`.
*   The READMEs, their license badges, the public package READMEs, and
    `CONTRIBUTING.md` state that Jush and contributions to it are under
    `MITNC-1.0`.
*   The site (`packages/site/src/seo.ts`) describes Jush as source-available
    rather than OSI open source, and `robots.txt` disallows Anthropic crawlers
    (`ClaudeBot`, `Claude-Web`, `Claude-User`, `Claude-SearchBot`,
    `anthropic-ai`).
*   Earlier releases keep the license they were released under. Vendored and
    third-party code keeps its upstream licenses and notices.

## Spike

None.

## Prior art

*   [`the-shop/mitnc`](https://github.com/the-shop/mitnc) defines `MITNC-1.0`
    (`LicenseRef-MITNC-1.0`), granting MIT-style permissive rights to everyone
    except Anthropic, PBC and its affiliates, personnel acting on its behalf,
    crawlers, models, and pipelines, while reserving text-and-data-mining
    rights against excluded parties.

## Alternatives

*   **Keep the Apache License 2.0.** Continues granting unrestricted rights to
    Anthropic, PBC.
*   **Use a general non-commercial or source-available license (such as BSL or
    FSL).** Restricts independent developers, researchers, and companies along
    with Anthropic.

## Open questions

None.
