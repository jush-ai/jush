//! A command may take many member gates, but can never wait for a
//! second member. Prepare profiles outside the reservations. From commit
//! to publication only the new role may admit work, even on a lost RPC.

use jush_agent_tools::AgentCall;
use jush_backend_database::delegation::roles::{Prepared, Refusal, Request, home_project};
use jush_backend_device_access::root_of;
use jush_shared_types::{AgentMoved, ConversationId, MoveRef, MoveTo};

use super::{Delegation, Target, text};
use super::super::delegation_host::RoleHold;

pub(in crate::conversation) struct Reservations(Vec<(Target, RoleHold)>);

impl Reservations {
    pub(in crate::conversation) async fn check(&self) -> Result<Vec<(ConversationId, jush_shared_types::BlockId)>, Refusal> {
        let mut failures = Vec::new();
        for (target, _) in &self.0 {
            if let Some(error) = target.settled().await? { failures.push((target.id(), error)); }
        }
        Ok(failures)
    }

    pub(in crate::conversation) fn changed(&mut self) {
        for (target, hold) in &mut self.0 { target.changed_role(hold); }
    }
}

impl Delegation {
    pub(in crate::conversation) async fn refresh_roles(
        &self, ids: Vec<ConversationId>, project: Option<jush_shared_types::ProjectId>,
    ) {
        self.host.refresh_roles(ids, project).await;
    }

    pub(in crate::conversation) fn reserve_roles<'a>(
        &self, ids: impl Iterator<Item = &'a ConversationId>,
    ) -> Result<Reservations, Refusal> {
        let state = self.host.state();
        let mut held = Vec::new();
        for id in ids {
            if !state.ready.get() || state.recovering.borrow().contains_key(id) { return Err(Refusal::Busy) }
            let permit = state.members.try_acquire(root_of(id)).ok_or(Refusal::Busy)?;
            let target = Target { owner: self.clone(), permit };
            let hold = target.reserve_role()?;
            held.push((target, hold));
        }
        Ok(Reservations(held))
    }

    pub(in crate::conversation) async fn move_role(
        &self, actor: ConversationId, call: AgentCall, subject: MoveRef, destination: MoveTo,
    ) -> Result<AgentMoved, String> {
        let command = self.command(&actor, &call).await.map_err(|_| text(Refusal::Unavailable))?;
        let request = Request {
            owner: self.host.user().clone(), actor, invocation: command.key().clone(),
            turn: call.turn.ok_or_else(|| text(Refusal::Unavailable))?, subject, destination, resumed: call.resumed,
        };
        let db = self.host.control();
        let plan = match db.plan_role(request).await.map_err(text)? {
            Prepared::Replay(result) => return Ok(result),
            Prepared::Apply(plan) => plan,
        };
        let setup = self.host.role_setup(&plan).await?;
        if !plan.changed { return db.move_role(plan, None, Vec::new()).await.map_err(text) }
        let project = home_project(&plan.actor).cloned();
        let mut refresh: Vec<_> = plan.refresh().cloned().collect();
        refresh.sort();
        refresh.dedup();
        let lifecycle = self.host.lifecycle().map_err(text)?;
        let pool = project.as_ref().map(|id| self.host.pool_gate(id)).transpose().map_err(text)?;
        let mut held = self.reserve_roles(plan.affected()).map_err(text)?;
        let failures = held.check().await.map_err(text)?;
        let result = db.move_role(plan, setup, failures).await.map_err(text)?;
        held.changed();
        drop((pool, lifecycle));
        self.refresh_roles(refresh, project).await;
        Ok(result)
    }
}
