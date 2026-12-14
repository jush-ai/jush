//! A machine behind a proxy (`crates/machine-manager-protocol/src/proxy.rs`):
//! its one way out is an egress namespace of its own, whose only other device
//! is a TUN device that sing-box holds from the host's namespace and carries
//! to the proxy. gVisor and Simple Isolation share it.
//!
//! ```text
//! host namespace       egress namespace jush-egress-3        machine namespace jush-3
//!   sing-box ── TUN ─► jusht3 172.18.0.1/30 ◄── jushh3 ◄─ veth ─ jushp3
//!   its sockets        default route via jusht3              default route via jushh3
//! ```
//!
//! A packet leaves the egress namespace through the TUN device or not at
//! all: no address, route or rule there names the host. When sing-box ends,
//! the device and the route go with it, nothing leaves, and the device's
//! worker stops the machine.
//!
//! A start does these in order, and a failure undoes them in reverse:
//!
//! 1. The egress namespace, with forwarding on, IPv6 off and its table
//!    ([`ruleset::egress`]).
//! 2. sing-box, its configuration on its standard input, and the default
//!    route through its device once the device is up.
//! 3. The machine's namespace and veth pair, whose host end goes into the
//!    egress namespace ([`Egress::attach`]).
//!
//! sing-box answers every `A` question at the device's far end with a
//! stand-in address and carries the name to the proxy with the connection to
//! it, so the names are resolved where the traffic comes out and no resolver
//! here learns them; every other question is answered empty. Only the
//! proxy's own name is looked up with the host's resolver.
//!
//! sing-box runs as root with only `CAP_NET_ADMIN` and `CAP_SYS_ADMIN`,
//! which make its device and enter the egress namespace, in its bounding set
//! and none to pass on, and it ends with the manager. What it writes goes to
//! the manager's log, without the proxy's secrets.

