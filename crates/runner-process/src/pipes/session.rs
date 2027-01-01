//! The runner owns a pipe end from the original call or job start, not
//! from the first successful lane open. A new socket replaces only the
//! transport. In particular the producer, decoder and any partially written
//! output live outside the connection loop.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_util::Stream;
use jush_runner_protocol::wire::{
    self, Attach, LaneControl, LanePort, LaneRole, PipeBuffers, PipeEnd, PipeFrame, PipeReceive,
    PipeRef, PipeReport, PipeSend, PipeSink, Recovery,
};
use tokio::sync::{Notify, mpsc, watch};
use tokio_util::sync::CancellationToken;

use super::{PipeClient, Sending, Uplink, cancelled, moves::Relayed, watchdog};
use crate::job_shell::{INPUT_WINDOW, OUTPUT_WINDOW};

#[derive(Default)]
pub struct PipeRegistry(Mutex<Option<Control>>);

struct Control {
    number: u64,
    replies: wire::SessionSender,
    expiry: Option<tokio_util::task::AbortOnDropHandle<()>>,
    recovery: Recovery,
    // A same-device call owns both ends of the same id.
    ends: HashMap<(String, bool), Registration>,
}

struct Registration {
    checking: Arc<Notify>,
    buffers: Option<PipeBuffers>,
    settled: watch::Sender<Option<PipeEnd>>,
    /// The original target job, even before it has a shell or a lane.
    job: Option<CancellationToken>,
}

impl Registration {
    fn finish(self, outcome: PipeEnd) {
        if outcome.is_err() && let Some(job) = self.job { job.cancel(); }
        self.settled.send_replace(Some(outcome));
    }
}

impl Control {
    fn expire(&mut self) {
        for (_, end) in self.ends.drain() {
            end.finish(Err("the pipe's device session ended".into()));
        }
    }
}

struct Work {
    checking: Arc<Notify>,
    pipe: String,
    session: u64,
    control: Recovery,
    settled: watch::Receiver<Option<PipeEnd>>,
}

/// Inbound direct channels may arrive before the sink reads their move.
/// A slow reader still owns the move. Share its original registration, not
/// the client (which itself owns the pairs holding those channels).
impl PipeRegistry {
    pub fn sink_settled(&self, id: &str) -> Option<impl Future<Output = ()> + Send + 'static> {
        let current = self.0.lock().expect("pipe registry");
        let sink = current.as_ref()?.ends.get(&(id.to_owned(), false))?;
        let mut settled = sink.settled.subscribe();
        Some(async move { let _ = settled.wait_for(Option::is_some).await; })
    }
}

impl PipeClient {
    pub fn registry(&self) -> Arc<PipeRegistry> {
        self.registry.clone()
    }

    pub fn session_online(&self, number: u64, replies: wire::SessionSender) {
        let mut current = self.registry.0.lock().expect("pipe registry");
        if let Some(control) = &mut *current {
            if control.number == number && control.recovery.joined() {
                control.expiry = None;
                return;
            }
            control.expire();
        }
        *current = Some(Control { number, replies, expiry: None, recovery: Recovery::default(), ends: HashMap::new() });
    }

    pub fn has_session_pipes(&self) -> bool {
        self.registry.0.lock().expect("pipe registry").as_ref().is_some_and(|control| !control.ends.is_empty())
    }

