---
status: accepted
---

# The programs that load OpenH264 link the device's glibc on Linux

## Problem

An agent on a Linux device records a tab and exports the recording with its
clicks drawn. The export fails with "Dynamic loading not supported". Every
Linux device and every Cloud has the same failure, and a screen task cannot
start on them at all.

The programs Jush runs on a Linux device are static musl executables, so that
one file runs on every distribution. A static program cannot load a library.
OpenH264, which decodes and codes these videos, is a library that Jush must
load: Cisco pays its patent royalties only for the build that Cisco itself
serves, so Jush cannot link a build of its own.

## Decision

`jush-browser`, `jush-mobile` and `jush-skydive`, the programs that load
OpenH264, link the device's glibc on Linux, 2.28 or newer. The runner and the
other command programs stay static.

* **The release keeps its names.** A Linux device asks for
  `x86_64-unknown-linux-musl` or `aarch64-unknown-linux-musl`, and gets every
  package under that name as before, whichever C library the program links. No
  runner, backend or stored descriptor changes, so an older runner takes the
  new programs.
* **The build has one place that knows.** `Executable::cargo_target` maps a
  release's target to the Rust target that makes it. Building, packaging and
  the server's release all find a program through it:

  ```rust
  impl Executable {
      /// The Rust target that makes its release for `target`.
      fn cargo_target(self, target: &'static str) -> &'static str;
  }
  ```

* **The memory allocator is glibc's.** mimalloc replaces musl's allocator,
  which takes one lock for all threads and gives memory back around small
  allocations. glibc's does neither.
* **What the device needs.** 2.28 is what Chrome needs already, so no device
  loses its browser. It covers Debian 10, Ubuntu 20.04, RHEL 8 and later. On a
  device without glibc, such as Alpine, the command answers:

  ```text
  jush.browser needs glibc 2.28 or newer, which this device does not have
  ```

  The browser no longer reads the device's glibc version before an
  installation, because a program that runs has it.
* **What OpenH264 itself needs.** Cisco's build needs glibc 2.34 and
  `libstdc++`. On a device between the two versions, such as Debian 11, the
  browser works as before, and what needs OpenH264 says why it did not load.

A release builds the dependencies of these three programs for one more Rust
target on each Linux architecture.

## Spike

* **Does the glibc build load the library?** On an Ubuntu 26.04 device,
  `jush-skydive` linked against 2.28 loaded Cisco's library and decoded a tab's
  pictures, where the static build failed.
* **What it costs to build.** The three programs with their dependencies took
  2.5 minutes from nothing on a busy machine with 14 cores.

## Prior art

* [Visual Studio Code's server](https://code.visualstudio.com/docs/remote/faq)
  for a remote Linux machine links glibc and needs 2.28.
* [Node.js](https://github.com/nodejs/node/blob/main/BUILDING.md) publishes its
  Linux builds against glibc 2.28.
* Firefox downloads the same library from Cisco and loads it into a glibc
  program.

## Alternatives

* **Link OpenH264 built from its source.** Cisco's royalties do not cover it.
* **Decode in Chrome.** Chrome decodes H.264 itself, but a mobile device's
  screen and an export would then need a browser running beside them.
* **A small glibc helper beside each static program.** The runner installs one
  file for each package, and every picture would cross one more process.
* **Every program on glibc.** The runner would no longer start on Alpine, where
  its shell and files work today.

## Open questions

None.
