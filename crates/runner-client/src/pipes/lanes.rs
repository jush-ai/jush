//! A pipe's two session-bound ends. The shard owns one task per end. An
//! attach replaces a socket, never the task, its numbers, or the single
//! handoff between them. Only a sink receipt settles a forwarded pipe.
//!
//!   runner source -> Incoming -> Piece (one) -> Outgoing -> runner sink
//!                     ^                         ^
//!                     | new port                | new port
//!                     +------ original slot ----+

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::Arc;

use jush_runner_protocol::wire::{
    self, Attach, LaneControl, LanePort, LaneRole, PipeBuffers, PipeFrame, PipePath, PipeReceive,
    PipeRef, PipeReport, PipeSend, PipeSink, SinkResult,
};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{Core, End, Kind, Piece, Pipe, PipeRefusal, Pipes};
use crate::DeviceSession;

#[derive(Default)]
pub(super) struct Ends {
    source: Option<Registration>,
    sink: Option<Registration>,
    probes: Rc<RefCell<Bridge>>,
}

/// A connection-local shortcut for probes only. Both handles belong to
/// this pipe. A new attach fences the old handle immediately, and becomes
/// usable only after the new end has reconciled its position.
#[derive(Default)]
struct Bridge {
    source: Endpoint,
    sink: Endpoint,
}

#[derive(Default)]
struct Endpoint {
    attempt: u64,
    port: Option<wire::LaneProbes>,
}

struct Route {
    bridge: Rc<RefCell<Bridge>>,
    source: bool,
    attempt: u64,
}

impl Route {
    fn update(&self, port: Option<wire::LaneProbes>) {
        let mut bridge = self.bridge.borrow_mut();
        let side = if self.source { &mut bridge.source } else { &mut bridge.sink };
        if side.attempt == self.attempt { side.port = port; }
    }

    async fn relay(&self, mut port: wire::LaneProbes) -> io::Result<()> {
        self.update(Some(port.clone()));
        loop {
            let mut probe = port.next().await?;
            let bridge = self.bridge.borrow();
            let (Some(source), Some(sink)) = (&bridge.source.port, &bridge.sink.port) else { continue };
            if probe.source != bridge.source.attempt { continue; }
            if self.source {
                if probe.observation.is_some() || probe.sink != 0 || self.attempt != probe.source { continue; }
                probe.sink = bridge.sink.attempt;
                // Failure belongs to the other lane, not the one asking.
                let _ = sink.send(probe);
            } else if probe.observation.is_some() && probe.sink == bridge.sink.attempt && self.attempt == probe.sink {
                let _ = source.send(probe);
            }
        }
    }
}

impl Drop for Route {
    fn drop(&mut self) {
        self.update(None);
    }
}

struct Registration {
    session: u64,
    grant: CancellationToken,
    control: wire::Recovery,
    recovery: wire::Recovery,
    last: u64,
    connections: mpsc::UnboundedSender<Connection>,
}

struct Connection {
    route: Route,
    role: LaneRole,
    first: bool,
    disconnected: futures_util::future::LocalBoxFuture<'static, ()>,
    port: LanePort,
}

impl Pipes {
    pub(crate) fn pause_lanes(&self, device: &str, paused: bool) {
        let party = End::Device(device.to_owned());
        for slot in self.0.slots.borrow().values() {
            if slot.source == party && let Some(end) = &slot.lanes.source { end.recovery.pause(paused); }
            if slot.sink == party && let Some(end) = &slot.lanes.sink { end.recovery.pause(paused); }
        }
    }

