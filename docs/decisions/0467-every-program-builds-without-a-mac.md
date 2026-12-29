---
status: accepted
---

# Every program builds without a Mac

## Problem

A push builds the Mac programs on GitHub's Macs, four jobs a build. GitHub has
too few of them: a job that gets no Mac within about 15 minutes is cancelled
with "The job was not acquired by Runner of type hosted even after multiple
attempts", and the build fails until someone reruns it.

Of the 38 builds between December 14 and 26 that nobody cancelled, 16 lost at
least one Mac job this way, and no Mac job failed for Jush's code. One build
took five runs and nearly two hours; two waited until the next morning for
someone to rerun them. The Linux and Windows jobs of the builds that were
rerun were done within 25 minutes.

## Decision

**A build uses no Mac.** Linux runners build every Mac program, and the one
part that only Xcode can build, the iOS helper `jush-mobile` carries, comes
finished from a repository of its own.

```text
jush-ai/jush-ios-sim                    jush-ai/jush
  a release, on a Mac,                    build.yml, on no Mac
  only when the helper changes
    └─► jush-ios-sim.tar.zst ───────────► jush-mobile downloads it by its
                                          SHA-256 and carries it
```

What a user gets does not change: the same programs for the same two Mac
architectures, from macOS 13 on, the runner signed with the same certificate,
so macOS keeps the folder permissions it was given.

### The Mac programs on Linux

* `xtask native build` already builds the Apple targets with cargo-zigbuild
  anywhere but on a Mac. The build workflow's Apple jobs move to
  `ubuntu-26.04` and take that path.
* **No Apple SDK is needed.** A linker needs to know only which system library
  has which function. The repository holds that as link stubs, one small text
  file (`.tbd`) for each system library Jush links, nine in all, naming the
  symbols the programs use. Zig brings the C headers and `libSystem`. The
  `--sdk` option, `SDKROOT` and the SDK's mount in the container go for every
  machine but a Mac.
* A program that starts to use another system function fails to link with
  `undefined symbol: _Name`, and the change adds the name to its library's
  stub.
* Zig moves from 0.15.2 to 0.17.1 and cargo-zigbuild from 0.23.4 to 0.25.1,
  for the Linux targets too, so there is one pin of each. The older Zig
  crashes when it links aws-lc for a Mac. The older cargo-zigbuild ignores the
  oldest macOS a build names.
* The workflow signs the runner with rcodesign 0.29.0, with the certificate and
  identifier of today, and checks the signature's certificate by its SHA-1. The
  steps that make a keychain go.
* Another pin of the native tools starts a new cache entry. Cargo does not see
  that Zig changed: with only Zig moved, it kept the C objects the old one made.
* A Mac still builds its own targets with Apple's toolchain, as Windows does
  with MSVC, so a developer on a Mac installs nothing new.
* No job starts the programs on a Mac, as none did before. Zig 0.17.0 showed
  how a program can link and still not start: it named a library twice, and
  macOS 27 refused the runner. So the build checks each Mac program on Linux,
  that it names no library twice and that its oldest macOS is 13, and whoever
  moves the pin of Zig, cargo-zigbuild or Rust starts the programs on a Mac
  before merging.

### The iOS helper's repository

* `jush-ai/jush-ios-sim`, public, holds the Swift package now in
  `crates/plugin-mobile/command/ios-sim/` and the build of idb's guest bridge
  now in `jush-mobile`'s `build.rs`, as a script that runs on any Apple silicon
  Mac with Xcode and zstd.
* Its releases are numbered `1`, `2`, …, as `jush-chrome-runtime`'s are. Each
  holds `jush-ios-sim.tar.zst`, the archive `jush-mobile` carries today, with
  idb's license in it.
* `jush-mobile`'s `build.rs` names the release by its URL and SHA-256 and
  downloads it for `aarch64-apple-darwin`, exactly as it does the Android
  helper. A release build fails when the download does. Any other build goes on
  without the helper, and the next one tries again.
* The archive carries Jush's license beside idb's, since the helper is Jush's
  code.
