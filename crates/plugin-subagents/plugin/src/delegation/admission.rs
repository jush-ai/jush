//! One running command owns its receipt until it returns. A retry of an
//! unfinished append can only reach the assignment it named the first time.
//! A fresh send resolves to either `Append` or `Reopen`, never both.

use jush_core::DeliveryReceipt;
use jush_agent_session::TurnSource;
use crate::AgentCall;
use crate::index::{
    Access, AppendTo, Caller, Dispatch, Invocation, Membership, NewMember, Opening, Operation,
    Outcome, Receipt, Reopen as Reopened, ReplyAddress, RoundId, SetupUpdate, Spawn, Stop,
};
use jush_core_store::tree::Delivery;
use jush_shared_gates::KeyedPermit;
use jush_shared_types::{AgentMessage, AgentMessageEvent, BlockId, QueuedMessage, Sender, TurnId, UserContentBlock};
use jush_web_api_protocol::ids::ConversationId;

use super::{Delegation, Member, Target, text};

pub(crate) struct Command {
    permit: KeyedPermit<Invocation>,
    attribution: jush_shared_types::Attribution,
    pub(crate) previous: Option<Receipt>,
}

impl Command {
    pub(crate) fn dispatch(&self, caller: Caller, access: Access, prompt: String) -> Dispatch {
        Dispatch {
            access, caller, invocation: self.permit.key().clone(),
            prompt: QueuedMessage {
                comments: Vec::new(),
                id: TurnId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty"),
                content: vec![UserContentBlock::Text { text: prompt }],
                sent_by: None,
                labels: self.attribution.labels.clone(), assignment_id: self.attribution.assignment_id.clone(),
            },
        }
    }
}

pub(crate) enum Destination {
    Append(Append),
    Reopen(Reopen),
}

pub(crate) struct Append {
    target: Target,
    member: Option<Member>,
    route: AppendTo,
}

pub(crate) struct Reopen {
    target: Target,
    previous: Member,
    access: Access,
}

fn changed(number: u64) -> String {
    format!("agent {number}'s assignment changed before it could take the message; send again")
}

fn append_id(invocation: &Invocation) -> BlockId {
    let nonce = if invocation.id.is_empty() { uuid::Uuid::new_v4().to_string() } else { invocation.id.clone() };
    AgentMessage::append_id(&invocation.job, &nonce)
}

impl Delegation {
    pub(crate) async fn command(
        &self, caller: &ConversationId, call: &AgentCall,
    ) -> Result<Command, String> {
        let control = self.host.control();
        let permit = self.host.state().invocations.acquire(Invocation { job: call.job.clone(), id: call.invocation.clone() }).await;
        self.await_recovery(caller).await;
        if self.host.stopping() {
            return Err("the backend is shutting down".to_owned());
        }
        if call.job.is_empty() || call.resumed && call.invocation.is_empty() {
            return Err("the original delegation command cannot be identified".to_owned());
        }
        let invocation = permit.key();
        let mut previous = control.dispatch_receipt(invocation.clone()).await.map_err(text)?;
        if let Some(record) = &mut previous && record.operation == Operation::Appending {
            let target = self.target(&record.target).await;
            match self.host.delivery(&target.id(), append_id(invocation), None).await? {
                Delivery::Conflict => return Err("the message ID belongs to another input".to_owned()),
                Delivery::Queued | Delivery::Written => {
                    control.finish_append(invocation.clone()).await.map_err(text)?;
                    record.operation = Operation::Append;
                }
                Delivery::Absent => {}
            }
        }
        Ok(Command { permit, previous, attribution: call.attribution.clone() })
    }

    pub(crate) async fn abort(
        &self, command: &Command, scope: Membership, caller: Caller, target: RoundId,
    ) -> Result<u64, String> {
        let stop = Stop::Command { scope, caller, target, invocation: command.permit.key().clone() };
        let ended = self.host.control().stop_rounds(stop).await.map_err(text)?;
        let named = ended.first().ok_or_else(|| "not a running target you may abort".to_owned())?;
        let number = named.member.number;
        self.apply_stops(ended).await;
        Ok(number)
    }