    /// Called on the authenticated device's shard. A lane cannot mint a
    /// replacement record, claim the opposite end, or change sessions.
    pub fn attach(&self, device: &str, attach: Attach, port: LanePort) -> Result<(), PipeRefusal> {
        let mut slots = self.0.slots.borrow_mut();
        let slot = slots.get_mut(attach.pipe.as_str()).ok_or(PipeRefusal::NotFound)?;
        let (party, end) = match attach.role {
            LaneRole::Source => (&slot.source, &mut slot.lanes.source),
            LaneRole::Sink { .. } => (&slot.sink, &mut slot.lanes.sink),
        };
        let end = end.as_mut().ok_or(PipeRefusal::NotFound)?;
        if *party != End::Device(device.into()) || end.session != attach.session
            || end.grant.is_cancelled() || !slot.core.is_open()
        {
            return Err(PipeRefusal::NotFound);
        }
        if attach.attempt <= end.last { return Err(PipeRefusal::AlreadyConnected); }
        if end.last == 0 { end.recovery.lost(); }
        end.last = attach.attempt;
        let route = Route {
            bridge: slot.lanes.probes.clone(), source: attach.role == LaneRole::Source, attempt: attach.attempt,
        };
        {
            let mut bridge = route.bridge.borrow_mut();
            let side = if route.source { &mut bridge.source } else { &mut bridge.sink };
            *side = Endpoint { attempt: attach.attempt, port: None };
        }
        let Some(disconnected) = end.control.connection() else {
            // The two sockets can observe a loss in either order. Detach
            // without granting credit until the original hello succeeds.
            return Ok(());
        };
        end.connections.send(Connection {
            route,
            disconnected: Box::pin(disconnected),
            role: attach.role,
            first: attach.attempt == 1,
            port,
        }).map_err(|_| PipeRefusal::NotFound)
    }

    pub(crate) fn opening(&self, id: &str, device: &str, session: u64, source: bool) {
        let slots = self.0.slots.borrow();
        let Some(slot) = slots.get(id) else { return };
        let (party, end) = if source { (&slot.source, &slot.lanes.source) } else { (&slot.sink, &slot.lanes.sink) };
        // The first attach can beat the notice over the other socket.
        if let Some(end) = end && end.last == 0 && end.session == session && !end.grant.is_cancelled()
            && *party == End::Device(device.to_owned())
        {
            end.recovery.lost();
        }
    }

    pub(crate) fn report(&self, id: &str, device: &str, session: u64, report: PipeReport) {
        if let PipeReport::Stream(result) = report {
            match result {
                Ok(()) => self.drain_from_device(id, device),
                Err(reason) => { self.fail_from_device(id, device, &reason); }
            }
            return;
        }
        let slots = self.0.slots.borrow();
        let Some(slot) = slots.get(id) else { return };
        let (party, end) = match report {
            PipeReport::Source(_) => (&slot.source, &slot.lanes.source),
            PipeReport::Sink(_) => (&slot.sink, &slot.lanes.sink),
            PipeReport::Stream(_) => unreachable!(),
        };
        let Some(end) = end else { return };
        if *party != End::Device(device.to_owned()) || session != end.session || end.grant.is_cancelled() {
            return;
        }
        match report {
            PipeReport::Source(Ok(())) => {}
            PipeReport::Source(Err(reason)) | PipeReport::Sink(SinkResult::Failed(reason)) => {
                slot.core.fail(&reason);
            }
            PipeReport::Sink(SinkResult::Delivered) if slot.core.offered.get().is_some() => slot.core.drain(),
            PipeReport::Sink(SinkResult::ReaderClosed) if matches!(slot.core.kind, Kind::CallInput(_)) => slot.core.drain(),
            _ => { slot.core.fail("the pipe's sink reported an unexpected end"); }
        }
    }
}

impl Pipe {
    pub fn bind_source(&self, session: &DeviceSession) -> Result<PipeRef, String> {
        self.bind(session, true)
    }

    pub fn bind_sink(&self, session: &DeviceSession) -> Result<PipeRef, String> {
        self.bind(session, false)
    }