* `JUSH_MOBILE_IOS_HELPER_ARCHIVE` names a local archive to carry instead, so a
  change to both sides is tried before the helper is released. A release build
  refuses it.
* A `jush-mobile` always talks to the helper it carries, so neither side
  supports an older version of the other. A change to their protocol releases
  the helper, then moves the pin and changes the Rust side in one commit.
* `crates/plugin-mobile/command/LICENSE-idb` stays in this repository for the
  third-party notices.
* A developer's Mac no longer needs Xcode to build a `jush-mobile` that drives
  iOS simulators.

## Spike

`main` was built in an Ubuntu 26.04 container with the new pins, the stubs and
no Apple file, and the programs ran on a Mac with macOS 27. The iOS helper was
tried last, from its first release.

| Question | Result |
|---|---|
| Do all programs build? | Yes: the runner and the five command programs, for both architectures. The oldest macOS is 13.0, and each links every library once |
| Do they work? | Yes. A paired runner ran commands, edited a file, fetched a page over TLS, installed Chrome, took a screenshot, recorded a tab with the Mac's video encoder and listed the Android emulators, with the arm64 programs and with the x86_64 ones. The x86_64 runner ran commands. Under Rosetta the first two recordings kept no picture, and just so with a program Apple's toolchain built, so the cause is Chrome there |
| Does `jush-mobile` drive an iPhone? | Yes. Built on Linux with the released helper in it, it booted an iPhone Duo simulator, opened an app, read the screen's elements, tapped and typed, turned, opened and folded the device, took a screenshot and recorded it, and the page showed it live |
| Does the signature hold? | Yes. `codesign` accepts both runners against the requirement the workflow checks today. The new runner meets the released one's requirement and the released one the new one's, so permissions carry over |
| Do crashes stay readable? | Yes: each program gets its `.dSYM`, and the UUIDs checked match |
| Do the Linux programs still build? | Yes, all eight for both architectures with the new pins |

Two limits remain. C code in the dependencies has no check for overwritten
stack memory, which Apple's compiler adds and Zig leaves out of release
builds. The x86_64 programs were tried under Rosetta, not on an Intel Mac.

On GitHub, the four Mac program jobs each had a Linux runner within half a
minute and took 9 to 10 minutes with an empty cache. On GitHub's Macs, the
build before took 8 to 12 minutes once it had them. Apple's `codesign` accepts
the runners that build signed, and all twelve programs start on a Mac.

## Prior art

* [mosio](https://github.com/usemosio/mosio/blob/main/scripts/macos-cross-build.sh)
  releases its Mac programs from Linux so that no release waits for a Mac, with
  cargo-zigbuild, stubs of its own instead of an SDK, and rcodesign. This
  follows it.
* [cargo-zigbuild's image](https://github.com/rust-cross/cargo-zigbuild/blob/main/Dockerfile)
  carries a copy of Apple's SDK. Apple licenses the SDK for Apple computers
  only, which the stubs avoid.
* [sentry-cli](https://github.com/getsentry/sentry-cli/blob/master/.github/workflows/build.yml)
  and [Turborepo](https://github.com/vercel/turborepo/blob/main/.github/workflows/turborepo-release.yml)
  sign their Mac programs with rcodesign, sentry-cli on Linux. Both build them
  on Macs.
* `jush-ai/jush-chrome-runtime` is how Jush already takes a finished part from
  a repository of its own.

## Alternatives

* **Rerun cancelled jobs automatically.** The build still waits for a Mac, for
  more than an hour on a bad day.
* **Fewer Mac jobs, both architectures in one.** Two jobs can still get no Mac,
  and each takes longer.
* **A Mac of our own, or a paid runner.** It costs money or upkeep, for
  programs that need no Mac.
* **A Mac job that starts each program and blocks nothing.** It would catch
  more, and would often be cancelled for want of a Mac.
* **Keep the helper here and build it when it changes.** A commit that changes
  it would wait for a Mac, and the build would need a store of finished helpers
  by the hash of their sources. A release and a pin do the same with what
  exists.

## Open questions

None.