    pub(crate) async fn dispatching(
        &self, id: &ConversationId, member: Option<&Member>, call: AgentCall,
    ) -> Result<Caller, String> {
        let origin = match call.origin {
            Some(origin) => origin,
            None => self.host.origin(id, call.job).await?,
        };
        Ok(Caller { conversation: id.clone(), round: member.map(|m| m.round), origin: Some(origin) })
    }

    pub(crate) async fn spawn(&self, new: NewMember) -> Result<Member, String> {
        let target = self.target(&new.id).await;
        let scope = new.dispatch.access.membership.clone();
        let sub = match self.host.control().spawn(new).await.map_err(text)? {
            Spawn::Created(_conv, sub) => sub,
            Spawn::SpawnerEnded => {
                return Err(
                    "this subagent has already ended and cannot spawn children".to_owned(),
                );
            }
            Spawn::Unavailable => {
                return Err("the parent conversation no longer exists".to_owned());
            }
            Spawn::Disabled => return Err("this conversation cannot start a subagent".to_owned()),
            Spawn::DepthReached => return Err("the subagent depth limit has been reached".to_owned()),
            Spawn::AccessChanged => {
                return Err(
                    "access changed before the subagent started".to_owned(),
                );
            }
            Spawn::LimitReached { limit, .. } => {
                return Err(format!(
                    "subagent limit ({limit}) reached; wait for a running subagent to finish or abort one first"
                ));
            }
        };
        target.started(&sub, &scope);
        target.start_assignment(sub.round, sub.caller_id()).await;
        drop(target);
        self.host.changed(&sub);
        Ok(sub)
    }

    /// Keep the saved change and the live model on the same assignment.
    pub(crate) async fn refresh_setup(
        &self, member: Member, access: Access, available: bool, update: Option<SetupUpdate>,
    ) -> Result<(), String> {
        let target = self.target(&member.conversation_id).await;
        self.run(async move {
            let changed = update.is_some();
            let host = target.host();
            if host.control().refresh_setup(member.id(), access, update).await.map_err(text)? {
                if host.profile_available(&member.conversation_id, available) || changed {
                    host.changed(&member);
                }
                if changed { target.adopt_commands().await?; }
            }
            Ok(())
        }).await
    }

    pub(crate) async fn parent(&self, parent: &Caller) -> Result<Append, String> {
        self.await_recovery(&parent.conversation).await;
        let target = self.target(&parent.conversation).await;
        let current = target.current().await?;
        if current.as_ref().map(|p| p.round) != parent.round || current.as_ref().is_some_and(|p| !p.is_running()) {
            return Err("the assignment that asked for this work has ended".to_owned());
        }
        Ok(Append { target, member: current, route: AppendTo::Caller })
    }

    pub(crate) async fn destination(
        &self, command: &Command, observed: &Member, caller: &ConversationId, access: Access,
    ) -> Result<Destination, String> {
        let id = &observed.conversation_id;
        let number = observed.number;
        self.await_recovery(id).await;
        let target = self.target(id).await;
        let now = target.current().await?.ok_or_else(|| format!("subagent #{number} no longer exists"))?;
        if now.round != observed.round || now.is_running() != observed.is_running()
            || command.previous.as_ref().is_some_and(|p| &p.target != id || p.target_round != Some(now.round) || !now.is_running())
        {
            return Err(changed(number));
        }
        if now.is_running() {
            Ok(Destination::Append(Append { target, member: Some(now), route: AppendTo::Member(access.membership) }))
        } else if access.membership.may_direct(&now, caller) {
            Ok(Destination::Reopen(Reopen { target, previous: now, access }))
        } else {
            Err(format!("agent {number} has ended; only its parent can go on with it"))
        }
    }

    /// Waiting for the gate must remain cancellable: a stop can hold it
    /// while waiting for the accepted action to acknowledge cancellation.
    pub(crate) async fn admit_turn(
        &self, id: ConversationId, turn: TurnId, source: TurnSource,
    ) -> Result<ReplyAddress, String> {
        self.await_recovery(&id).await;
        if self.host.stopping() { return Err("the backend is shutting down".to_owned()) }
        self.target(&id).await.admit(turn, source).await
    }
}