    fn bind(&self, session: &DeviceSession, source: bool) -> Result<PipeRef, String> {
        let (device, grant, control) = session.pipe_grant();
        let mut slots = self.pipes.0.slots.borrow_mut();
        let slot = slots.get_mut(&self.id).ok_or("the pipe is over")?;
        let party = if source { &slot.source } else { &slot.sink };
        if !slot.core.kind.lanes() || !slot.core.is_open() || *party != End::Device(device.clone()) {
            return Err("this device does not own the pipe end".into());
        }
        let (connections, incoming) = mpsc::unbounded_channel();
        let recovery = wire::Recovery::default();
        let registration = Registration {
            recovery: recovery.clone(),
            session: session.number(), grant: grant.clone(), control: control.clone(), last: 0, connections,
        };
        // Reserve the relay handoff and a frame being decoded or stamped,
        // in addition to a minimum window, before the job can start.
        let buffers = PipeBuffers::admit(1).map_err(|error| error.to_string())?;
        let mut owner = if source {
            let sender = slot.sender.take().ok_or("the pipe source was already taken")?;
            slot.lanes.source = Some(registration);
            slot.source_arrived = true;
            Owner::Incoming(Incoming {
                sender: Some(sender), device: device.into(), sink: slot.sink_told.subscribe(),
                window: PipeReceive::new(buffers), progress: Progress::default(), generation: 0, direct: false,
            })
        } else {
            let receiver = slot.receiver.take().ok_or("the pipe sink was already taken")?;
            slot.lanes.sink = Some(registration);
            slot.sink_arrived = true;
            Owner::Outgoing(Outgoing { receiver, window: PipeSend::new(buffers), progress: Progress::default() })
        };
        let caller = matches!((slot.core.kind, source), (Kind::CallInput(_), true) | (Kind::CallOutput(_), false));
        // RpcPipes asks the caller to open now. The target first prepares
        // the job, which can take arbitrarily long on a healthy connection.
        if caller || matches!(slot.core.kind, Kind::Upload) { recovery.lost(); }
        let mut reference = self.wire_ref();
        reference.lane = Some(session.number());
        let core = self.core.clone();
        let pipe_id = self.id.to_string();
        let reply = session.sender();
        self.pipes.0.tasks.spawn_local(async move {
            let start = Instant::now();
            let direction = match core.kind {
                Kind::CallInput(_) => "input",
                Kind::Upload => "upload",
                _ => "output",
            };
            let mut attempts = 0u64;
            let reason = tokio::select! {
                biased;
                _ = core.done() => None,
                () = core.no_job.cancelled(), if source => None,
                () = grant.cancelled() => Some(format!("the {direction} device session ended")),
                () = control.expired() => Some(format!("the {direction} device did not reconnect")),
                () = recovery.expired() => Some(format!("the {direction} pipe did not reconnect")),
                error = owner.serve(&core, caller, &recovery, incoming, &mut attempts) => Some(error.to_string()),
            };
            if let Some(reason) = reason { core.fail(&reason); }
            let (progress, replayed_bytes) = match &owner {
                // Only the sending end knows what it replayed. The runner
                // reports the first hop, this task the second.
                Owner::Incoming(read) => (read.progress, None),
                Owner::Outgoing(write) => (write.progress, Some(write.window.replayed_bytes)),
            };
            drop(owner);
            let outcome = core.done().await.map_err(|failure| failure.reason().to_owned());
            tracing::info!(
                event = "pipe.settled", pipe = %pipe_id, direction, source,
                unique_bytes = progress.at, relay_bytes = progress.at - progress.direct_bytes,
                direct_bytes = progress.direct_bytes, replayed_bytes,
                reconnects = attempts.saturating_sub(1), cause = progress.cause,
                first_byte_ms = progress.first.map(|at| at.duration_since(start).as_millis() as u64),
                first_new_byte_ms = progress.resumed_ms, ok = outcome.is_ok(),
                ms = start.elapsed().as_millis() as u64, "a pipe end settled"
            );
            // The session owns the one result before the slot and its large
            // buffers go away. No late write can target another session.
            if let Ok(frame) = wire::encode(&wire::Inbound::PipeSettled { pipe_id, outcome }) {
                reply.push(frame);
            }
        });
        Ok(reference)
    }

    /// A confirmed refusal has neither a producer nor an input reader.
    /// The caller still receives an empty output and the original status.
    pub fn not_started(&self) {
        match self.core.kind {
            Kind::CallInput(_) => self.core.drain(),
            Kind::CallOutput(_) => {
                let _ = self.core.end.set(0);
                self.core.no_job.cancel();
            }
            _ => {}
        }
    }

