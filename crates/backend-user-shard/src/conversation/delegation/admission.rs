//! One running command owns its receipt until it returns. A retry of an
//! unfinished append can only reach the assignment it named the first time.
//! A fresh send resolves to either `Append` or `Reopen`, never both.

use jush_agent_session::TurnSource;
use jush_agent_store::ReplyAddress;
use jush_agent_tools::AgentCall;
use jush_backend_database::delegation::{AppendTo, Caller, Dispatch, Invocation, Membership, Opening, Operation, Receipt, Recorded, RoundId, Stop};
use jush_backend_database::subagent_conversations::{
    NewSubagentConversation, ReopenSubagent, SubagentCreation, SubagentSetupUpdate,
};
use jush_backend_database::tree::Delivery;
use jush_shared_gates::KeyedPermit;
use jush_shared_types::{AgentMessage, AgentMessageEvent, BlockId, QueuedMessage, Sender, TurnId, UserContentBlock};
use jush_web_api_protocol::ids::ConversationId;

use crate::conversation::organize::Delivery as WakeDelivery;
use super::{Delegation, Member, Target, text};

pub(in crate::conversation) struct Command {
    permit: KeyedPermit<Invocation>,
    pub(in crate::conversation) previous: Option<Receipt>,
}

impl Command {
    pub(in crate::conversation) fn dispatch(&self, caller: Caller, scope: Membership, prompt: String) -> Dispatch {
        Dispatch {
            scope, caller, invocation: self.permit.key().clone(),
            prompt: QueuedMessage {
                comments: Vec::new(),
                id: TurnId::dispatch(&uuid::Uuid::new_v4().to_string()),
                content: vec![UserContentBlock::Text { text: prompt }],
                schedule: None,
            },
        }
    }
}

pub(in crate::conversation) enum Destination {
    Append(Append),
    Reopen(Reopen),
}

pub(in crate::conversation) struct Append {
    target: Target,
    member: Option<Member>,
    route: AppendTo,
}

pub(in crate::conversation) struct Reopen {
    target: Target,
    previous: Member,
    scope: Membership,
}

fn changed(number: u64) -> String {
    format!("agent {number}'s assignment changed before it could take the message; send again")
}

fn append_id(invocation: &Invocation) -> BlockId {
    let nonce = if invocation.id.is_empty() { uuid::Uuid::new_v4().to_string() } else { invocation.id.clone() };
    AgentMessage::append_id(&invocation.job, &nonce)
}

impl Delegation {
    pub(super) async fn command(
        &self, caller: &ConversationId, call: &AgentCall,
    ) -> Result<KeyedPermit<Invocation>, String> {
        let permit = self.host.state().invocations.acquire(Invocation { job: call.job.clone(), id: call.invocation.clone() }).await;
        self.await_recovery(caller).await;
        if self.host.stopping() {
            return Err("the backend is shutting down".to_owned());
        }
        if call.job.is_empty() || call.resumed && call.invocation.is_empty() {
            return Err("the original delegation command cannot be identified".to_owned());
        }
        Ok(permit)
    }

    pub(in crate::conversation) async fn assignment_command(
        &self, caller: &ConversationId, call: &AgentCall,
    ) -> Result<Command, String> {
        let permit = self.command(caller, call).await?;
        let invocation = permit.key();
        let control = self.host.control();
        let mut previous = match control.dispatch_receipt(invocation.clone()).await.map_err(text)? {
            Some(Recorded::Dispatch(receipt)) => Some(receipt),
            Some(Recorded::Move) => return Err("this invocation already moved a conversation".to_owned()),
            None => None,
        };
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
        Ok(Command { permit, previous })
    }

    pub(in crate::conversation) async fn abort(
        &self, command: &Command, scope: Membership, caller: Caller, target: RoundId,
    ) -> Result<u64, String> {
        let stop = Stop::Command { scope, caller, target, invocation: command.permit.key().clone() };
        let ended = self.host.control().stop_rounds(stop).await.map_err(text)?;
        let named = ended.first().ok_or_else(|| "not a running target you may abort".to_owned())?;
        let number = named.member.number;
        self.apply_stops(ended).await;
        Ok(number)
    }

