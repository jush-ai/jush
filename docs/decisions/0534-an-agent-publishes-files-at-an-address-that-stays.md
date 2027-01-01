---
status: accepted
---

# An agent publishes files at an address that stays

## Problem

Alex's agent turns the shop's orders into `feed.xml` each morning, and Alex
wants his feed reader to follow it. An attachment is a copy in one
conversation, a widget is one HTML page in a reply, and a share is a snapshot
a person reads. None has an address a program can read again tomorrow. So the
agent asks for a host, an account there and a key, for one static file.

## Decision

An agent publishes a file or a directory. It gets an address on Jush's own
host, which stays the same while what is there changes.

```text
$ jush publish put feed.xml --name news --type application/rss+xml
news@1 is published: 1 file, 4117 bytes
https://jush.example/p/news-Jq3vX8mT2kLw9RbN4cYz7e/feed.xml

$ jush publish put feed.xml --name news --type application/rss+xml
news@2 is published: 1 file changed
https://jush.example/p/news-Jq3vX8mT2kLw9RbN4cYz7e/feed.xml

$ jush publish put ./dist --name orders
orders@1 is published: 14 files, 812 KB
https://jush.example/p/orders-h5KpW2sVd8QfG7uMx3aZ9t/
```

`list`, `history` and `restore news@1` do what they do for a skill.

Any static file can be published: a feed, JSON, an image, or a built web app
of many files. Jush runs nothing for it on the server and takes nothing from a
visitor. It needs no domain, certificate or setting of its own.

### The address

- **`/p/<name>-<key>/<path>`.** Jush makes it at the first `put`, and no later
  one changes it. The key is 128 random bits.
- **The name is the user's own.** A second `put` of a name is its next version.
- **A directory's address** leads to its `index.html`, and a publication of a
  single file leads to that file. Any other directory is a 404: Jush lists no
  files.
- **An address is never given out again** after its publication is deleted.

### Who can read it

Whoever has the address, a person or a program, without signing in. There is
nothing else to set: the address is the key, as a share's link is. It can't be
guessed, no list names it, and answers ask search engines to leave it out. To
make something public, the user puts the address where others find it.

*Reset Address* makes a new key. The old address is a 404 from then on, as any
address is that leads nowhere. What someone already read stays with them, so
this is no place for a secret, and the command's help says so.

### What a reader gets

- **The same bytes.** Jush changes nothing in a file and puts no page around
  it.
- **The right type**, from the file's extension, or from `--type` for a single
  file.
- **A whole version.** `put` replaces every file at once, so no answer is half
  written.
- **A cheap second read.** An answer carries an `ETag` and `no-cache`: a reader
  asks each time, and a file that did not change is a 304 without a body. Byte
  ranges work, for video.
- **From any page.** `Access-Control-Allow-Origin: *` lets another site's page
  fetch it.

### What a published page cannot do

Jush controls the user's devices, and a published page has Jush's own host. A
page with Jush's origin could run commands on them. So every answer under `/p/`
carries the sandbox the File view's HTML files have. The browser then gives the
page an origin of its own, which is no one's:

- It reads nothing of Jush, and the backend refuses what it tries to change.
- It has no cookies and no `localStorage`, `indexedDB` or service worker. Code
  that reads `localStorage` without a `try` stops there. The command's help
  tells the agent so, and to build with relative URLs and hash routes.

A page could still draw a false Jush sign-in form under Jush's host. Only the
users of this Jush can publish.

### Versions

A version is every file at once, with its time and its conversation, as a saved
skill's is. Restoring version 1 makes version 3 of its files. A `put` of the
files in use makes none. Two versions share the files they have in common.

A schedule may publish each hour, so replaced versions do not all stay: one is
kept for 30 days, and goes with the next version published after that, or when
Jush next clears the user's unused files. An hourly feed of 1 MB then holds about
720 MB, not 8.8 GB after a year.

### What the user sees

```text
Settings › Published

  news                                     Version 2 · 5 minutes ago   ⧉  ⋯
  /p/news-Jq3vX8mT2kLw9RbN4cYz7e/
  orders                                   Version 1 · yesterday       ⧉  ⋯
  /p/orders-h5KpW2sVd8QfG7uMx3aZ9t/
```

A row's button copies the address. Its menu has Open, Reset Address, History
and Delete. History lists the versions and restores one. An agent can neither
reset an address nor delete a publication, since nothing brings either back.

### The design to build from

