---
status: accepted
---

# The contracts compile without the backend

## Problem

The web app's TypeScript types are generated from Rust by `xtask contracts`,
which takes a second. To run it, the build's web job first compiles the whole
workspace with its tests, 942 packages. With an empty cache that took 9m16s of
the job on GitHub.

The generator needs the backend for one thing: the list of built-in plugins,
whose manifests name the page packages. No plugin depends on the backend.

## Decision

* The list moves from `backend` to a crate of its own, `plugin-registry`. The
  backend registers it and `xtask contracts` reads it, so there is still one
  list.
* xtask gets a feature, `contracts`, for that command alone. The feature
  `developer`, which the default build has, includes it.
* `JUSH_XTASK_FEATURES=contracts` makes `bun xtask` build xtask alone with that
  feature. The web app's job of the build and the site's job set it, since they
  compile nothing else in Rust.
* A developer's `bun xtask` and CI still build the one selection, so their
  builds go on sharing every dependency.

The types are generated on every run, from the sources of that commit, so
stale ones cannot be used.

## Spike

With four build jobs, as on GitHub's machines, on one Linux machine:

| | Packages | Empty cache | Dependencies cached |
|---|---|---|---|
| Whole workspace with tests | 942 | 4m14s | not measured |
| xtask with the backend | 683 | 3m10s | not measured |
| xtask with `contracts` | 389 | 1m22s | 9s |

The generated files are the same, byte for byte.

## Prior art

None was looked at: the change only drops what a build does not use.

## Alternatives

* **Keep the generated files between builds, by a hash of the sources they are
  made from.** Any type in any crate can be a contract, so the hash would cover
  all Rust code and rarely match. A hash that covers less can let stale types
  through.
* **Generate once and hand the files to the other jobs.** Every job that uses
  them would wait for the one that makes them, for less than it saves.
* **Commit the generated files.** They would be a second copy of the Rust
  types, which someone can forget to renew.

## Open questions

None.
