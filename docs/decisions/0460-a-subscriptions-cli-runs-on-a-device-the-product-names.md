---
status: proposed
---

# A subscription's CLI runs on a device the product names

Supersedes in part:

- 0443 (The core runs agents; Jush's product is built on it): signing in to a
  subscription, its accounts and their rotation stay in the core.
- 0353 (Claude Code's machine becomes the subscriptions machine) and 0411 (A
  subscription account can have a machine of its own): the machines belong to
  Jush's server, and the core knows a device alone.
- 0457 (The web app's preferences belong to Jush's server): the preference
  `storage` follows the others.

This is the last of three records for 0443's eighth package, and builds on 0458.

## Problem

The SDK's README offers a program the subscription `claude-code`. The sign-in
fails at once:

```text
The instance has no master yet
```

Claude Code is a program of its vendor's, which Jush runs beside the core. It
runs on the *Subscriptions machine*, or on a machine made for one account, and
the core asks Jush's server for either. A program has no such machines, no
*master*, and no way to say where the CLI should run, although it has devices.

The core also holds what only the server's machines have: the proxies they
connect through, which of the two kinds a new sign-in gets, and when a machine
without an account is deleted.

Settings › Storage is the same. The core keeps the rules for how long scratch
files stay on a device and what each device last measured, for a page that a
program does not have.

## Decision

A user of the web app sees no change.

A sign-in whose vendor has a CLI names the device it runs on:

```ts
const signIn = await core.providers.signIn({ providerType: 'claude-code', device: 'claude' })
```

The core installs the CLI on the device `claude`, keeps the account's sign-in
there, and runs every request of the account there. It asks for the device with
0458's `start` when it has no runner. A sign-in without `device` is refused with
a sentence that says what to add.

Whoever has a shell on that device can read the sign-in, so the README tells a
program to use one that no conversation works on.

A program's device can be a person's own computer:

- What the CLIs keep there is in the directory of the device's runner, under
  `subscription-cli`, never in the person's home, and goes when the runner is
  removed. The server's machines keep it in their home, as today.
- A process uses the account that signed in, and never an API key or another
  account that the computer's environment names, such as `ANTHROPIC_API_KEY`.
- On a Mac, Claude Code keeps its sign-in in the login keychain and not in a
  file. Removing the account there deletes its directory and leaves the item
  `Claude Code-credentials-…` in the keychain. Antigravity keeps its sign-in in
  the file on every system.

### What stays in the core

| Part | What it covers |
| --- | --- |
| Subscriptions | Sign-in, accounts, their order and rotation, usage, as the SDK has them |
| A CLI on a device | Its install and versions, an account's directory, starting a process for a request, keeping an idle one |
| Connect Through | The device a provider entry's requests go out through |

0443 put signing in and accounts with the product. A subscription account is a
key that renews itself, though, and 0443 keeps provider entries and keys in the
core because every application of Jush had to build them again.

### What moves to the server

| Part | What it covers |
| --- | --- |
| Machines of accounts | The Subscriptions machine, a machine for one account, the choice between them, their making and removal |
| Proxies | Their settings and secrets, and which machine uses which |
| Settings › Storage | The rules, what each device measured, and the buttons that clean up |

### The interfaces

- An account's record names its `device`. The server picks the device before it
  asks the core for the sign-in, and so refuses a missing proxy itself.
- Reading how much of a subscription is used, when nobody asked, does not start
  a device. It waits until one runs. Reading an account's models again once
  they are old, and getting a conversation ready as the user opens it, do start
  it, as today.
- When an account goes, or signs in again on another device, the core removes
  its sign-in from the device it leaves, at once if a runner serves the device
  and otherwise when one connects, and tells the starter. The server then
  deletes a machine that no account names.
- The Subscriptions machine serves every user from the core of the instance's
  master. The server brings a request of another user's core there. The core
  knows only that whoever runs it may have an account's CLI run elsewhere.
- A device's record says whether it runs accounts alone. The server's machines
  do, so the core keeps them out of its lists, its conversations and `jush
  device`, as it does today. A device a program names for a sign-in is one like
  any other.
- `POST /providers/subscription-login`, `/providers/{id}/accounts/login` and
  `/providers/{id}/cli/install` take a device in the core. The server has routes
  of its own at the same addresses, which take what the page asks, the server or
  a proxy, and give the core the device.
- The page learns which machine of its own an account is on, and which proxy it
  uses, from a part of the server's product state, not from the account.
- How long scratch files and browser caches stay on a device is a setting that
  the program gives with its devices: `Jush.start({ devices: { start, storage }
  })`, with the defaults of today. The preference `storage` is gone.

### Data

- An account of the server keeps the machine it is on, as its `device`.
- The split of the server's database, which no server has run yet, writes
  proxies and the machines into the server's own tables, in its control
  database, and the rules and measurements of storage into each user's
  `product.sqlite`.
- A core that a program made with an earlier version has no account with a CLI,
  since none could sign in. It drops the preference `storage`.

## Spike

- **The problem above**, with the published SDK 0.3.6551: `claude-code` failed
  with that sentence, and `codex` answered the address and the code to sign in
  with.
- **Claude Code on a Mac**, version 2.1.357 with a stand-in for the `security`
  command: the CLI names its keychain item after the path of its configuration
  directory. Jush renames that directory once a sign-in succeeds, and the CLI
  then said `"loggedIn": false`. With `CLAUDE_SECURESTORAGE_CONFIG_DIR` set to
  the first path it found the item again, so Jush keeps that path in the
  directory and sets the variable.
- **Antigravity on a Mac**, version 1.6.3: every home shares one keychain item
  with the person's own `agy`, and `AGY_CLI_FORCE_FILE_TOKEN_STORAGE` has it use
  the file.
- **Not run:** a whole sign-in to Claude Code on a program's device, which needs
  an account. The build checks it up to the vendor's address, and with the
  user's own account if they want to.
- **Claude Code on Windows and Linux**, the same version, uses a file. In a
  desktop session on Windows 11 it wrote a secret to `.credentials.json` in its
  configuration directory and nothing to the Credential Manager, and a sign-in
  in that file was still found after the rename. Its program names a store in
  the Credential Manager too, which a later version may turn on, and none of a
  Linux desktop.

## Prior art

- The [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/hosting) runs
  Claude Code as a process beside the program, or through
  `spawnClaudeCodeProcess` on a machine the program picks.
- [OpenCode](https://github.com/sst/opencode) keeps the accounts of its
  providers in its core, and calls vendors itself.

Jush does the first for vendors that ask for their CLI and the second for the
others.

## Alternatives

- **Move accounts to the server too**, as 0443's table says. A program that
  rotates among several accounts would lose it, or write it again.
- **Run the CLI beside `jush-core` when no device is named.** The process would
  share the core's user, files and network, with no limit on its memory. Naming
  a device that runs on the same machine is one line, and is the program's
  choice.
- **Take subscriptions with a CLI out of the SDK.** It would remove a line of
  the README rather than make it true.
- **Never rename a sign-in's directory**, and keep its name in the account's
  record. It would hold for every credential store and needs no variable of the
  vendor's, but two entries with the same account share one directory today, and
  each would need its own, with the rules for replacing and deleting it. It is
  the way to go if another system's store turns out to need it.

## Open questions

None.