```rust
/// A publication, in the control database, which an address finds without
/// knowing its user.
struct Publication {
    /// The key in its address, never used again.
    key: PublicationKey,
    owner: UserId,
    name: String,
    current: u32,
}

/// One version. Its files name the user's blobs, and so keep them.
struct PublicationVersion {
    number: u32,
    published_at: Timestamp,
    conversation: ConversationId,
    /// When a later version took its place.
    replaced_at: Option<Timestamp>,
    files: Vec<PublishedFile>,
}

struct PublishedFile { path: String, blob: BlobRef, size: u64, media_type: String }
```

- **`put`** reads the files as `jush skills save` does. It hashes on the device,
  sends only what the user's blobs lack, and leaves out `.git`, `node_modules`,
  `.env` and the like, naming each on stderr. It refuses a symbolic link.
- **One transaction** adds the version and makes it current.
- **The sandbox** is set by one layer over the whole route, errors and redirects
  included. A PDF has Gitea's policy instead, since Safari shows none in a
  sandbox. The route sets no cookie and refuses a request for a service worker's
  script.
- **HTML only at a path with an extension.** A directory's address redirects to
  `index.html`, and `put` refuses HTML in a file without an extension. The
  service worker of an older build would keep such an answer as Jush's own page
  (see Spike).
- **The service worker, its notifications and its transfers** treat `/p/` as
  they treat `/s/`: not a page of the app.
- **A shared conversation's page** takes scripts from `/assets/` instead of its
  whole origin, which now holds users' files.

## Spike

Hostile pages ran in Chrome against a small server with these headers, beside an
app page with Jush's real service worker.

- **Does the sandbox hold?** Yes. Cookies, `localStorage`, `indexedDB`, caches
  and registering a worker each threw `SecurityError`. Reading the API failed.
  A POST and a WebSocket arrived without the cookie and were refused. A script
  in an SVG and one in an XML file also ran with no origin. The page's own
  scripts, modules and JSON loaded.
- **Can a page get around it?** Yes, before this design. The service worker
  keeps any HTML that names the current build, if its address has no extension,
  as the app's page for when the server is away. A published page naming that
  build was then shown at `/` **with Jush's origin**. With `/p/` left out of the
  worker, the app showed. With today's worker and the redirect to a name with an
  extension, the app showed too. Both are in the design, since a browser can
  still hold the old worker when the server is new.
- **Does a signed-in visitor matter?** No. The page's scripts and styles are
  asked for without the cookie, so an address only its user could open would
  need a second address for them. This is one reason the address is the only key.

The product check then ran a hostile page on the finished build. Chromium and
WebKit, Safari's engine, both gave it no origin, no cookies and no storage, and
the worker of the app kept nothing of it. Firefox was not tried.

## Prior art

- **[Gitea](https://github.com/go-gitea/gitea/blob/964f977/modules/httplib/serve.go)**
  serves users' files from its own origin under `sandbox allow-scripts …`, and
  its artifact previews allow every origin, for the same reason as here. It puts
  a script into previewed HTML; Jush leaves the bytes alone.
- **[GitHub's raw files](https://raw.githubusercontent.com/github/gitignore/main/README.md)**
  come with a sandbox, `nosniff`, any origin allowed and an `ETag`, on a domain
  of their own, and HTML as plain text.
- **[pico's pgs](https://github.com/picosh/pico/tree/2a605e1/pkg/apps/pgs)**
  publishes a directory over SSH, each site at a subdomain of its own, with an
  access list this leaves out.
- **[Claude Code's artifacts](https://code.claude.com/docs/en/artifacts)** keep
  one address through updates, as here, and are private until shared. They are
  pages for people who sign in, not files for programs.

## Alternatives

- **Access levels: only the user, anyone with the link, public.** A program
  cannot sign in, so the first is of no use to it, and the other two differ only
  in whether the address can be guessed.
- **A subdomain for each publication.** The browser would isolate them without
  a sandbox, and `localStorage` would work. Each Jush would need a domain, DNS
  and a wildcard certificate before its first file.
- **One shared domain that Jush's makers run.** No setup for users, but a
  service to run, pay for and police, where one phishing page can block everyone.
- **A stand-in for `localStorage`.** It needs a script put into each page, and
  so changes the bytes.
- **A bar over each page that says who published it.** It needs a page around
  the file, which a program cannot read.
- **Publishing a running server's port.** It depends on cookies and root paths,
  which this sandbox takes away.

## Open questions

None.
