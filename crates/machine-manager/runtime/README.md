# Cloud runtime inputs

`release.json` pins the gVisor release the machine manager runs, and
`sing-box.json` the sing-box release that carries a machine behind a proxy
(`crates/machine-manager/src/singbox_release.rs`). Each pins:

- Upstream's version, the same on amd64 and arm64
- The SHA-512 of each architecture's archive

`jush-server` fetches the archive of the server's architecture from upstream,
checks its SHA-512 and unpacks what the manager runs into
`/opt/jush/gvisor/<version>/` (`crates/server/src/gvisor.rs`).

The machine manager fetches sing-box on its first proxied machine, checks the
archive's SHA-512 and unpacks only the `sing-box` program into
`/opt/jush/sing-box/<version>/`.

The runtime profile belongs to `crates/machine-manager/src/sandbox/oci.rs`.

## Adopting a new gVisor version

A new pin passes the Cloud acceptance on both Linux architectures and the
checks of two bugs
earlier versions had:

- **The seccomp trap's first argument, on arm64.** When a seccomp filter
  returns `SECCOMP_RET_TRAP`, Linux delivers SIGSYS with X0 still holding the
  syscall's first argument. gVisor before release-20261005.0 wrote the syscall
  number there instead, and Chrome's sandbox, whose signal handler reads that
  argument, crashed. Jush ran a patched arm64 build until upstream fixed it.

  `seccomp-trap.c` traps a `getpid` call whose first argument is `0x123456` and
  prints what the handler finds in X0. On arm64, natively and under the new
  `runsc`, both runs must print `0x123456`:

  ```sh
  cc -O2 -static -o seccomp-trap seccomp-trap.c
  ./seccomp-trap
  sudo runsc --platform=systrap --network=none do ./seccomp-trap
  ```

- **Short reads of a host Unix socket.** A read of a host-backed Unix stream
  socket returns at most the socket's `SO_SNDBUF`, even when more is queued
  ([google/gvisor#15639](https://github.com/google/gvisor/issues/15639)). The
  backend keeps its runner socket's connections from queueing more
  (`crates/backend-http/src/lib.rs`).

  A pin that fixes it lets the workaround in
  `crates/backend-http/src/listener.rs` go, once a Cloud's large attachments
  arrive without it.

## Adopting a new sing-box version

Pin the SHA-512 of both upstream archives
(`sing-box-<version>-linux-{amd64,arm64}.tar.gz`) after checking each
against the SHA-256 the GitHub release lists. A new pin passes `sing-box
check` with the configuration `network::egress` writes, and a machine behind
a proxy reaches the vendor through it. A new outbound type that needs a file
of the archive besides `sing-box`, such as `naive`'s `libcronet.so`, isn't
allowed until the unpacking takes that file too.
