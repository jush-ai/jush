---
status: proposed
---

# A build compiles only what changed

## Problem

A push to `main` that changes one line of a provider compiles all of Jush
again, on fourteen machines, and its Canary comes about 17 minutes later.

Nothing in the change asks for that. Each build has a version of its own,
`0.3.6571`, and the build workflow writes it into the workspace's `Cargo.toml`
before it compiles. A crate's version is part of what Cargo compares, so every
one of the 91 crates of the server's job is new to it.

The version costs the user's devices too. It ends up in the runner and, by way
of the crates' names in the compiled code, in every command program. So each
upgrade of a server gives each device a new runner and six new programs,
though most releases change none of them: of the last 69 builds of `main`, 43
touched no crate of the runner, and 43 none of the command programs. The device
downloads them, and its runner restarts.

## Decision

**A build compiles the crates a push changed and those that depend on them, and
takes the rest from the build before.** A runner or a command program none of
whose crates changed is then the same file in the next release, and **no device
downloads or restarts it**.

### The version

* The programs of the server, `jush-backend`, `jush-machine-manager` and
  `jush-server`, are stamped with the version. Each one's `main` calls
  `jush_shared_artifacts::stamp!()`, which reads `JUSH_BUILD_VERSION` as that
  one crate compiles. Everything else asks `build_version()` as it runs. A new
  version compiles three small crates and links three programs.
* **The runner and the command programs have no version.** They never needed
  one: a runner release is named by the SHA-256 of what it consists of, and a
  device keeps a command program by its SHA-256.
  * `jush-runner --version` prints that release rather than `0.3.6571`, and
    `development` for a runner that was not installed.
  * `jush-fetch` names itself `jush-fetch/1.0` to web sites. The number changes
    with how it asks for pages, as in `ChatGPT-User/1.0`.
* A server's release, its packages and Settings › About keep the version they
  have today.
* A developer's build has the version committed in `Cargo.toml`, as today.
  `.github/actions/stamp-version` goes.

### A runner two server releases hold

A runner now runs on while the server moves to its next release. Four places
took the runner's release for the server's, and change:

* The backend serves the runner's installer and update from its own release when
  that holds the runner, and from the next, announced one only otherwise. The
  next one's files go when a newer release takes its place.
* A device told to download the next release ahead downloads no runner when it
  runs that one.
* A download ahead is known by all it names, the runner and the command
  programs, so a newer release with the same runner replaces it. The wire's
  `prefetch` and its answers carry that digest as `id`.
* A command program downloaded ahead counts as one of the running release once
  the device installs it for that, so Delete Components removes it, and the
  device reports it under the newest release's version.

### What a build keeps

```text
job starts                                            job ends
  │ restore the dependencies   (saved when they change)
  │ restore the workspace's crates (saved at every build) ──► save them
  │ mark the files that are the same as in that build
  ▼
  cargo build: compiles what differs, and what depends on it
```

* `.github/actions/rust-cache` keeps a second cache entry for each job: the
  compiled crates of the workspace, the job's `xtask` and, for the devices'
  programs, their compressed copies. The CI's jobs use the same action.
* An entry belongs to the one entry of the dependencies its crates were compiled
  against. When the dependencies change, the workspace compiles whole once. So
  it does when the way the programs are linked changes, or a stub of a macOS
  library, which Cargo does not see.
* Cargo compares the content of source files, not their times. It compares a
  build script's inputs by time only, so each file whose Git hash is the same as
  in the build the entry comes from gets a time long past, and any other the
  present.
* GitHub drops the entries not used for longest once the cache holds 50 GB.
* The Mac runner is signed with a fixed signing time, which lies within the
  certificate's validity, so signing the same program gives the same file.
* A program that did not change is the last build's file, taken from the cache.
  Once the cache is gone, as after a change of the dependencies, it compiles
  again, and most programs then come out as different files of the same code.
  Each device replaces its runner that once, as it does today at every upgrade.
* The server's job checks that its three programs say the build's version.

### A change that goes unseen

The one danger is a build that keeps a crate it should have compiled. It can
only come from a file Cargo does not know a crate reads. `rust_i18n` reads the
translations that way: two of the three crates with translations told Cargo of
them in a build script, and the backend's shard did not, so a change to its
translations alone left a developer's build as it was. It has the script now.
The other files are read with `include_str!` and `include_bytes!`, which Cargo
knows, or in build scripts that name them.

## Spike

The server's compile was replayed for the last 36 pushes, each on the products
of the one before, on four cores. Then the branch was built on GitHub, and a
server with a paired Linux device moved from one of its builds to the next.

| Question | Result |
|---|---|
| How much does the server's compile gain? | 162 seconds on average, instead of 347 with only a new version. Twelve of the 36 pushes took less than 40 seconds, five more than 300 |
| Is the server alone enough? | No. The command programs' jobs take as long, so nothing would end sooner. 25 of the 36 pushes changed none of them |
| How long does a build take on GitHub? | 8m22s after a change to one large crate of the server, where the same build took 12m10s with nothing kept. The runners' and command programs' jobs took 64 to 97 seconds instead of 245 to 590. A build that changed only the version took 4m28s |
| Do unchanged programs stay the same files? | Yes, all of them for all six targets, the signed Mac runners included |
| Does a device keep its runner through an upgrade? | Yes. The runner's process stayed and a command it ran went on to its end. The device was back within a second of the switch and named its programs by the new version, with nothing downloaded |
| What does the cache cost? | About 3.4 GB for each build and 0.5 GB for each run of the CI, within the 50 GB it is kept to |

A change to a crate that most others use, such as `shared-types`, still compiles
nearly everything and gains little.

## Prior art

* [rules_rust](https://github.com/bazelbuild/rules_rust/pull/1452), Bazel's
  rules for Rust, stamps binaries alone and no library, since a stamped library
  spoils the cache. This follows it.
* [cargo-hold](https://github.com/Ellipsis-Labs/cargo-hold) keeps a list of the
  files' hashes beside the cached build and gives the unchanged ones their old
  times. This does the same with the hashes Git already has, in a few lines of
  shell, and for build scripts alone.
* [rust-cache](https://github.com/Swatinem/rust-cache) leaves the workspace's
  crates out of the cache, since in most projects each run changes them. In
  Jush's a push changes few.

## Alternatives

* **[sccache](https://github.com/mozilla/sccache/blob/main/docs/Rust.md)**,
  which keeps each compiled crate by the hash of its inputs. It needs the
  version gone from the crates just the same, never keeps a linked program,
  which is most of the command programs' time, and adds a tool to every job.
* **Write the version into the finished program**, over a placeholder. It saves
  linking three programs, 15 seconds at the same time as others, for a step that
  edits executables.
* **Keep the version in the runner.** Its slowest step, the link, would run at
  every build, and each device would go on replacing its runner at each upgrade.
* **Split the largest crates**, so that a change compiles less. It helps the
  pushes this helps least, and stays open.

## Open questions

None.