    pub fn session_offline(&self) {
        let mut current = self.registry.0.lock().expect("pipe registry");
        let Some(control) = current.as_mut() else { return };
        control.recovery.lost();
        if control.ends.is_empty() || control.expiry.is_some() { return; }
        let registry = Arc::downgrade(&self.registry);
        let recovery = control.recovery.clone();
        control.expiry = Some(tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            recovery.expired().await;
            let Some(registry) = registry.upgrade() else { return };
            let mut current = registry.0.lock().expect("pipe registry");
            if let Some(control) = current.as_mut() && control.recovery.same(&recovery) {
                control.expire();
            }
        })));
    }

    /// Reserve both directions atomically, before starting a process or
    /// allowing the caller's first attach to authorize dispatch.
    pub fn admit_pipes(
        &self, source: Option<&PipeRef>, sink: Option<&PipeRef>, job: Option<&CancellationToken>,
    ) -> io::Result<()> {
        let mut current = self.registry.0.lock().expect("pipe registry");
        let mut pending = Vec::new();
        let checking = Arc::new(Notify::new());
        for (reference, source) in [(source, true), (sink, false)] {
            let Some(reference) = reference else { continue };
            let Some(number) = reference.lane else { continue };
            let control = current.as_mut().filter(|control| control.number == number).ok_or_else(missing)?;
            let key = (reference.id.clone(), source);
            if control.ends.contains_key(&key) { return Err(io::Error::other("duplicate pipe end")); }
            // Outside the window: the lane handoff and the producer or
            // consumer currently waiting on it. Block compression needs
            // room for the original and encoded forms; a decoder can also
            // hold the next block's prefix across a split read.
            let codec = if !reference.zstd_blocks { 0 } else if source { 1 } else { 2 };
            let local = match (job.is_some(), source) {
                // One stdout handoff beyond the shell's unkept chunks.
                (true, true) => OUTPUT_WINDOW + 1,
                // The stdin channel and the item waiting for shell credit.
                (true, false) => INPUT_WINDOW + 2,
                (false, _) => 0,
            };
            let registration = Registration {
                checking: checking.clone(),
                buffers: Some(PipeBuffers::admit(2 + codec + local)?),
                settled: watch::Sender::new(None),
                job: job.cloned(),
            };
            pending.push((key, registration));
        }
        if let Some(control) = current.as_mut() { control.ends.extend(pending); }
        Ok(())
    }

    pub fn settled(&self, id: &str, outcome: PipeEnd) {
        let mut current = self.registry.0.lock().expect("pipe registry");
        if let Some(control) = current.as_mut() {
            for source in [true, false] {
                if let Some(end) = control.ends.remove(&(id.to_owned(), source)) {
                    end.finish(outcome.clone());
                }
            }
        }
    }

    /// Enqueue even with no writer. A source can report an error but its
    /// success is never a receipt, not even on the sink's own runner.
    pub fn report_end(&self, reference: &PipeRef, report: PipeReport) {
        let current = self.registry.0.lock().expect("pipe registry");
        if let Some(control) = current.as_ref()
            && Some(control.number) == reference.lane
            && let Ok(frame) = wire::encode(&wire::Outbound::PipeDone { pipe_id: reference.id.clone(), report })
        {
            control.replies.push(frame);
        }
    }

    /// Capture the original backlog, never whatever session is live when
    /// the script exits. The callback carries no output or pipe receipt.
    pub fn job_status(&self, output: &PipeRef, job_id: String) -> io::Result<crate::job_shell::ReportStatus> {
        let current = self.registry.0.lock().expect("pipe registry");
        let control = current.as_ref().filter(|control| Some(control.number) == output.lane).ok_or_else(missing)?;
        if !control.ends.contains_key(&(output.id.clone(), true)) { return Err(missing()); }
        let replies = control.replies.clone();
        Ok(Box::new(move |status| {
            if let Ok(frame) = wire::encode(&wire::Outbound::JobStatus { job_id, status }) {
                replies.push(frame);
            }
        }))
    }

    fn take(&self, reference: &PipeRef, source: bool) -> io::Result<(Work, PipeBuffers)> {
        let mut current = self.registry.0.lock().expect("pipe registry");
        let control = current.as_mut().filter(|control| Some(control.number) == reference.lane).ok_or_else(missing)?;
        let end = control.ends.get_mut(&(reference.id.clone(), source)).ok_or_else(missing)?;
        let room = end.buffers.take().ok_or_else(missing)?;
        if end.job.is_some() {
            let opening = wire::Outbound::PipeOpening { pipe_id: reference.id.clone(), source };
            control.replies.push(wire::encode(&opening).map_err(io::Error::other)?);
        }
        Ok((Work {
            checking: end.checking.clone(),
            pipe: reference.id.clone(), session: control.number,
            control: control.recovery.clone(), settled: end.settled.subscribe(),
        }, room))
    }

    pub(super) async fn send_lane<S>(
        &self, pipe: &PipeRef, body: S, cancel: &CancellationToken, path: Option<watch::Sender<wire::PipePath>>,
    ) -> io::Result<()>
    where S: Stream<Item = io::Result<Bytes>> + Send + 'static {
        let (work, room) = self.take(pipe, true)?;
        let (sender, receiver) = mpsc::channel(1);
        let (sinks, mut sink) = watch::channel(None);
        let (current, probes) = watch::channel(None);
        let sending = Sending {
            probes: Some(watchdog::Relay { current: probes, checking: work.checking.clone() }),
            socket: Uplink::Session(sender), pipe: pipe.id.clone(), pairs: self.pairs(),
            sink: &mut sink, path, carried: Default::default(), generation: 0,
        }.run(body);
        let mut end = End::Source { window: PipeSend::new(room), receiver, sinks, current };
        let result = {
            let carrying = work.run(self, &mut end);
            tokio::pin!(carrying);
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(cancelled()),
                result = &mut carrying => result,
                sent = sending => {
                    match sent {
                        Err(error) => Err(error),
                        Ok(()) => tokio::select! {
                            () = cancel.cancelled() => Err(cancelled()),
                            result = carrying => result,
                        },
                    }
                }
            }
        };
        if let End::Source { window, .. } = end {
            tracing::info!(
                event = "pipe.source_finished", pipe = %pipe.id, replayed_bytes = window.replayed_bytes,
                ok = result.is_ok(), "a pipe source stopped sending"
            );
        }
        result
    }

    pub(super) async fn read_lane(
        &self, pipe: &PipeRef, sender: &mpsc::Sender<io::Result<Relayed>>, cancel: &CancellationToken,
        position: watchdog::Position, batch: Option<u64>,
    ) -> io::Result<()> {
        let (work, room) = self.take(pipe, false)?;
        let mut window = PipeReceive::new(room);
        if let Some(bytes) = batch { window = window.for_batch(bytes); }
        let mut end = End::Sink { window, sender, position, checking: work.checking.clone() };
        tokio::select! {
            () = cancel.cancelled() => Err(cancelled()),
            () = sender.closed() => Ok(()),
            result = work.run(self, &mut end) => result,
        }
    }
}

