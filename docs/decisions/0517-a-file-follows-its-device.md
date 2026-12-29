---
status: accepted
---

# A file follows its device wherever the page opens it

## Problem

A browser on a second laptop saves `report.pdf`. Save on the tab can get
`report.pdf` from the first laptop instead. The tab knows which device owns
the download, but the file lookup asks for the conversation's primary tree.
Even when the attachment picker gets the device right, it uses the relay
while Files reads the same file directly.

## Decision

Resolve the device before choosing the path. A window's device travels with
its downloads, previews, and Show in Files. A file card still prefers the
current file only on the original, online primary device. Check by opening
zero bytes there, not by reading the file or trusting a cached listing.

```ts
function directRouteOn(conversation: string, device: string | null): DirectRoute | null
```

`null` asks for the current primary. A named device must still be among
`sessionDevices`: primary, attached, or in use by a running subagent. Use
respectively the conversation's directory, the attachment's directory or
home, and home. Never substitute a subagent's working directory. Only an
online, paired device qualifies. Archived conversations, Cloud devices,
and stale bindings have no direct route. Keep relay checks intact.

The page uses the device ID, not the subagent's display label. A cached
transcript can paint a view but cannot establish a binding. Wait for the
conversation lane's handshake. The relay admits a page to a private live
descendant's device for that assignment only. The assignment ending or
moving ends its borrowed streams, even if the next round uses the same
device. A shared worker is the root of its own private branch. Pool
membership, old rounds, and a subagent's attachments grant nothing. This doesn't attach the device or
change what an agent's commands can reach. A child file card still needs
both primary devices to agree before it can open a current file directly.

The worker and page recognize the same raw URLs, with or without a device.
A watch follows the device it serves. A change of binding invalidates the
old route even if the peer still serves another conversation. Cancel a
channel that hasn't sent its header yet. Only the primary watch has a
working tree; on another device, the watch counts each subscription
against the same outside limit as the relay. A shared subscription can
move to another view's watch when its first binding goes away. No new
data is stored. An old worker, page, or runner can still use the relay.

Automatic treats a completed probe round with no direct answers as a lost
round, not as a path that hasn't been measured. Retry a rejected path on
use after the usual retry wait, without probing idle devices. Keep Prefer
P2P and Relay Only. A live peer's failure doesn't close the file peer.

## Spike

With a connected peer and 20 relay answers, dropping 19 of 20 direct
answers chose the relay, but dropping 20 chose direct. The meter knows
whether it tested the current peer even when no latency can be reported.
With different primary and attached device IDs, both live windows generated
primary file URLs. Their session keys already distinguish the devices.

## Prior art

[VS Code's file service](https://github.com/microsoft/vscode/blob/main/src/vs/platform/files/common/fileService.ts)
resolves a resource to a provider before checking the operation it offers.
Jush resolves a conversation binding first, then chooses a transport to the
same device. [Tailscale's endpoint](https://github.com/tailscale/tailscale/blob/main/wgengine/magicsock/endpoint.go)
keeps a relay when the direct address is uncertain and probes for a better
path. Jush retries the existing peer rather than discovering new addresses.

## Alternatives

Using the primary device for every URL loses the file's identity. Treating
a connected peer as sufficient ignores loss. In the trial in decision 0247,
a lossy direct transfer took 63 seconds against 4 seconds on the relay.

## Open questions

None.