impl Append {
    pub(crate) fn number(&self) -> u64 {
        self.member.as_ref().map_or(0, |member| member.number)
    }

    pub(crate) fn caller_id(&self) -> Option<&ConversationId> {
        self.member.as_ref()?.caller_id()
    }

    pub(crate) async fn send(
        self, command: &Command, sender: Sender, content: &str, from: Caller,
    ) -> Result<DeliveryReceipt, String> {
        let invocation = command.permit.key();
        let to = self.target.id();
        let control = self.target.host().control();
        let round = self.member.as_ref().map(|member| member.round);
        let changed = || "the calling or receiving assignment or workflow has changed".to_owned();
        if !control.may_append(from.clone(), invocation.clone(), to.clone(), round, self.route.clone()).await.map_err(text)? {
            return Err(changed());
        }
        let content = self.target.carry(&from.conversation, content).await?;
        self.target.open().await?;
        // Agent 0 means the recipient's own caller. A different main agent
        // must give its address, even though this is still an append.
        let peer = sender.number == 0 && self.caller_id() != Some(&from.conversation);
        let title = if peer { control.title(from.conversation.clone()).await.map_err(text)? } else { None };
        if !control.begin_append(from.clone(), invocation.clone(), to, round, self.route).await.map_err(text)? {
            return Err(changed());
        }
        let (sender, event, origin) = if peer {
            let source = jush_plugin_interface::ConversationSender {
                job: invocation.job.clone(), conversation: from.conversation, title, agent: sender.id,
                number: 0, description: String::new(), call: from.origin,
            };
            let sent_by = jush_shared_types::SentBy {
                plugin: "conversations".to_owned(), unread: false, facts: source.facts(),
            };
            (None, AgentMessageEvent::Plugin { sent_by, lead: Some(source.lead(false)), continues: false }, None)
        } else {
            (Some(sender), AgentMessageEvent::Message {}, from.origin)
        };
        let notice = AgentMessage {
            id: append_id(invocation), sender, recipient_id: self.target.turn().key().clone(),
            timestamp: control.now(), content, event, origin,
            labels: command.attribution.labels.clone(), assignment_id: command.attribution.assignment_id.clone(),
        };
        let receipt = self.target.append(notice).await?;
        control.finish_append(invocation.clone()).await.map_err(text)?;
        Ok(receipt)
    }
}

impl Reopen {
    pub(crate) fn previous(&self) -> &Member { &self.previous }

    pub(crate) async fn dispatch(
        self, command: &Command, from: Caller, message: String, update: SetupUpdate,
    ) -> Result<Member, String> {
        let request = command.dispatch(from, self.access.clone(), message);
        let control = self.target.host().control();
        let id = self.target.id();
        let number = self.previous.number;
        if self.previous.outcome == Some(Outcome::Aborted) {
            self.target.finish_stop().await?;
        }
        // An accepted direct action can be waiting at this same gate.
        // Don't borrow it as the first turn of a delegated assignment.
        if self.target.host().assigned(&id) || self.target.turn_goes_on() {
            return Err(changed(number));
        }
        let reopened = match control.reopen(
            self.previous.id(), Opening::Dispatch { request, update },
        ).await.map_err(text)? {
            Reopened::Reopened(sub) => sub,
            Reopened::CallerUnavailable => return Err("the calling assignment ended or changed".to_owned()),
            Reopened::LimitReached { limit } => return Err(format!(
                "subagent limit ({limit}) reached; wait for a running subagent to finish or abort one first"
            )),
            Reopened::NotEnded => {
                return Err(format!("subagent #{number} is already running"));
            }
            Reopened::AccessChanged => {
                return Err(
                    "access changed before the subagent reopened".to_owned(),
                );
            }
        };
        self.target.started(&reopened, &self.access.membership);
        self.target.refresh_after_reopen().await;
        self.target.start_assignment(reopened.round, reopened.caller_id()).await;
        let owner = self.target.owner.clone();
        drop(self.target);
        owner.host.changed(&reopened);
        Ok(reopened)
    }
}

impl Target {
    async fn current(&self) -> Result<Option<Member>, String> {
        self.host().control().member(self.id()).await.map_err(text)
    }