fn missing() -> io::Error {
    io::Error::other("the pipe is no longer registered in this device session")
}

enum End<'a> {
    Source {
        window: PipeSend,
        receiver: mpsc::Receiver<PipeFrame>,
        sinks: watch::Sender<Option<PipeSink>>,
        current: watch::Sender<Option<watchdog::Lane>>,
    },
    Sink {
        window: PipeReceive,
        sender: &'a mpsc::Sender<io::Result<Relayed>>,
        position: watchdog::Position,
        checking: Arc<Notify>,
    },
}

impl Work {
    async fn run(mut self, client: &PipeClient, end: &mut End<'_>) -> io::Result<()> {
        let recovery = Recovery::default();
        // Failure to open the first socket is loss too. No sequence of
        // handshakes without a verified position can extend this deadline.
        recovery.lost();
        let mut attempt = 0u64;
        let work = async {
            loop {
                let Some(disconnected) = self.control.connection() else {
                    self.control.until_online().await;
                    continue;
                };
                attempt = attempt.checked_add(1).ok_or_else(|| io::Error::other("too many pipe attempts"))?;
                let connected = async {
                    let mut role = LaneRole::Source;
                    let (_lease, mut port) = client.lanes.attach(|port| {
                        if let End::Sink { window, .. } = end {
                            let (received, through) = window.attach(port, false)?;
                            role = LaneRole::Sink { received, through };
                        }
                        Ok(Attach { pipe: self.pipe.clone(), session: self.session, attempt, role })
                    }).await?;
                    let detached = port.detached();
                    tokio::select! {
                        biased;
                        error = detached => Err(error),
                        result = end.connected(&mut port, role, attempt, &recovery) => result,
                    }
                };
                let result = tokio::select! {
                    biased;
                    () = disconnected => { recovery.lost(); continue; }
                    result = connected => result,
                };
                match result {
                    Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionRefused) => {
                        recovery.lost();
                        tracing::debug!(event = "pipe.detached", attempt, cause = ?error.kind(), "a pipe lost its lane");
                        tokio::time::sleep(wire::RECONNECT_PAUSE).await;
                    }
                    result => return result,
                }
            }
        };
        tokio::select! {
            biased;
            outcome = self.settled.wait_for(Option::is_some) => {
                let outcome = outcome.map_err(|_| missing())?.clone().ok_or_else(missing)?;
                outcome.map_err(io::Error::other)
            }
            () = recovery.expired() => Err(io::Error::other("the pipe did not reconnect in time")),
            result = work => result,
        }
    }
}

impl End<'_> {
    async fn connected(&mut self, port: &mut LanePort, role: LaneRole, attempt: u64, recovery: &Recovery) -> io::Result<()> {
        let first = attempt == 1;
        let answer = if first && let Self::Source { receiver, window, .. } = self {
            tokio::select! {
                biased;
                frame = receiver.recv() => {
                    window.first(port, frame.ok_or_else(cancelled)?)?;
                    port.hello().await?
                }
                control = port.hello() => control?,
            }
        } else { port.hello().await? };
        let LaneControl::Attached { received, through } = answer else {
            return Err(io::Error::other("missing pipe position"));
        };
        match self {
            Self::Source { window, .. } if first => window.opened(received, through)?,
            Self::Source { window, .. } => window.resume(received, through)?,
            Self::Sink { .. } if role != (LaneRole::Sink { received, through }) => {
                return Err(io::Error::other("wrong pipe position"));
            }
            Self::Sink { .. } => {}
        }
        port.tell(LaneControl::Ready)?;
        if !recovery.joined() { return Err(io::Error::other("the pipe rejoined too late")); }
        match self {
            Self::Source { window, receiver, sinks, current } => {
                let _attached = watchdog::Attached::new(current, attempt, port.probes());
                while !window.confirmed_end() {
                    let next = async { receiver.recv().await.ok_or_else(|| io::Error::other("the pipe source ended without EOF")) };
                    window.advance(port, next, Some(sinks)).await?;
                }
                Ok(())
            }
            Self::Sink { window, sender, position, checking } => {
                let probes = port.probes();
                let read = async {
                    loop {
                        // A slow final write may still be pending. Keep the end's
                        // position available if the final acknowledgment is lost.
                        if window.ended() { return std::future::pending().await; }
                        let reserve = async { sender.reserve().await.map_err(|_| cancelled()) };
                        let (frame, permit) = window.next(port, reserve).await?;
                        permit.send(Relayed::from_frame(frame));
                        window.handled(port)?;
                    }
                };
                tokio::select! {
                    result = read => result,
                    result = position.answer(probes, attempt, checking) => result,
                }
            }
        }
    }
}
