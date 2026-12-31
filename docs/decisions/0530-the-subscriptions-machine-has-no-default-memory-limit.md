---
status: accepted
---

# The Subscriptions machine has no default memory limit

Supersedes: the default memory limit in 0353 (Claude Code's machine becomes
the subscriptions machine, which runs every subscription's CLI).

## Problem

Alex runs several conversations at once. Together their subscription CLIs
need more than 4 GiB. The machine they share runs out of memory and every
CLI on it stops, even though the host has memory to spare.

## Decision

By default Jush sets neither a memory limit nor a swap limit on the shared
Subscriptions machine. Its processes compete for the host's memory. If the
host itself runs out, other services can be affected too.

Keep `JUSH_MANAGED_SUBSCRIPTIONS_MEM_MIB` as an optional positive MiB count
for operators who set a budget. With a budget, the limit on memory plus
swap still equals the memory limit. With `JUSH_MANAGED_LIMITS=off`, an
explicit budget remains an error.

The manager selects the memory limit by machine when it builds the OCI
configuration. An absent limit omits `linux.resources.memory`, not the
cgroup. CPU and PID limits, ordinary Clouds and machines dedicated to an
account do not change. No new scheduling or eviction policy is involved.

Like other sandbox settings this takes effect on the next sandbox boot.
An upgrade can take over a running sandbox, whose resources stay in place.
A handover record from an older manager need not distinguish the shared
machine from a user's Cloud. Never remove a running Cloud's limit on the
strength of that record. No stored data or protocol changes.

## Spike

On a 7 GiB test VM, gVisor started a sandbox from the manager's OCI
configuration for each kind of machine. The Subscriptions machine wrote
and read back 4,352 MiB. Both cgroup v2 memory and swap limits read `max`.
With an explicit 768 MiB budget it got 768 MiB and no swap. A user's Cloud
still got 2 GiB and an account machine 1 GiB. All four kept the same CPU
and PID limits.

## Prior art

- gVisor skips memory settings on [cgroup v1](https://github.com/google/gvisor/blob/master/runsc/cgroup/cgroup.go#L878-L890)
  and [cgroup v2](https://github.com/google/gvisor/blob/master/runsc/cgroup/cgroup_v2.go#L581-L595)
  when the OCI memory section is absent. Jush uses that path.
- [OpenContainers](https://github.com/opencontainers/cgroups/blob/main/fs2/memory.go#L29-L53)
  also leaves an unspecified budget alone. With cgroup v2, equal memory
  and combined limits disable swap.

## Alternatives

- A larger fixed limit still ties unrelated conversations to one budget.
- Disabling all cgroups would remove other machines' limits as well.

## Open questions

None.