    /// Don't launch the far command before the caller reserved its end.
    pub async fn caller_ready(&self) -> Result<(), String> {
        tokio::select! {
            biased;
            failure = self.failed() => Err(failure.reason().to_owned()),
            () = self.core.caller_ready.cancelled() => Ok(()),
        }
    }
}

/// Only crossing the surviving handoff advances this position. Replaying
/// the window, reopening the lane and switching paths don't count as data.
#[derive(Default, Clone, Copy)]
struct Progress {
    at: u64,
    direct_bytes: u64,
    first: Option<Instant>,
    lost: Option<Instant>,
    cause: Option<&'static str>,
    resumed_ms: Option<u64>,
}

impl Progress {
    fn advance(&mut self, to: u64, path: PipePath) -> io::Result<()> {
        let count = to.checked_sub(self.at).ok_or_else(|| broken("pipe position regressed"))?;
        if count == 0 { return Ok(()); }
        self.at = to;
        if path == PipePath::Direct { self.direct_bytes += count; }
        self.first.get_or_insert_with(Instant::now);
        if let Some(lost) = self.lost.take() {
            self.resumed_ms = Some(lost.elapsed().as_millis() as u64);
        }
        Ok(())
    }

    fn data(&mut self, bytes: &bytes::Bytes) -> io::Result<()> {
        let to = self.at.checked_add(bytes.len() as u64).ok_or_else(|| broken("pipe position overflow"))?;
        self.advance(to, PipePath::Relay)
    }
}

enum Owner {
    Incoming(Incoming),
    Outgoing(Outgoing),
}

impl Owner {
    fn lost(&mut self, cause: &'static str, recovery: &wire::Recovery) {
        // Once the end is ours a source needn't keep a lane alive while
        // the far sink reads slowly. It may still ask for its last ack.
        let progress = match self {
            Self::Incoming(read) if read.sender.is_some() => &mut read.progress,
            Self::Outgoing(write) if !write.window.confirmed_end() => &mut write.progress,
            _ => return,
        };
        if progress.lost.is_none() {
            progress.lost = Some(Instant::now());
            progress.cause = Some(cause);
            progress.resumed_ms = None;
        }
        recovery.lost();
    }

    async fn serve(
        &mut self,
        core: &Core,
        caller: bool,
        recovery: &wire::Recovery,
        mut incoming: mpsc::UnboundedReceiver<Connection>,
        attempts: &mut u64,
    ) -> io::Error {
        let mut next = incoming.recv().await;
        while let Some(Connection { role, first, mut port, disconnected, route }) = next {
            *attempts += 1;
            // Only this task touches the handoff. Drop a superseded wait
            // before reading the new position. A completed handoff and its
            // handled count are committed synchronously in `receive`.
            let detached = port.detached();
            let (cause, result) = tokio::select! {
                biased;
                replacement = incoming.recv() => {
                    self.lost("takeover", recovery);
                    next = replacement;
                    continue;
                }
                () = disconnected => ("control", Err(lost())),
                error = detached => ("connection", Err(error)),
                result = self.connected(core, caller, recovery, role, first, &mut port, route) => ("lane", result),
            };
            drop(port);
            if let Err(error) = result && error.kind() != io::ErrorKind::ConnectionAborted { return error; }
            self.lost(cause, recovery);
            next = incoming.recv().await;
        }
        lost()
    }

    async fn connected(
        &mut self,
        core: &Core,
        caller: bool,
        recovery: &wire::Recovery,
        role: LaneRole,
        first: bool,
        port: &mut LanePort,
        route: Route,
    ) -> io::Result<()> {
        let (received, through) = match (&mut *self, role) {
            (Self::Incoming(read), LaneRole::Source) => read.window.attach(port, first)?,
            (Self::Outgoing(write), LaneRole::Sink { received, through }) => {
                write.window.resume(received, through)?;
                (received, through)
            }
            _ => return Err(broken("wrong pipe role")),
        };
        port.tell(LaneControl::Attached { received, through })?;
        let hello = port.hello();
        let probes = port.probes();
        let confirm = async {
            if hello.await? != LaneControl::Ready || !recovery.joined() {
                return Err(broken("the pipe did not rejoin"));
            }
            Ok(())
        };
        let transfer = async {
            match self {
                Self::Incoming(read) => read.receive(core, port).await,
                Self::Outgoing(write) => write.send(core, port).await,
            }
        };
        tokio::pin!(transfer, confirm);
        // An original open proves local admission and carries its initial
        // credit. Only a replacement needs to agree on the replay point
        // before carrying data. Neither resets its deadline until Ready.
        if !first { confirm.as_mut().await?; }
        if caller { core.caller_ready.cancel(); }
        if first {
            tokio::select! {
                biased;
                ready = confirm => ready?,
                result = &mut transfer => return result,
            }
        }
        tokio::select! {
            result = transfer => result,
            result = route.relay(probes) => result,
        }
    }
}