    /// The tree tracks incomplete command refreshes. Reporting a refusal
    /// now would discard the opening of an already committed round.
    async fn refresh_after_reopen(&self) {
        if let Err(error) = self.adopt_commands().await {
            tracing::warn!(event = "subagent.profile_refresh_failed", subagent = %self.id(), %error);
        }
    }

    async fn admit(self, turn: TurnId, source: TurnSource) -> Result<ReplyAddress, String> {
        let id = self.id();
        let member = match &source {
            TurnSource::AfterFailure(Some(failed)) => self.host().control().failed_member(id.clone(), ReplyAddress::read(failed)?)
                .await.map_err(text)?.ok_or("the failed assignment has changed")?,
            TurnSource::AfterFailure(None) => return Err("the failure has no assignment address".to_owned()),
            _ => self.current().await?.ok_or("the agent no longer exists")?,
        };
        if let TurnSource::Reply(asked) = &source && !member.replies().accepts(Some(ReplyAddress::read(asked)?)) {
            self.retain_replies(&member);
            return Err("the assignment that requested the reply ended".to_owned());
        }
        if source == TurnSource::Committed
            && !matches!(&member.first_input, Some(jush_agent_store::ExecutionInput::Required(id)) if id == &turn)
        {
            return Err("the original assignment has ended".to_owned());
        }
        if member.is_running() {
            return Ok(member.reply_address());
        }
        // A stop already committed but hasn't finished cancelling this
        // session. Never turn its last queued action into a new assignment.
        if self.host().assigned(&id) {
            return Err("the assignment is stopping".to_owned());
        }
        if member.outcome == Some(Outcome::Aborted) {
            self.finish_stop().await?;
        }
        let opening = match source {
            TurnSource::User => Opening::Direct(turn),
            TurnSource::Wake => Opening::Wake(turn),
            TurnSource::Reply(asked) => Opening::Reply { input: turn, asked: ReplyAddress::read(&asked)? },
            TurnSource::AfterFailure(Some(failed)) => Opening::AfterFailure { input: turn, failed: ReplyAddress::read(&failed)? },
            TurnSource::AfterFailure(None) | TurnSource::Committed | TurnSource::Continuation => {
                return Err("the assignment has ended".to_owned());
            }
        };
        let owner = self.owner.clone();
        owner.run(async move {
            let host = self.host();
            let scope = host.control().access(id.clone()).await.map_err(text)?.ok_or("the member is unavailable")?;
            let outcome = host.control().reopen(member.id(), opening).await.map_err(text)?;
            let Reopened::Reopened(opened) = outcome else {
                return Err("the assignment or its workflow has changed".to_owned());
            };
            self.started(&opened, &scope.membership);
            host.changed(&opened);
            if !self.running() {
                self.owner.recheck(self.id());
            }
            self.refresh_after_reopen().await;
            Ok(opened.reply_address())
        }).await
    }

    /// The same turn ID names the input here, in a saved queue and on
    /// the path after the session takes it.
    pub(super) async fn offer_prompt(&self, round: u64, caller: Option<&ConversationId>) -> Result<bool, String> {
        let id = RoundId { conversation: self.id(), round };
        let Some(mut message) = self.host().control().pending_prompt(id).await.map_err(text)? else {
            return Ok(false);
        };
        // Deleting a dispatcher's conversation removes the return address,
        // not an assignment the project already accepted.
        for block in &mut message.content {
            if let UserContentBlock::Text { text } = block {
                *text = match caller {
                    Some(caller) => self.carry(caller, text).await?,
                    None => jush_core_store::conversation_attachments::without_files(text),
                };
            }
        }
        self.submit_prompt(round, message).await?;
        Ok(true)
    }

    /// The caller already has a durable receipt. A failure to read the
    /// prompt, carry its attachments or open the session doesn't revoke it.
    async fn start_assignment(&self, round: u64, caller: Option<&ConversationId>) {
        if let Err(error) = self.offer_prompt(round, caller).await {
            tracing::warn!(event = "delegation.prompt_pending", id = %self.id(), %error);
            self.owner.recheck(self.id());
        }
    }
}
