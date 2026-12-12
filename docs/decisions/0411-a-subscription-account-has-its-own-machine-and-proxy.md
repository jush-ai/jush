---
status: accepted
---

# A subscription account can have a machine of its own, which reaches the network only through the account's proxy

Supersedes: 0353 (Claude Code's machine becomes the subscriptions machine,
which runs every subscription's CLI), the part that every account of every
subscription CLI runs on one machine. The shared machine stays as one of two
choices.

## Problem

Alex runs a Jush server and signs in to two Claude accounts, one for work and
one of their own. Alex wants the work account to reach the vendor through a
proxy in Tokyo and the other through one in Frankfurt. Today neither is
possible:

- Both accounts run on the one Subscriptions machine, so they share its
  network, its processes' user and its copy of the CLI.
- Claude Code's page has no Connect Through, because its requests are its
  CLI's, not the backend's.
- A proxy variable in `~/.profile`, which serves a Cloud, never reaches the
  CLIs: a managed machine's runner reads no login-shell files
  (`crates/runner/src/main.rs`). It would not be enough either. It binds only
  the programs that read it, and
  [Claude Code takes no SOCKS proxy](https://code.claude.com/docs/en/network-config).

What Alex needs is stronger than a proxy setting. Whatever runs on the
account's machine, a program, a script or a DNS question, goes through the
account's proxy without exception, and when the proxy is wrong or down the
machine has no network. It never falls back to the server's own connection.

## Decision

Four rules carry the whole design:

1. **An account's record says where the account runs.** A setting decides
   where a *new* sign-in goes and nothing else reads it.
2. **An account with a proxy has a machine of its own.** The shared machine
   never has a proxy.
3. **A machine's network is fixed before the machine starts.** It is the
   server's or one proxy's, and it never changes while the machine runs.
4. **A sign-in stays on the machine it was made on.** An account that needs
   another machine signs in again there.

Only the machines of subscription accounts are concerned. Clouds, the
Subscriptions machine and the backend keep the network they have.

### What the user sees

#### Proxies

The master and administrators have **Settings › Proxies**, after Users and
Cloud. Add Proxy creates the proxy at once and selects it, as Add Provider
does. One that still lacks a field shows the rail's yellow dot and isn't
offered to accounts.

```text
Proxies                     +  │  Tokyo
───────────────────────────────┤  ──────────────────────────────────────────
● Tokyo                        │  Name       [Tokyo                        ]
  SOCKS5 · 2 accounts          │  Type       [SOCKS5 | sing-box]
● Frankfurt                    │  Server     [192.0.2.10     ]  Port [1080 ]
  sing-box · 1 account         │  User       [alex           ]
                               │  Password   [••••••••       ]
                               │  ──────────────────────────────────────────
                               │  Used by 2 accounts        [Test]  [Remove]
```

- With **sing-box** chosen, one field, Outbound, takes one sing-box outbound
  as JSON. Jush writes the rest of the configuration.
- A saved password or outbound is never sent back to a page. The page shows
  that one is set, and typing replaces it.
- **Test** opens a connection through the proxy and answers with a toast:
  *Tokyo works. Its address is 203.0.113.7.*, or why it doesn't.
- A proxy that accounts use can't be removed: *2 accounts connect through
  Tokyo. Choose another for them first.*

#### An account's proxy

On the page of Claude Code and Antigravity, each account has Connect
Through, the name the choice already has on an API key's page and on
ChatGPT's. The row is there once the server has a proxy.

```text
Claude                                                     [+ Add Account]
  alex@example.com   Max   Active
  5-hour  ▓▓▓▓▓▓░░░░ 62%        Weekly  ▓▓░░░░░░░░ 18%
  Connect through   [Tokyo ▾]        Server / Tokyo / Frankfurt
  ------------------------------------------------------------------------
  sam@example.com    Pro
  Connect through   [Server ▾]
```

A sign-in is network traffic too, so the choice comes before it. On a server
with proxies, the sign-in dialog opens on the choice, with nothing chosen:

```text
┌ Sign in to Claude ───────────────────────────────┐
│ Connect through                  [Choose…     ▾] │
│ The account signs in and works through it.       │
│                            [Cancel]  [Continue]  │
└──────────────────────────────────────────────────┘
```

| The user | What happens |
| --- | --- |
| Adds an account and chooses Tokyo | The account gets a machine of its own, whose first packet already goes through Tokyo |
| Signs in again to an account that uses Tokyo | The sign-in goes through Tokyo, with no question |
| Changes Tokyo to Frankfurt | The account's processes close, as when it signs in again today, and its machine stops. The next request starts it behind Frankfurt |
| Changes Tokyo to Server | A question first: *Connect from the server? alex@example.com will no longer go through Tokyo, and the vendor will see the server's address.* |
| Changes Tokyo's server or password, as an administrator | The machines of the accounts that use Tokyo stop, and start with the new settings at their next request |
| Changes a proxy while a machine that uses it fails to stop | The change is saved and an error says the machine didn't stop. The machine takes no new work, and stops before its next request starts it behind the new settings |
| Chooses Tokyo for an account on the shared machine | A question first: *Sign in again to connect through Tokyo?* Until the new sign-in completes, the account works as before |

`jush providers` shows an account's choice and doesn't change it, so an agent
can't move an account off its proxy.

#### One machine for each account

The master has **Settings › Cloud › Subscription Machines**:

- **Shared**, the default: accounts without a proxy run on one machine.
- **One per Account**: each account signs in on a machine of its own.

Choosing one says what it doesn't do, in a toast: *New sign-ins get a machine
of their own. Accounts already signed in stay where they are until they sign
in again.*

### What the guarantee covers

A machine behind a proxy has one way out, and the kernel enforces it. The
machine's network namespace holds one virtual link, to a second namespace
that has no link to the host. The only other device there is the TUN device
that [sing-box](https://sing-box.sagernet.org/) holds open.

```text
 host namespace                 egress namespace 3         the account's machine
 ┌────────────────────┐         ┌──────────────────┐       ┌──────────────────┐
 │ eth0               │         │ TUN   jusht3     │       │ jushp3           │
 │  ▲                 │  opens  │  ▲  default route│ veth  │  default route   │
 │  └─ sing-box ──────┼────────►│  └── jushh3 ◄────┼───────┤  via jushh3      │
 │     its sockets    │ the TUN │ nftables: only   │       │ gVisor or proot  │
 └────────────────────┘         │ jushh3 → jusht3  │       └──────────────────┘
                                └──────────────────┘
```

A packet leaves the egress namespace through the TUN device or not at all. No
address, route or rule in either namespace names the host, so there is
nothing to misconfigure into a direct connection.

| What happens | What the account has |
| --- | --- |
| The proxy is unreachable, or refuses the user and password | No network. The request fails with what the CLI reports |
| The proxy drops midway | The open connections end. New ones fail until it's back |
| The proxy carries no UDP | UDP fails, and a program that can use TCP instead does |
| sing-box refuses the configuration, or doesn't start in 10 seconds | The machine doesn't start. The conversation says *Tokyo couldn't start:* and sing-box's reason |
| sing-box dies | The TUN device goes with it. The manager stops the machine and reports its death; the next request starts both |
| The manager restarts for an upgrade | The machine stops first, saved, and starts behind its proxy at its next request |
| The server can't run proxies: no root, no TUN device, no nftables, no sing-box | No account takes a proxy anew, an account that has one doesn't start its machine, and Settings › Proxies says why |
| A program ignores proxy settings, opens raw sockets or asks another DNS server | Its packets reach the TUN device like any others |
| A program asks for an address on a private network | Refused in the egress namespace, as for the Subscriptions machine today |
| A program sends ICMP, such as a ping | Refused in the egress namespace. Only TCP and UDP reach the proxy |
| A Simple Isolation machine would run as root | It doesn't start. Root could enter the host's network namespace; a user of its own can't |
| A message from the backend doesn't say which network a machine gets | The manager refuses the message |

The guarantee doesn't cover these, and the documentation says so:

- **The authorization page.** It opens in the user's own browser, on the
  user's own connection.
- **Commands the agent runs.** They run on the Cloud or the device of the
  conversation, not on the account's machine.
- **The proxy's own name.** A proxy given as `proxy.example.com` is looked up
  with the server's resolver, since nothing can go through it before that.
- **The backend's own requests.** For these two vendors it makes one, the
  lookup of the CLI's newest version, which names no account. ChatGPT and
  Grok requests are the backend's and keep the Connect Through they have.
- **A program that breaks out of Simple Isolation as root.** Simple Isolation
  confines files, not a hostile program. Its processes run as an ordinary
  user, which can't enter another network namespace, so leaving needs a
  kernel flaw as well.

### The design to build from

#### What is stored

```sql
CREATE TABLE proxies (
  id         TEXT PRIMARY KEY,
  name       TEXT NOT NULL UNIQUE COLLATE NOCASE,
  -- The sealed draft: every field the page has saved, complete or not.
  config     BLOB NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;

-- devices.machine gains 'account', which alone may have a proxy, and the
-- index that keeps one machine of each kind for a user leaves it out:
  proxy_id TEXT REFERENCES proxies (id)
    CHECK (proxy_id IS NULL OR machine = 'account')
CREATE UNIQUE INDEX devices_one_machine ON devices (user_id, machine)
  WHERE kind = 'managed' AND machine IS NOT 'account';

-- provider_credentials gains the account's own machine; none for one on the
-- Subscriptions machine, and for one whose secret the server keeps:
  machine_id TEXT REFERENCES devices (id)
CREATE UNIQUE INDEX provider_credentials_machine
  ON provider_credentials (machine_id) WHERE machine_id IS NOT NULL;

-- server_settings gains the master's choice:
  subscription_machines TEXT NOT NULL DEFAULT 'shared'
    CHECK (subscription_machines IN ('shared', 'per_account'))
```

The proxy belongs to the machine, not to the account: a machine's network is
fixed before it starts (rule 3), and the sign-in that makes the machine knows
its proxy before any account exists. An account's proxy is its machine's. The
CHECK is rule 2, and the plain foreign key keeps a proxy that a machine uses
from being removed, so no deletion turns a machine direct. An account machine's
device record belongs to the owner of the account's entry.

A proxy is complete when its draft has every field its type needs and the
draft passes the same checks the manager makes. Only a complete proxy is
offered to accounts and reaches the manager.

#### Where an account runs

One function reads the record, and everything that starts, holds, probes,
installs on or removes an account's work asks it:

```rust
/// The machine an account's processes run on.
pub(crate) enum MachineOf {
    /// The Subscriptions machine, which the master's shard holds.
    Shared,
    /// A machine of the account's own, which its owner's shard holds.
    Own { owner: UserId, device: DeviceId },
}
```

- `SubscriptionsMachine` (`conversation/subscription_cli.rs` in
  `crates/backend-user-shard`) keeps its name and reaches every account's
  machine. Its crossing goes to the shard of the place's owner instead of
  always the master's. A user's work with another user's entry still crosses,
  as before.
- `CrossPlacement` reads the account's place at every start, so no process of
  an account starts on a machine the account moved from. `AccountMachine::run`
  takes a `MachineTarget`: an account, or a sign-in with its owner and proxy.
  `Placement` gains only `sign_in_machine()`, the machine a sign-in made, with
  its hold.
- `Cloud` in `crates/backend-cloud/src/machine.rs` holds its account machines
  by device id beside its two fixed slots.

State that assumes one machine is kept for each machine instead:

| State | Keyed before by | Keyed by |
| --- | --- | --- |
| `IdleProcesses`, sized by the machine's memory | nothing | the machine |
| `SubscriptionCli::run_dir` | nothing | the machine |
| `SubscriptionCli::upgrading` | the CLI and its version | the machine too |
| The account gates | the account | the machine too |

Two stay as they were:

- Claude Code's `MachineState` holds each account's feature-flag refresh, which
  is the account's wherever it runs, and the MCP protocol version the CLI asks
  for, which a CLI of another version corrects with one handshake.
- `CliInstalls`, which Settings shows for an entry. **Install Again** installs
  where the entry's active account runs; every other start installs what its
  machine lacks, as before.

`DeviceRecord::is_device_of` says that every managed machine but the
Subscriptions machine is one of the user's devices. It becomes a list of what
is: paired devices and the Cloud. Otherwise an account machine, which holds a
sign-in, would appear among the user's devices and their files would be open
to the user's conversations.

#### A sign-in

The vendor says which account signed in only once the sign-in has finished,
so a sign-in can't start on the account's machine. It makes one:

```text
 start     device record 'account' with the chosen proxy, held by the sign-in
 sign in   the CLI's own login, as today
 publish   ── one transaction ──────────────────────────────
           the account: new, or the one with this identity
           its machine_id: this machine
           ─────────────────────────────────────────────────
 after     the hold ends; the machine the account had before is garbage
```

A new sign-in uses the Subscriptions machine only when the setting is Shared
and the choice is Server, and then nothing changes from today.

The sign-in's hold is a shared reference that travels with the new account,
through a new entry's staged accounts too, and ends once the account's record
names the machine. The machine's id goes into the set of machines being signed
in on before its record exists, so no removal pass takes it in between. Only a
sign-in writes `machine_id`; every other change of an account leaves it.

```rust
/// How an account connects, as a sign-in and an account's change name it.
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Through {
    Server,
    Proxy { id: ProxyId },
}
```

`SubscriptionLogin` and `AccountLogin` take `through: Option<Through>`. Sign
In Again sends the account's own choice. A request without one, as an older
page sends, means Server on a server without proxies and is refused on one
with them.

#### Removal

**An account machine that no account names and no running sign-in holds is
garbage.** That one rule covers a removed account, a deleted provider, a
repeated sign-in, a cancelled one and a crash at any step. The owner's shard
applies it after each of these and when it starts:

1. It has the manager remove the machine, with its storage on either runtime.
2. It deletes the device record. A manager that is away leaves the record,
   which the next pass finds.

One pass runs at a time on a shard. Before it removes a machine it checks again
that no sign-in holds it and no account names it: a sign-in lets its machine go
only after the account's record names it, so one that ended since the list was
read shows there.

So for an account with its own machine, removal stops the account's processes
through its gate, deletes the account's record and then the machine, and
succeeds while the manager is away. Today's order, directory first, stays for
the shared machine. There the rule holds for directories: each time the
Subscriptions machine's runner connects anew, the master's shard deletes each
account directory that no account on the shared machine names, such as that of
an account that has since signed in on a machine of its own. An account the
shard has started or changed since the backend started keeps its directory,
since one adopted a moment ago may not be recorded yet; the next start of the
backend cleans it.

Two faults in the shared machine's removal, read from the code and not
reproduced, are fixed before any of this, since the rule relies on it:

- Deleting a provider deletes its records alone
  (`provider_settings.rs`, `delete_provider`), so its accounts' directories,
  with their sign-ins, stay on the machine. Deleting it deletes the records
  first, in one transaction, and then each account's directory. A directory
  that fails to go stays without an account, and the rule above deletes it:
  deleting the directories first could fail midway and leave accounts whose
  records stay without their sign-ins.
- An account's id is derived from its vendor identity alone
  (`credential_id_for`), so one vendor account in two users' entries has one
  directory, and either user's removal signs the other out. The directory
  goes with the last account that names it.

#### The manager

`crates/machine-manager-protocol` goes to version 10:

```rust
pub enum SandboxMachine { Cloud, Subscriptions, Account }

pub struct WakeParams {
    // device_id, capacity, boot, machine as today
    /// How the machine reaches the network. Required: a message that leaves
    /// it out is malformed, so no mistake reads as a direct connection.
    pub network: MachineNetwork,
}

pub enum MachineNetwork {
    /// The network the machine's isolation gives it today.
    Direct,
    /// Only through this proxy. Refused for a machine that isn't an account's.
    Proxy(ProxyConfig),
}

pub enum ProxyConfig {
    Socks5 { server: String, port: NonZeroU16, user: Option<String>, password: Option<Secret> },
    SingBox { outbound: Outbound },
}

/// Ends the device's machine and deletes its storage on either runtime; a
/// device that has none is no error.
pub struct RemoveParams { pub device_id: String }

/// Connects through a proxy in an egress namespace of its own, with no
/// machine, and answers the address it came out at.
pub struct TestProxyParams { pub proxy: ProxyConfig }
```

`Hello` also says whether the manager runs proxies or why not. It is the
manager's answer and not an isolation's: both isolations need the same root,
TUN device and nftables.

The network module builds the egress for both runtimes. A start does these in
order, and a failure undoes them in reverse:

1. Create the egress namespace: forwarding on, IPv6 off, and an nftables table
   that forwards only from the veth to the TUN device and denies the private
   ranges the host's table denies (`network/ruleset.rs`), except the DNS
   address below on port 53.
2. Start sing-box, its configuration on standard input, and wait for the TUN
   device. Add the default route through it.
3. Create the machine's namespace and the veth pair, whose host end goes into
   the egress namespace. This is `attach` with one step changed.
4. Start the machine in its namespace.

The gVisor sandbox needs nothing more. A Simple Isolation machine behind a
proxy differs from one on the host's network in four ways:

- **The namespace.** proot starts from a thread that is already in the
  machine's namespace (`linux/thread_ns.rs`). Rust's `Command` changes the
  user before `pre_exec` runs, when it's too late to enter one.
- **The backend's socket.** An abstract socket belongs to its network
  namespace, so the runner uses the socket file, bound at
  `/run/jush-backend` as under gVisor. The machine's user can't delete it.
- **The host's `/run`.** The thread also takes a mount namespace of its own
  with `/run` covered, so a program that gets past proot finds no host daemon
  that would open connections for it.
- **DNS.** `/etc/resolv.conf` isn't a copy of the host's. Like a gVisor
  machine's behind a proxy, it names `172.18.0.2`, the far end of the TUN
  device, where sing-box answers.

An account machine without a proxy starts as the Subscriptions machine does
today on either runtime.

#### sing-box's configuration

Jush writes all of it but the outbound, to which it adds the tag and the
resolver of the proxy's own name:

```json
{
  "log": { "level": "warn", "timestamp": false },
  "dns": {
    "servers": [
      { "type": "tcp", "tag": "unused", "server": "1.1.1.1", "detour": "proxy" },
      { "type": "fakeip", "tag": "names", "inet4_range": "198.18.0.0/15" },
      { "type": "local", "tag": "host" }
    ],
    "rules": [
      { "query_type": ["A"], "server": "names" },
      { "action": "predefined", "rcode": "NOERROR" }
    ]
  },
  "inbounds": [{
    "type": "tun",
    "tag": "machine",
    "interface_name": "jusht3",
    "netns": "/run/jush-machine-manager/netns/jush-egress-3",
    "address": ["172.18.0.1/30"],
    "mtu": 1500,
    "auto_route": false,
    "stack": "gvisor"
  }],
  "outbounds": [{
    "type": "socks", "tag": "proxy", "server": "192.0.2.10", "server_port": 1080,
    "domain_resolver": "host"
  }],
  "route": { "rules": [{ "port": 53, "action": "hijack-dns" }], "final": "proxy" }
}
```

- **sing-box's own network stack** takes the device's connections. The
  kernel's would need a listener in the egress namespace, where nothing of
  the host's is.
- **Only TCP and UDP reach the device.** The egress namespace's table rejects
  every other protocol: sing-box could answer a ping only from the server's
  own address.
- **Names are resolved at the proxy.** A name gets a stand-in address, and the
  connection to it carries the name to the proxy. No resolver has to be
  chosen, none learns the names, and the vendor's answer fits the place the
  traffic comes out. sing-box refuses a FakeIP server as the default, so the
  list starts with one that the last rule keeps from ever being asked; if it
  were, it would ask through the proxy.
- **The outbound is checked against a list of what it may hold**, by type:
  `socks`, `http`, `shadowsocks`, `vmess`, `vless`, `trojan`, `hysteria`,
  `hysteria2`, `tuic` and `anytls`. An unknown field refuses the save and is
  named. That keeps out `direct`, the fields that choose another path
  (`detour`, `bind_interface`, `routing_mark`, `netns`), and every field that
  names a file, which sing-box would read on the host.
- **The server may be private.** `192.168.1.20` or `127.0.0.1` is a proxy on
  the administrator's own network or server. This is why only administrators
  add proxies: anyone who could would reach that network from the server.
- **Secrets** have a type whose `Debug` shows nothing, as a provider's
  credentials do. They reach the manager in `Wake`, like the device token, and
  are written to disk only sealed, in the database.

sing-box is pinned by version and digest and downloaded when the first proxy
is added, as gVisor is when it's first chosen (0268). It's under the
[GNU GPL 3.0 or later](https://github.com/SagerNet/sing-box), and a download
from its own releases leaves the server release without another program to
distribute with its source. A release of Jush that pins no digest for the
server's architecture downloads nothing, and no machine behind a proxy
starts there.

sing-box runs as root with only the two capabilities it needs,
`CAP_NET_ADMIN` and `CAP_SYS_ADMIN`, left in its bounding set, none to pass
on and no way to gain more, with an empty environment, and it ends with the
manager. A user of its own would have to exist on every server first; the
outbound already names no file for it to read.

#### Upgrades and restarts

- **A machine behind a proxy stops with the manager**, saved, and starts at
  its next request. sing-box ends with the manager that started it, and
  under Simple Isolation the namespaces' files end with the manager's mount
  namespace, so the next manager has nothing to take over.
- **The manager's left record** gains `accounts`: the account machines on
  gVisor without a proxy, which the next manager takes over as it does a
  Cloud. An earlier manager ignores the field and ends them, as it does after
  a crash. One on Simple Isolation is in `simple` as today.
- **A backend that starts takes over an account machine it finds running,
  but gives it no work**: the machine stops before its next request starts
  it again, or when it's idle. Which proxy it started behind is known only to
  the backend that booted it, and may have changed while no backend ran.
- **Existing accounts** have no machine of their own: they're on the
  Subscriptions machine and connect from the server, as they do now.

#### Capacity and cost

| Limit | Value | Why |
| --- | --- | --- |
| Account machines that run at once | 16, apart from the Clouds' 16 | A user's accounts must not keep another user's Cloud from starting. When all are taken, a start fails and says so. It stops no other account's machine, whose work it can't see. After a failed save, or a failed boot whose stop failed too, an account machine keeps its place and its original start time until the manager says it stopped |
| Memory | 1024 MiB, `JUSH_MANAGED_ACCOUNT_MEM_MIB` | An idle Claude Code process takes about 100 MB (`idle.rs`), so this holds the runner and several |
| Idle window | 10 minutes, not 60 | An idle CLI process closes after 5 minutes. After that the machine holds nothing a start would reuse |

The numbers are proposals until a server measures them. What the mode costs
is known in kind:

- A request after the idle window waits for a machine to start.
- The first sign-in of each account downloads the CLI, through its proxy.
- On Simple Isolation each account takes its own copy of the base, about
  300 MB (0268). Under gVisor the base is shared.
- Each running machine behind a proxy has one sing-box.

Smart rotation reads the usage of every account whose reading is older than
five minutes before it chooses (`provider-registry/src/registry.rs`,
`candidates`), which would start every account's machine for one message. A
routine reading therefore never starts a stopped machine of an account's own:
`QuotaSource::probe` learns who asks, and a routine reading asks the machine
first whether it takes routine work. Its process then holds the machine only if
it runs, checked and held in one step, so a stop in between never lets the
reading start it again. One that is stopped reads nothing and
leaves the account's wait as it was. The account keeps its last reading, as it
does today when a reading fails, until a request or the user's Refresh reads
it. The Subscriptions machine starts for a reading, as before.

### Work packages

Each is one commit that works on its own:

1. **Removal leaves nothing behind**: the two faults above.
2. **An account's record says where it runs**: `AccountPlace`, the state keyed
   by machine, the device list. Everything still runs on the shared machine.
3. **One machine per account**: the setting, the sign-in on a new machine,
   `Remove`, the garbage rule, the limits, the routine readings.
4. **Proxies under gVisor**: Settings › Proxies, Connect Through, sing-box,
   the egress namespace, `TestProxy`.
5. **Proxies under Simple Isolation**: its four differences.

The fourth and fifth are done when, on a server with two accounts on two
proxies, a capture on the host shows no packet to anywhere but the two
proxies from sign-in to reply; stopping one proxy stops that account alone;
and killing sing-box during a reply shows no direct packet. The fifth runs
the same checks with a program started outside proot as the machine's user.

## Spike

The network was built on Linux 6.6 with real namespaces, a veth pair and an
nftables table like the one above. sing-box wasn't installed, so a small
program held the TUN device in its place, with its own sockets in the host's
namespace. It recorded each packet and answered UDP. The programs under test
had no proxy setting.

| Question | Result |
| --- | --- |
| Does a machine have a network before the TUN device exists? | No: *Network is unreachable* |
| Does everything reach the TUN device? | Yes. TCP and UDP, DNS to an outside server included, as root and as an ordinary user |
| What happens when the program holding the TUN device is killed? | The device and the default route are gone at once, and nothing connects. A capture on the host saw no packet to the test's addresses, and saw a control packet sent from the host |
| Does each program learn at once? | Not always. The kernel limits how often it answers *unreachable*, so some attempts ran to their own timeout. This is why the manager stops the machine |
| Are private addresses and the egress's own address refused? | Yes, with *No route to host* |
| Can a program leave as the machine's user? | No. Entering the host's namespace and changing the route are refused, and a namespace it makes itself has no network |
| Does the abstract socket cross the namespace? | No, *Connection refused*. The socket file does, and the user couldn't delete it |
| Does a gVisor sandbox run on this network? | Yes, with the same results before and after the kill. It ran with the `ptrace` platform, since this computer's WSL keeps `systrap` from starting |
| Are two egresses with the same addresses apart? | Yes. Killing one left the other answering |

Not tested, and the first things the fourth work package settles:

- sing-box itself: that it makes the TUN device in the egress namespace with
  only its two capabilities, that it answers DNS at the device's far
  end, that a FakeIP name reaches a SOCKS5 proxy as a name, its memory and its
  start time. The configuration's fields
  were read in its documentation, and `-c stdin` and the FakeIP default in its
  source.
- A whole TCP connection through the TUN device, and both CLIs behind a proxy.
- proot in the namespace, which the computer didn't have.
- How long an account machine takes to start, and its memory.

## Prior art

- **WireGuard** describes this arrangement:
  [a container whose only interface is the tunnel](https://www.wireguard.com/netns/),
  while the tunnel's socket stays in the namespace it was made in. Jush does
  the same with a TUN device, which carries any proxy protocol.
- **claude-relay-service** keeps
  [a proxy with each Claude account](https://github.com/Wei-Shaw/claude-relay-service/blob/main/src/services/account/claudeAccountService.js)
  and refreshes the account's token through it. When the proxy's settings are
  incomplete or unreadable,
  [its helper](https://github.com/Wei-Shaw/claude-relay-service/blob/main/src/utils/proxyHelper.js)
  logs a warning and returns none, and the refresh then goes out without one.
- **CLIProxyAPI** takes a proxy for each credential before the server's own.
  When one can't be used,
  [it logs that and falls back](https://github.com/router-for-me/CLIProxyAPI/blob/main/internal/runtime/executor/helps/proxy_helpers.go)
  to its other transports. Both projects make the requests themselves, so a
  proxy is an HTTP client's option. Jush departs in both respects: the CLI
  makes the requests, so the machine's network carries the choice, and there
  is no path to fall back to.
- **Docker Sandboxes** sends
  [all outbound TCP of a sandbox through a proxy on the host](https://docs.docker.com/ai/sandboxes/architecture/),
  whether or not the program is set up for it. Only HTTP and HTTPS can go on
  to an upstream proxy there, which is too little here.
- **Tailscale**'s [exit nodes](https://tailscale.com/kb/1103/exit-nodes) are
  the precedent for who does what: an administrator approves a way out, and
  each device chooses one by name.

## Alternatives

- **A proxy setting the CLIs read**, such as `HTTPS_PROXY`. A program that
  doesn't read it connects directly, DNS asks the host's resolver, and SOCKS5
  isn't supported.
- **Policy routing by the processes' user on the host.** The rules must catch
  every path, and one they miss, such as a resolver on loopback, goes direct.
  gVisor's packets don't carry the user.
- **The TUN device in the machine's own namespace, without the second one.**
  It saves a namespace under proot, but gVisor takes over an Ethernet-like
  link, so the two isolations would need two designs.
- **All of Jush behind one proxy.** Accounts couldn't differ, and Clouds would
  lose their own network.
- **One machine for each entry.** An entry's accounts would share one proxy,
  which is what Alex can't use.
- **A proxy for each entry, as Connect Through is elsewhere.** 0269 gives an
  entry one choice because its accounts are one service. Here the accounts'
  separation is the purpose.
- **Copying a sign-in to the account's new machine.** The sign-in would have
  been made on the old network, its token could be refreshed on both machines
  during the copy, and the backend would carry it. Signing in again avoids
  all three.
- **Restarting sing-box under a running machine.** Its open connections are
  lost either way, the manager would have to keep the secret, and the machine
  would have a state in which it runs without a network.
- **A Cloud for each account.** A Cloud is the user's own computer, where the
  agent's commands run. They could read the sign-in.

## Open questions

Each has the answer this record assumes:

1. **Is "one subscription" one signed-in account?** Assumed yes: two accounts
   of one provider can have two proxies.
2. **May an account connect from the server while others use proxies?**
   Assumed yes, but only when someone chooses Server. The stricter choice is a
   setting that requires a proxy for every account.
3. **Do only administrators add proxies?** Assumed yes, for the reason above.
   Users see the names and choose.
4. **Is sing-box downloaded or part of the release?** Assumed downloaded. A
   server without access to GitHub would need it in the release.
5. **Is WireGuard needed at first?** Assumed no. It carries addresses, not
   names, so it would need a resolver behind the tunnel and a second form of
   the configuration above.
6. **Which service tells Test the address?** Undecided. It learns the proxy's
   address and nothing of the account.
7. **Do ChatGPT and Grok get the same proxies?** Assumed not now. The backend
   makes their requests, so a SOCKS5 proxy could join their Connect Through
   later, without the guarantee for a whole machine.