use std::{
    cell::RefCell,
    collections::VecDeque,
    io::{self, Read as _, Write as _},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    os::unix::process::CommandExt as _,
    path::{Path, PathBuf},
    process::Stdio,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::StreamExt as _;
use ipnet::Ipv4Net;
use jush_machine_manager_protocol::{ProxyConfig, ProxyTested};
use serde_json::{Map, Value, json};
use tokio::{process::Child, task::JoinHandle};
use tokio_util::{
    codec::{FramedRead, LinesCodec, LinesCodecError},
    sync::CancellationToken,
};

use super::{
    NetworkError, linux, netlink, netns,
    ruleset::{self, EGRESS_DNS, EGRESS_TUN, EGRESS_TUN_PREFIX},
    slots::{Exhausted, Slot, SlotPool},
};
use crate::{
    blocking,
    linux::thread_ns::{self, Namespace},
    tools::{Tool, Tools},
};

/// How long sing-box gets to make its device: it does so as it starts, in
/// well under a second, so ten leave room for a loaded server while a start
/// that hangs still fails with what sing-box said.
const DEVICE_WAIT: Duration = Duration::from_secs(10);

/// How often the egress namespace is asked for the device meanwhile.
const DEVICE_POLL: Duration = Duration::from_millis(50);

/// The lines of sing-box's error output an error that ends a start quotes:
/// its reason is in its last lines, and the message travels in one line of
/// the manager's socket.
const QUOTED_LINES: usize = 8;

/// The longest line of sing-box's error output the log takes; a longer one
/// is skipped. Its messages are a line of a few hundred bytes, and no line
/// may hold the manager's memory or the log without bound.
const LINE_BYTES: usize = 8 * 1024;

/// How long a test of a proxy may take: the page that asked waits for the
/// answer, and a proxy that needs longer for one small request is too slow
/// to use.
const TEST_DEADLINE: Duration = Duration::from_secs(15);

/// Where a test connects through the proxy: a page that answers in plain
/// HTTP with the address it saw, on an address no lookup is needed for. It
/// names `cloudflare.com`, whose trace page answers there; under its own
/// name, `1.1.1.1` redirects plain HTTP to HTTPS.
const TEST_ADDRESS: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
const TEST_REQUEST: &[u8] =
    b"GET /cdn-cgi/trace HTTP/1.1\r\nHost: cloudflare.com\r\nUser-Agent: jush\r\nConnection: close\r\n\r\n";

/// The trace page is under a kilobyte; an answer larger than this is no
/// trace page.
const TEST_LARGEST: u64 = 64 * 1024;

/// Every capability Linux numbers, so that each one but the two sing-box
/// needs leaves its bounding set; a kernel refuses the numbers it lacks.
const CAPABILITIES: u32 = 64;

#[derive(Debug, thiserror::Error)]
pub enum EgressError {
    #[error("This server can't run machines behind a proxy: {0}")]
    Unavailable(String),
    #[error("sing-box couldn't start: {0}")]
    Start(String),
    #[error("The proxy test failed: {0}")]
    Test(String),
    #[error(transparent)]
    Network(#[from] NetworkError),
    #[error(transparent)]
    Slots(#[from] Exhausted),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// What runs machines behind proxies: one fetch of sing-box at a time.
pub struct Proxies {
    nft: PathBuf,
    pool: Ipv4Net,
    fetching: jush_shared_gates::SerialGate,
}

impl Proxies {
    pub fn new(tools: &Tools, pool: Ipv4Net) -> Self {
        Self {
            nft: tools.path(Tool::Nft).to_owned(),
            pool,
            fetching: jush_shared_gates::SerialGate::new(),
        }
    }

    /// sing-box's program, fetched on first need.
    async fn program(&self) -> Result<PathBuf, EgressError> {
        let _one = self.fetching.acquire().await;
        crate::singbox_release::fetch(&CancellationToken::new())
            .await
            .map_err(|error| EgressError::Start(error.to_string()))
    }
}

/// Why this manager can't run machines behind proxies, as far as a check
/// that changes nothing tells; none when it can. It needs root, sing-box or
/// a digest to download it with, a mount namespace of its own for the
/// namespaces' files, the TUN device, and nftables that takes an egress
/// table.
pub async fn check(tools: &Tools, pool: Ipv4Net) -> Result<(), String> {
    if !rustix::process::geteuid().is_root() {
        return Err("the machine manager doesn't run as root".into());
    }
    let release = crate::singbox_release::SingBoxRelease::pinned();
    if release.archive_sha512().is_empty() && !release.program().exists() {
        return Err(format!(
            "sing-box {} isn't at {}, and this release of Jush pins no digest to download it with",
            release.version,
            release.program().display()
        ));
    }
    blocking::run(crate::preflight::require_private_namespace)
        .await
        .map_err(|_| "the machine manager doesn't run in a mount namespace of its own (systemd PrivateMounts=yes)".to_owned())?;
    let tun = Ipv4Net::new(EGRESS_TUN, EGRESS_TUN_PREFIX).expect("a valid prefix length");
    if pool.contains(&tun.network()) || tun.contains(&pool.network()) {
        return Err(format!("JUSH_MANAGED_SUBNET overlaps {tun}, which a machine behind a proxy uses for DNS"));
    }
    let nft = tools.path(Tool::Nft).to_owned();
    if nft.as_os_str().is_empty() {
        return Err("nftables (nft) isn't installed".into());
    }
    blocking::run(move |_| -> Result<(), String> {
        match fs_err::OpenOptions::new().read(true).write(true).open("/dev/net/tun") {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err("the server has no TUN device (/dev/net/tun)".into()),
            Err(error) => return Err(format!("the TUN device can't be opened: {error}")),
        }
        let table = ruleset::egress(&Slot::at(pool, 0), pool);
        linux::check_version(&nft)
            .and_then(|()| linux::check_ruleset(&nft, &table))
            .map_err(|error| format!("nftables can't apply the egress table: {error}"))
    })
    .await
}

/// sing-box as it runs: its process and what it last wrote.
struct SingBox {
    child: Child,
    said: Rc<RefCell<VecDeque<String>>>,
    reader: Option<JoinHandle<()>>,
}

impl SingBox {
    /// What sing-box last wrote, or how it exited when it wrote nothing.
    async fn reason(&mut self, otherwise: String) -> String {
        if let Some(reader) = self.reader.take() {
            // The reader ends when sing-box's output closes, as it does when
            // sing-box exits.
            let _ = reader.await;
        }
        let said = self.said.borrow();
        match said.is_empty() {
            true => otherwise,
            false => said.iter().cloned().collect::<Vec<_>>().join("; "),
        }
    }

    async fn end(&mut self) {
        // One that exited needs no signal; how it ends doesn't matter.
        let _ = self.child.kill().await;
        if let Some(reader) = self.reader.take() {
            let _ = reader.await;
        }
    }
}

/// One machine's egress: its namespace and its sing-box.
pub struct Egress {
    slot: Slot,
    sing_box: Option<SingBox>,
    /// sing-box has ended and [`Egress::exited`] said so.
    ended: bool,
}

impl Egress {
    /// Builds `slot`'s egress through `proxy`: the namespace and its table,
    /// then sing-box and the route through its device. A failure removes what
    /// was made.
    pub async fn start(proxies: &Proxies, slot: &Slot, proxy: &ProxyConfig) -> Result<Self, EgressError> {
        proxy.check().map_err(|error| EgressError::Start(error.to_string()))?;
        let program = proxies.program().await?;
        let mut egress = Self {
            slot: slot.clone(),
            sing_box: None,
            ended: false,
        };
        let started = egress.build(proxies, &program, proxy).await;
        if let Err(error) = started {
            if let Err(cleanup) = egress.close().await {
                tracing::warn!(event = "egress.cleanup_failed", slot = slot.index, error = %crate::server::chain(&cleanup), "what a failed start of a proxy's egress made could not all be removed");
            }
            return Err(error);
        }
        tracing::info!(event = "egress.started", slot = slot.index, proxy = %proxy.server(), "a machine's egress through its proxy started");
        Ok(egress)
    }

    async fn build(&mut self, proxies: &Proxies, program: &Path, proxy: &ProxyConfig) -> Result<(), EgressError> {
        let name = self.slot.egress_namespace();
        // One that a crashed manager left is replaced.
        blocking::run({
            let name = name.clone();
            move |off| netns::remove(off, &name)
        })
        .await?;
        netns::create(&name).await?;
        let file = self.namespace_file();
        let (nft, table) = (proxies.nft.clone(), ruleset::egress(&self.slot, proxies.pool));
        let ipv6 = blocking::run(|_| linux::ipv6()).await?;
        thread_ns::run(Namespace::Network(file.clone()), move |_| {
            fs_err::write("/proc/sys/net/ipv4/ip_forward", "1")?;
            if ipv6 {
                // The veth's host end, which moves in later, takes `default`.
                linux::disable_ipv6("all")?;
                linux::disable_ipv6("default")?;
            }
            linux::apply(&nft, &table).map_err(io::Error::other)
        })
        .await?;
        let configuration = configuration(&self.slot, &file, proxy);
        let mut sing_box = spawn(program, &configuration, secrets(proxy), self.slot.index)?;
        let stop = Arc::new(AtomicBool::new(false));
        let tun = self.slot.tun_interface();
        let routed = thread_ns::run(Namespace::Network(file), {
            let stop = stop.clone();
            move |_| route_when_up(&tun, &stop)
        });
        let outcome = tokio::select! {
            routed = routed => match routed {
                Ok(true) => Ok(()),
                Ok(false) => Err(format!("it made no device within {} s", DEVICE_WAIT.as_secs())),
                Err(error) => Err(format!("its device could not be routed: {error}")),
            },
            exited = sing_box.child.wait() => Err(match exited {
                Ok(status) => format!("it exited {status}"),
                Err(error) => format!("it could not be waited for: {error}"),
            }),
        };
        stop.store(true, Ordering::Relaxed);
        match outcome {
            Ok(()) => {
                self.sing_box = Some(sing_box);
                Ok(())
            }
            Err(otherwise) => {
                let _ = sing_box.child.start_kill();
                let reason = sing_box.reason(otherwise).await;
                sing_box.end().await;
                Err(EgressError::Start(reason))
            }
        }
    }

    /// The file that holds the egress namespace.
    pub fn namespace_file(&self) -> PathBuf {
        netns::path(&self.slot.egress_namespace())
    }

    /// Creates the machine's namespace and veth pair on the egress's slot,
    /// with the pair's host end in the egress namespace.
    pub async fn attach(&self) -> Result<(), NetworkError> {
        linux::pair(&self.slot, Some(&self.namespace_file())).await
    }

    /// The file that holds the machine's namespace, once attached.
    pub fn machine_namespace_file(&self) -> PathBuf {
        netns::path(&self.slot.namespace())
    }

    /// Waits until sing-box ends, which says why; once it has, and while
    /// none runs, forever. Dropping the wait loses nothing.
    pub async fn exited(&mut self) -> io::Result<()> {
        let Some(sing_box) = self.sing_box.as_mut().filter(|_| !self.ended) else {
            return std::future::pending().await;
        };
        let status = sing_box.child.wait().await;
        let otherwise = match status {
            Ok(status) => format!("it exited {status}"),
            Err(error) => format!("it could not be waited for: {error}"),
        };
        let reason = sing_box.reason(otherwise).await;
        // Only once nothing awaits any more: a wait dropped before this finds
        // the exit again.
        self.ended = true;
        Err(io::Error::other(format!("sing-box, which carries the machine to its proxy, ended: {reason}")))
    }

    /// Ends sing-box and removes the egress namespace, with what it holds:
    /// the TUN device and the veth pair's host end. Each step tolerates what
    /// is gone, so a failure is retried by the next close.
    pub async fn close(&mut self) -> Result<(), EgressError> {
        if let Some(mut sing_box) = self.sing_box.take() {
            sing_box.end().await;
        }
        let name = self.slot.egress_namespace();
        blocking::run(move |off| netns::remove(off, &name)).await?;
        Ok(())
    }
}

/// Removes what a manager that stopped left of `slot`'s egress: its
/// namespace, whose sing-box ended with that manager.
pub async fn clear(slot: &Slot) -> Result<(), NetworkError> {
    let name = slot.egress_namespace();
    blocking::run(move |off| netns::remove(off, &name)).await?;
    Ok(())
}

/// Connects through `proxy` from an egress namespace of its own, with no
/// machine, fetches the trace page and answers the address the page saw.
/// Everything it made is removed.
pub async fn test(proxies: &Proxies, slots: &SlotPool, proxy: &ProxyConfig) -> Result<ProxyTested, EgressError> {
    let lease = slots.take()?;
    let mut egress = Egress::start(proxies, lease.slot(), proxy).await?;
    let fetched = tokio::time::timeout(
        TEST_DEADLINE,
        thread_ns::run(Namespace::Network(egress.namespace_file()), |_| Ok(trace(Instant::now() + TEST_DEADLINE))),
    )
    .await;
    let closed = egress.close().await;
    let tested = match fetched {
        Ok(Ok(Ok(tested))) => Ok(tested),
        Ok(Ok(Err(reason))) => Err(EgressError::Test(reason)),
        Ok(Err(error)) => Err(EgressError::Io(error)),
        Err(_) => Err(EgressError::Test(format!("no answer within {} s", TEST_DEADLINE.as_secs()))),
    };
    let tested = tested?;
    closed?;
    Ok(tested)
}

/// Fetches the trace page through the TUN device, from a thread inside the
/// egress namespace, by `deadline`.
fn trace(deadline: Instant) -> Result<ProxyTested, String> {
    let started = Instant::now();
    let remaining = || deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    let address = SocketAddr::from((TEST_ADDRESS, 80));
    let mut stream = TcpStream::connect_timeout(&address, remaining()).map_err(|error| format!("connecting through the proxy: {error}"))?;
    stream.set_write_timeout(Some(remaining())).map_err(|error| error.to_string())?;
    stream.write_all(TEST_REQUEST).map_err(|error| format!("sending through the proxy: {error}"))?;
    let mut answer = Vec::new();
    loop {
        stream.set_read_timeout(Some(remaining())).map_err(|error| error.to_string())?;
        let mut piece = [0_u8; 4096];
        match stream.read(&mut piece) {
            Ok(0) => break,
            Ok(read) => answer.extend_from_slice(&piece[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("reading through the proxy: {error}")),
        }
        if answer.len() as u64 > TEST_LARGEST {
            return Err("the answer is too large for the trace page".into());
        }
    }
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let text = String::from_utf8_lossy(&answer);
    let status = text.lines().next().unwrap_or_default();
    if status.split_whitespace().nth(1) != Some("200") {
        return Err(format!("the page answered {}", if status.is_empty() { "nothing" } else { status }));
    }
    let address = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("ip="))
        .ok_or("the page named no address")?;
    Ok(ProxyTested {
        address: address.trim().to_owned(),
        ms,
    })
}

/// Waits in the calling thread's namespace, the egress namespace, until
/// `tun` is up, then routes everything through it: whether it was up within
/// [`DEVICE_WAIT`], unless `stop` ends the wait first.
fn route_when_up(tun: &str, stop: &AtomicBool) -> io::Result<bool> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime
        .block_on(netlink::session(|handle| async move {
            let deadline = tokio::time::Instant::now() + DEVICE_WAIT;
            loop {
                if let Some(index) = netlink::up_index(&handle, tun).await? {
                    netlink::default_route_through(&handle, index).await?;
                    return Ok(true);
                }
                if stop.load(Ordering::Relaxed) || tokio::time::Instant::now() >= deadline {
                    return Ok(false);
                }
                tokio::time::sleep(DEVICE_POLL).await;
            }
        }))
        .map_err(io::Error::other)
}

/// Starts sing-box on `configuration`, which goes to its standard input:
/// secrets never reach its arguments. Its error output goes to the log with
/// each of `secrets` hidden.
fn spawn(program: &Path, configuration: &Value, secrets: Vec<String>, slot: u16) -> Result<SingBox, EgressError> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(["run", "-c", "stdin"])
        // sing-box reads switches of its own from the environment and needs
        // none of the manager's.
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: each call is one system call, which allocates nothing and
    // takes no lock, as a child between fork and exec requires.
    unsafe {
        command.as_std_mut().pre_exec(least_privilege);
    }
    let mut child = command.spawn().map_err(|error| EgressError::Start(format!("{}: {error}", program.display())))?;
    let mut stdin = child.stdin.take().expect("sing-box's input is piped");
    let bytes = serde_json::to_vec(configuration).expect("a configuration serializes");
    let stderr = child.stderr.take().expect("sing-box's error output is piped");
    let said = Rc::new(RefCell::new(VecDeque::new()));
    let reader = tokio::task::spawn_local({
        let said = said.clone();
        async move {
            let mut lines = FramedRead::new(stderr, LinesCodec::new_with_max_length(LINE_BYTES));
            while let Some(line) = lines.next().await {
                let line = match line {
                    Ok(line) => line,
                    Err(LinesCodecError::MaxLineLengthExceeded) => continue,
                    Err(LinesCodecError::Io(_)) => break,
                };
                let line = hide(&plain(&line), &secrets);
                if line.trim().is_empty() {
                    continue;
                }
                tracing::warn!(event = "sing_box.said", slot, line = %line, "sing-box wrote to its error output");
                let mut said = said.borrow_mut();
                if said.len() == QUOTED_LINES {
                    said.pop_front();
                }
                said.push_back(line);
            }
        }
    });
    tokio::task::spawn_local(async move {
        use tokio::io::AsyncWriteExt as _;
        // sing-box reads its input whole before it starts; one that exits
        // first says why on its error output.
        let _ = stdin.write_all(&bytes).await;
        drop(stdin);
    });
    Ok(SingBox {
        child,
        said,
        reader: Some(reader),
    })
}

/// Leaves sing-box `CAP_NET_ADMIN` and `CAP_SYS_ADMIN` alone in its bounding
/// set, none inheritable or ambient and no way to gain more, and ends it
/// with the manager, which runs it from its one loop thread.
fn least_privilege() -> io::Result<()> {
    use rustix::thread::{self, CapabilitySet};
    let kept = CapabilitySet::NET_ADMIN | CapabilitySet::SYS_ADMIN;
    for number in 0..CAPABILITIES {
        let capability = CapabilitySet::from_bits_retain(1_u64 << number);
        if kept.contains(capability) {
            continue;
        }
        match thread::remove_capability_from_bounding_set(capability) {
            Ok(()) | Err(rustix::io::Errno::INVAL) => {}
            Err(error) => return Err(error.into()),
        }
    }
    thread::clear_ambient_capability_set()?;
    let mut sets = thread::capabilities(None)?;
    sets.inheritable = CapabilitySet::empty();
    thread::set_capabilities(None, sets)?;
    thread::set_no_new_privs(true)?;
    rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))?;
    Ok(())
}