    pub(in crate::conversation) async fn dispatching(
        &self, id: &ConversationId, member: Option<&Member>, call: AgentCall,
    ) -> Result<Caller, String> {
        let origin = match call.origin {
            Some(origin) => origin,
            None => self.host.origin(id, call.job).await?,
        };
        Ok(Caller { conversation: id.clone(), round: member.map(|m| m.round), origin: Some(origin) })
    }

    pub(in crate::conversation) async fn spawn(&self, new: NewSubagentConversation) -> Result<Member, String> {
        let target = self.target(&new.id).await;
        let sub = match self.host.control().create_subagent_conversation(new).await.map_err(text)? {
            SubagentCreation::Created(_conv, sub) => sub,
            SubagentCreation::SpawnerEnded => {
                return Err(
                    "this subagent has already ended and cannot spawn children".to_owned(),
                );
            }
            SubagentCreation::RootUnavailable => {
                return Err("the parent conversation no longer exists".to_owned());
            }
            SubagentCreation::PoolChanged => {
                return Err(
                    "the project's worker pool workflow changed before the worker started".to_owned(),
                );
            }
            SubagentCreation::LimitReached { limit, .. } => {
                return Err(format!(
                    "subagent limit ({limit}) reached; wait for a running subagent to finish or abort one first"
                ));
            }
        };
        target.started(&sub);
        target.start_assignment(sub.round, sub.caller_id()).await;
        drop(target);
        self.host.changed(&sub);
        Ok(sub)
    }

    /// Keep the saved change and the live model on the same assignment.
    pub(in crate::conversation) async fn refresh_setup(
        &self, observed: RoundId, update: SubagentSetupUpdate,
    ) -> Result<(), String> {
        let target = self.target(&observed.conversation).await;
        self.run(async move {
            if target.host().control().refresh_setup(observed, update).await.map_err(text)? {
                // An opening tree also needs the new command revision.
                target.adopt_commands().await?;
            }
            Ok(())
        }).await
    }

    pub(in crate::conversation) async fn parent(&self, parent: &Caller) -> Result<Append, String> {
        self.await_recovery(&parent.conversation).await;
        let target = self.target(&parent.conversation).await;
        let current = target.current().await?;
        if current.as_ref().map(|p| p.round) != parent.round || current.as_ref().is_some_and(|p| !p.is_running()) {
            return Err("the assignment that asked for this work has ended".to_owned());
        }
        Ok(Append { target, member: current, route: AppendTo::Caller })
    }

    pub(in crate::conversation) async fn destination(
        &self, command: &Command, observed: &Member, caller: &ConversationId, scope: Membership,
    ) -> Result<Destination, String> {
        let id = &observed.conversation_id;
        let number = observed.number;
        self.await_recovery(id).await;
        let target = self.target(id).await;
        let now = target.current().await?.ok_or_else(|| format!("subagent #{number} no longer exists"))?;
        if now.role != observed.role || now.round != observed.round || now.is_running() != observed.is_running()
            || command.previous.as_ref().is_some_and(|p| &p.target != id || p.target_round != Some(now.round) || !now.is_running())
        {
            return Err(changed(number));
        }
        if now.is_running() {
            Ok(Destination::Append(Append { target, member: Some(now), route: AppendTo::Member(scope) }))
        } else if scope.may_direct(&now, caller) {
            Ok(Destination::Reopen(Reopen { target, previous: now, scope }))
        } else {
            Err(format!("agent {number} has ended; only its parent can go on with it"))
        }
    }

    /// Waiting for the gate must remain cancellable: a stop can hold it
    /// while waiting for the accepted action to acknowledge cancellation.
    pub(in crate::conversation) async fn admit_turn(
        &self, id: ConversationId, turn: TurnId, source: TurnSource,
    ) -> Result<ReplyAddress, String> {
        self.await_recovery(&id).await;
        if self.host.stopping() { return Err("the backend is shutting down".to_owned()) }
        self.target(&id).await.admit(turn, source).await
    }
}

impl Append {
    pub(in crate::conversation) fn number(&self) -> u64 {
        self.member.as_ref().map_or(0, |member| member.number)
    }

    pub(in crate::conversation) fn caller_id(&self) -> Option<&ConversationId> {
        self.member.as_ref()?.caller_id()
    }

