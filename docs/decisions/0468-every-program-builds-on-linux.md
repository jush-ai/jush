---
status: accepted
---

# Every program builds on Linux

Follows 0467 (Every program builds without a Mac), which left the Windows
programs on GitHub's Windows machines.

## Problem

Four jobs of a build run on Windows machines, which are slower than GitHub's
Linux ones. The commands for x64 Windows took 12m51s at the median of the last
ten builds of `main`, the same commands for x64 Linux 6m17s. The workflow also
needs steps of its own for them: another shell, another toolset, another way to
pack.

A developer on Linux or a Mac already builds the Windows programs with
`xtask native build`, by a path no release used. A release and a developer's
build could differ.

## Decision

**Every job of the build runs on Linux.** The four Windows jobs move to
`ubuntu-26.04` and take the path `xtask native build` already has for a machine
that is not Windows: cargo-xwin, with clang-cl as the compiler and lld-link as
the linker.

What a user gets does not change: the same programs for the same two Windows
architectures, for the same target, `*-pc-windows-msvc`, with the C runtime
linked the same way.

* **The Windows SDK and the C runtime come from Microsoft.** cargo-xwin
  downloads the versions `crates/xtask/src/native/build.rs` pins, the ones the
  MSVC build used. The repository and the releases hold none of these files.
* **The build caches them.** Downloading and unpacking them took 6 to 13
  minutes on GitHub's machines, and they are 1.1 GB. As a cache entry they are
  136 MB. One entry serves both architectures, and its key covers the files
  that pin the versions.
* cargo-xwin moves from 0.23.1 to 0.25.0, in the workflow and in the cross
  tools' image. The newer one takes the C runtime the SDK itself carries, where
  the older took an earlier build of it. A checkout keeps each version's
  download apart, since the newer one would accept the older's as its own.
* A Windows machine still builds its own targets with MSVC, so a developer on
  Windows installs nothing new.
* No job starts the programs on Windows, as none did before. Whoever moves the
  pin of cargo-xwin, the SDK or Rust starts them on Windows before merging.

## Spike

The programs were built on GitHub's Linux machines and started on Windows.

| Question | Result |
|---|---|
| Do all programs build? | Yes: the runner and the five command programs, for both architectures |
| Do they start? | Yes, on GitHub's x64 and ARM Windows machines |
| Do they work? | Yes. On a new x64 Windows 11 machine, the installer of a server release built this way installed Git for Windows and the runner, which paired, ran commands in Git Bash and PowerShell, edited a file, fetched a page over TLS, installed Chrome, took a screenshot and recorded a tab as H.264, and a command that was stopped left no process. The ARM programs were only started |
| Are they the same programs? | The runner imports the same system libraries as the one MSVC links, and the sizes are nearly equal |
| Do crashes stay readable? | Each program keeps its `.pdb` |
| How long does a job take? | The slowest, the commands for x64 Windows, took 7m36s with its caches, against the 12m51s above. With empty caches the four took 16 to 25 minutes, the SDK's download included, where Windows machines took 14 to 18 |

## Prior art

* [vibe-kanban](https://github.com/BloopAI/vibe-kanban/blob/main/.github/workflows/pre-release.yml)
  releases its Windows programs for both architectures from Linux with
  cargo-xwin, and caches what it downloads. This follows it.
* [vite-plus](https://github.com/voidzero-dev/vite-plus/blob/main/.github/actions/setup-xwin/action.yml)
  builds its Windows tests on Linux with cargo-xwin and pinned versions, and
  runs them on Windows.

## Alternatives

* **Keep the Windows machines.** The release goes on waiting for them.
* **The `windows-gnullvm` target**, which needs no file of Microsoft's. It is
  another target with another C runtime, so every program would change for
  every Windows user.
* **Download the SDK in every job.** It adds up to 13 minutes to each of four
  jobs, more than the compiling takes.
* **Keep the SDK in the repository or a release of our own.** That would hand
  Microsoft's files on to others, which its license does not allow.

## Open questions

None.