/// sing-box's whole configuration: the machine's device in the egress
/// namespace at `namespace`, the outbound `proxy` names, tagged `proxy`
/// with the host's resolver for its own name, and DNS answered with
/// stand-in addresses.
fn configuration(slot: &Slot, namespace: &Path, proxy: &ProxyConfig) -> Value {
    let mut outbound = match proxy {
        ProxyConfig::Socks5 { server, port, user, password } => {
            let mut outbound = Map::new();
            outbound.insert("type".into(), "socks".into());
            outbound.insert("server".into(), server.clone().into());
            outbound.insert("server_port".into(), port.get().into());
            outbound.insert("version".into(), "5".into());
            if let Some(user) = user {
                outbound.insert("username".into(), user.clone().into());
            }
            if let Some(password) = password {
                outbound.insert("password".into(), password.0.clone().into());
            }
            outbound
        }
        ProxyConfig::SingBox { outbound } => outbound.0.clone(),
    };
    outbound.insert("tag".into(), "proxy".into());
    outbound.insert("domain_resolver".into(), "host".into());
    json!({
        // Warnings and errors only: at `info` it writes a line for every
        // connection.
        "log": { "level": "warn", "timestamp": false },
        "dns": {
            "servers": [
                // sing-box refuses a FakeIP server as the first, the
                // default; the last rule keeps this one from being asked.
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
            "interface_name": slot.tun_interface(),
            "netns": namespace.display().to_string(),
            "address": [format!("{EGRESS_TUN}/{EGRESS_TUN_PREFIX}")],
            // The veth's.
            "mtu": 1500,
            "auto_route": false,
            // sing-box's own network stack: the kernel's would need a
            // listener in the egress namespace, which has nothing of the
            // host's.
            "stack": "gvisor"
        }],
        "outbounds": [Value::Object(outbound)],
        "route": {
            "rules": [{ "port": 53, "action": "hijack-dns" }],
            "final": "proxy"
        }
    })
}

