---
status: accepted
---

# The device path also serves Git, folder pickers, HTML, and window controls

## Problem

A developer opens a project on another laptop. Files lists a directory
across the room. Picking that very directory for a project, reading the
previous revision of a picture in it, or viewing a page that shows the
picture sends the answer to the server and back. A live browser has a
similar split: the picture travels directly, but a button outside the
picture always goes through the server.

## Decision

Keep the same views, actions, and URLs. Choose a path for the operation on
the device, not for the whole HTTP request. Keep the server's decisions
about who may do what. A direct peer is not an HTTP proxy.

- A folder picker names a paired device, not a conversation. With no
  conversation, allow only the picker's operations: list the home directory
  or an absolute directory, list drives, make a directory, or watch. There
  is no working tree. Share the file service, watch limits, and number
  before a listing with Files.
- A Git read names a conversation's tree and optionally another absolute
  directory on that device. Use the runner's Git service and the same
  request types and result interpretation on both paths. Send a large
  answer in pieces with back pressure. A revision is not a resumable disk
  file: finish one bounded read before answering a byte range. Never join
  answers across a change of HEAD.
- For a native download or an embedded PDF, the page first reserves one
  frame navigation with its controlling worker. Match the exact private
  file, revision, or attachment URL and a fresh random fragment that
  doesn't travel to the server. Use the sending window's client ID once,
  not the most recent tab or the referrer. Never take a reservation from
  a share or a child frame. Forget unused reservations. A reservation
  conveys no access: use the same read, admission, and path checks as for
  an ordinary fetch. Only a PDF can open inline. Keep the original name
  and let the browser stream a download to disk. Save Image keeps the version
  or revision in the preview address. If a disk file can't be resumed
  safely, start its native download on the relay so it can outlive the
  tab. Return an inert failure in place of a failed navigation, not a
  network error that a browser can retry outside the worker. Without an
  acknowledgment, use the original link or viewer. Don't start a second
  save once a frame has opened. Keep the Home Screen share sheet and
  public links unchanged.
- The server still grants the HTML URL and serves the sandbox. The page
  can give a fresh, identified frame the document and eligible local
  resources over a private port, before any document script runs. Keep the
  real URL as the base. Do not let a script name a device path, give the
  frame a general file service, or let the parent render untrusted HTML.
  Only substitute a resource when the parent can establish its meaning
  and the grant covers it. Keep the original addresses if scripts or
  styles might read them. Leave dynamic requests to the browser. A lost
  binding ends a pending delivery. Retry asks for a new grant. Keep the
  opaque origin, response policies, and cookie and referrer isolation on
  both paths.
- A plugin owns the translation of its window controls into operations.
  Only a declared call of one device's resident qualifies. Bind it to the
  same enabled plugin, conversation, device, and package as on the relay.
  The server still authorizes the operation; the runner never accepts an
  arbitrary command from a page. Keep calls that can wake a stopped Cloud
  (`CallKind::Starts`), combine answers, or use server state on the server.
  Sending a message to an existing Skydive task can resume it on a running
  device. As on the relay, the message does not wake a stopped Cloud.

Use the existing path preference, cancellation on loss of access, traffic
accounting, and rule against replay after submission. An unavailable peer,
unsupported browser, or missing binding can still use the ordinary route.
Cloud devices, shared views, and restricted devices gain no access. No new
persistent state. Update the runner wire version when the two ends must
agree. Old pages can still read over HTTP. As with a file write in 0519,
reload an old page before operating a device through a window. The relay
refuses device changes without a single-use ticket, even from an old page.

## Spike

In Chromium and WebKit a download link bypassed the worker. In Firefox
it arrived without a client ID. An ordinary frame navigation reached the
worker with a fragment but no client ID in all three engines. A sandboxed
frame bypassed the worker in WebKit. Removing the frame as soon as the
worker answered lost even a two-byte download. Leaving time for the
browser to take the response saved empty, small, and streamed files.
Firefox retried a failed navigation over HTTP when the worker returned a
network error. Closing a tab cut off a simulated download too large for
its read index, as well as one with no file stamp.

In Chromium a controlling service worker saw neither the navigation to an
opaque sandbox nor its relative images. Removing the iframe sandbox but
keeping the response sandbox did not bring the images under its control.
A small response in the same sandbox instead sent the parent a message
port. After replacing its own URL and writing the document, the frame
loaded styles, classic and module scripts, an image from bytes, a relative
request, and a directory redirect. Script order and `document.write`
matched ordinary navigation. The origin was `null`. Reading cookies, local
storage, or the parent document raised `SecurityError`. The resource
requests carried neither cookies nor a referrer.

## Prior art

[StreamSaver.js](https://github.com/jimmywarting/StreamSaver.js/blob/master/StreamSaver.js)
opens a hidden frame. Its [worker](https://github.com/jimmywarting/StreamSaver.js/blob/master/sw.js)
matches the navigation to a stream once. Jush keeps the ordinary URL,
reserves a page rather than a stream, and retires the frame after handoff.

[VS Code's webview](https://github.com/microsoft/vscode/tree/main/src/vs/workbench/contrib/webview/browser/pre)
asks the host for resources through a worker. Its
[resource loader](https://github.com/microsoft/vscode/blob/main/src/vs/workbench/contrib/webview/browser/resourceLoading.ts)
checks what the host may read. Here the worker cannot intercept the frame.
Like [SingleFile](https://github.com/gildas-lormeau/SingleFile/tree/master/core),
prepare eligible references before the page runs, but leave the page live.
[Zed](https://github.com/zed-industries/zed/blob/main/crates/project/src/git_store.rs)
addresses a remote repository rather than streaming a shell command.
[Playwright](https://github.com/microsoft/playwright/blob/main/packages/playwright-core/src/server/dispatchers/pageDispatcher.ts)
dispatches named methods on an existing page. Jush keeps the product's
own repository and plugin contracts, not a second set of commands for the
direct path.

## Alternatives

Giving a preview the product's origin would let a file read the product's
session. Forwarding arbitrary HTTP or command operations would move access
control into the browser. Neither is a transport optimization.

## Open questions

None.