struct Incoming {
    sender: Option<mpsc::Sender<Piece>>,
    device: Arc<str>,
    sink: watch::Receiver<Option<PipeSink>>,
    window: PipeReceive,
    progress: Progress,
    generation: u64,
    direct: bool,
}

impl Incoming {
    async fn receive(&mut self, core: &Core, port: &mut LanePort) -> io::Result<()> {
        if let Some(sink) = self.sink.borrow_and_update().clone() { port.tell(LaneControl::Sink(sink))?; }
        while let Some(sender) = self.sender.as_ref() {
            let reserve = async { sender.reserve().await.map_err(|_| lost()) };
            let (frame, permit) = tokio::select! {
                changed = self.sink.changed() => {
                    changed.map_err(|_| lost())?;
                    if let Some(sink) = self.sink.borrow_and_update().clone() { port.tell(LaneControl::Sink(sink))?; }
                    continue;
                }
                result = self.window.next(port, reserve) => result?,
            };
            match frame {
                PipeFrame::Data(bytes) if !self.direct => {
                    self.progress.data(&bytes)?;
                    permit.send(Piece::Bytes(bytes));
                }
                PipeFrame::Moved { to, at, generation, .. } if self.sink.borrow().is_some() => {
                    match to {
                        PipePath::Direct if !self.direct && at == self.progress.at && self.generation.checked_add(1) == Some(generation) => {
                            self.generation = generation;
                            self.direct = true;
                        }
                        PipePath::Relay if self.direct && generation == self.generation && at >= self.progress.at => {
                            self.direct = false;
                            self.progress.advance(at, PipePath::Direct)?;
                        }
                        _ => return Err(broken("invalid pipe move")),
                    }
                    permit.send(Piece::Moved { to, at, generation, source: self.device.clone() });
                }
                PipeFrame::End { result, at: Some(at) } if !self.direct && at == self.progress.at => {
                    result.map_err(io::Error::other)?;
                    core.end.set(at).map_err(|_| broken("conflicting pipe end"))?;
                    drop(permit);
                    self.sender.take();
                }
                _ => return Err(broken("invalid pipe frame or final position")),
            }
            self.window.handled(port)?;
        }
        std::future::pending().await
    }
}

struct Outgoing {
    receiver: mpsc::Receiver<Piece>,
    window: PipeSend,
    progress: Progress,
}

impl Outgoing {
    async fn send(&mut self, core: &Core, port: &mut LanePort) -> io::Result<()> {
        loop {
            let next = async {
                Ok(match self.receiver.recv().await {
                    Some(Piece::Bytes(bytes)) => {
                        self.progress.data(&bytes)?;
                        PipeFrame::Data(bytes)
                    }
                    Some(Piece::Moved { to, at, generation, source }) => {
                        self.progress.advance(at, PipePath::Direct)?;
                        PipeFrame::Moved { to, at, generation, source: source.to_string() }
                    }
                    None => {
                        if let Some(failure) = core.failure() { return Err(failure.into()); }
                        if core.end.get().is_some_and(|at| *at != self.progress.at) { return Err(broken("pipe position mismatch")); }
                        core.offered.set(()).map_err(|_| broken("duplicate pipe end"))?;
                        PipeFrame::End { result: Ok(()), at: Some(self.progress.at) }
                    }
                })
            };
            self.window.advance(port, next, None).await?;
        }
    }
}

fn lost() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "pipe detached")
}

fn broken(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_owned())
}