/// The strings of `proxy` the log must not show: its passwords, keys and
/// header values.
fn secrets(proxy: &ProxyConfig) -> Vec<String> {
    const SECRET: [&str; 5] = ["password", "uuid", "auth", "auth_str", "obfs"];
    fn collect(value: &Value, secret: bool, found: &mut Vec<String>) {
        match value {
            Value::String(text) if secret && !text.is_empty() => found.push(text.clone()),
            Value::Object(object) => {
                for (key, value) in object {
                    collect(value, secret || SECRET.contains(&key.as_str()) || key == "headers", found);
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect(item, secret, found);
                }
            }
            _ => {}
        }
    }
    let mut found = Vec::new();
    match proxy {
        ProxyConfig::Socks5 { password, .. } => found.extend(password.iter().map(|password| password.0.clone()).filter(|password| !password.is_empty())),
        ProxyConfig::SingBox { outbound } => collect(&Value::Object(outbound.0.clone()), false, &mut found),
    }
    // A longer secret first, so a shorter one inside it leaves none of it.
    found.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    found
}

/// `line` with each of `secrets` hidden.
fn hide(line: &str, secrets: &[String]) -> String {
    secrets.iter().fold(line.to_owned(), |line, secret| line.replace(secret.as_str(), "[hidden]"))
}

/// `line` without the terminal's color sequences.
fn plain(line: &str) -> String {
    let mut plain = String::with_capacity(line.len());
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\u{1b}' && characters.peek() == Some(&'[') {
            characters.next();
            for next in characters.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        plain.push(character);
    }
    plain
}

/// The resolver file of a machine behind a proxy.
pub fn resolver() -> String {
    crate::sandbox::files::resolver(&[EGRESS_DNS])
}