    pub(in crate::conversation) async fn send(
        self, command: &Command, sender: Sender, content: &str, from: Caller,
    ) -> Result<WakeDelivery, String> {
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
        if !control.begin_append(from.clone(), invocation.clone(), to, round, self.route).await.map_err(text)? {
            return Err(changed());
        }
        let notice = AgentMessage {
            id: append_id(invocation), sender: Some(sender), recipient_id: self.target.turn().key().clone(),
            timestamp: control.now(), content, event: AgentMessageEvent::Message {}, origin: from.origin,
        };
        let receipt = self.target.append(notice).await?;
        control.finish_append(invocation.clone()).await.map_err(text)?;
        Ok(receipt)
    }
}

impl Reopen {
    pub(in crate::conversation) fn previous(&self) -> &Member { &self.previous }

    pub(in crate::conversation) async fn dispatch(
        self, command: &Command, from: Caller, message: String, max_live: Option<usize>, update: SubagentSetupUpdate,
    ) -> Result<Member, String> {
        let request = command.dispatch(from, self.scope, message);
        let control = self.target.host().control();
        let id = self.target.id();
        let number = self.previous.number;
        if self.previous.stopped {
            self.target.finish_stop().await?;
        }
        // An accepted direct action can be waiting at this same gate.
        // Don't borrow it as the first turn of a delegated assignment.
        if self.target.host().assigned(&id) || self.target.turn_goes_on() {
            return Err(changed(number));
        }
        let reopened = match control.reopen_subagent_conversation(
            self.previous.id(), Opening::Dispatch { request, role: self.previous.role.clone(), max_live, update },
        ).await.map_err(text)? {
            ReopenSubagent::Reopened(sub) => sub,
            ReopenSubagent::CallerUnavailable => return Err("the calling assignment ended or changed".to_owned()),
            ReopenSubagent::LimitReached { limit } => return Err(format!(
                "subagent limit ({limit}) reached; wait for a running subagent to finish or abort one first"
            )),
            ReopenSubagent::NotEnded => {
                return Err(format!("subagent #{number} is already running"));
            }
            ReopenSubagent::PoolChanged => {
                return Err(
                    "the project's worker pool workflow changed before the worker reopened".to_owned(),
                );
            }
        };
        self.target.profile_resolved();
        self.target.started(&reopened);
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
        let member = match source {
            TurnSource::AfterFailure(Some(failed)) => self.host().control().failed_member(id.clone(), failed)
                .await.map_err(text)?.ok_or("the failed assignment has changed")?,
            TurnSource::AfterFailure(None) => return Err("the failure has no assignment address".to_owned()),
            _ => self.current().await?.ok_or("the agent no longer exists")?,
        };
        if let TurnSource::Reply(asked) = source && !member.replies().accepts(Some(asked)) {
            self.retain_replies(&member);
            return Err("the assignment that requested the reply ended".to_owned());
        }
        if source == TurnSource::Dispatch && member.first_input.as_ref() != Some(&turn) {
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
        if member.stopped {
            self.finish_stop().await?;
        }
        let opening = match source {
            TurnSource::User | TurnSource::Wake => {
                let role = member.role.clone();
                let update = self.host().default_setup(&member).await?;
                if matches!(source, TurnSource::User) {
                    Opening::Direct { input: turn, role, update }
                } else {
                    Opening::Wake { input: turn, role, update }
                }
            }
            TurnSource::Reply(asked) => Opening::Reply { input: turn, asked },
            TurnSource::AfterFailure(Some(failed)) => Opening::AfterFailure { input: turn, failed },
            TurnSource::AfterFailure(None) | TurnSource::Dispatch | TurnSource::Continuation => {
                return Err("the assignment has ended".to_owned());
            }
        };
        let owner = self.owner.clone();
        owner.run(async move {
            let host = self.host();
            let outcome = host.control().reopen_subagent_conversation(member.id(), opening).await.map_err(text)?;
            let ReopenSubagent::Reopened(opened) = outcome else {
                return Err("the assignment or its workflow has changed".to_owned());
            };
            self.started(&opened);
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
                    None => jush_backend_database::conversation_attachments::without_files(text),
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
