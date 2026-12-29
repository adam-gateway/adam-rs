//! Erasing one conversation (ADR 0118): every run of it, the runs of its helpers, and what the
//! store keeps for them.

use std::collections::HashSet;
use std::time::Duration;

use adam_error::BoxError;
use async_trait::async_trait;

use adam_core::{ConversationScope, RunHeader, RunId, RunQuery};

use crate::session::{
    parse_session_conversation_id, parse_timer_conversation_id, session_conversation_prefix,
};
use crate::{RunView, Runtime, RuntimeError, view_from_record};

/// How often the runs are read again before the erase gives up, and the wait between two reads
/// while a worker still holds one: five seconds in all, for a step to see its cancel and end.
const ROUNDS: usize = 50;
const WAIT: Duration = Duration::from_millis(100);
const PAGE: usize = 100;

/// What an agent keeps of its runs **outside the run store** (the files of a workspace): asked to
/// erase it when a conversation is erased. [`RuntimeBuilder::conversation_files`](crate::RuntimeBuilder::conversation_files).
#[async_trait]
pub trait ConversationFiles: Send + Sync + 'static {
    /// Erase what is kept of `runs`, every run of `conversation` and of its helpers. All of them are
    /// over and no worker holds one. **Idempotent**: a call that failed half way is made again with
    /// the same runs, because their rows go only after this said yes.
    ///
    /// # Errors
    ///
    /// Anything: the erase stops with [`RuntimeError::Contended`], nothing of the runs has gone from
    /// the store, and the caller tries again.
    async fn erase(&self, conversation: &str, runs: &[RunId]) -> Result<(), BoxError>;
}

/// What an agent **remembers** of its conversations, kept outside the run store and longer than the
/// runs: asked to forget one when it is erased.
/// [`RuntimeBuilder::conversation_memory`](crate::RuntimeBuilder::conversation_memory).
#[async_trait]
pub trait ConversationMemory: Send + Sync + 'static {
    /// Forget what was learned in `conversation`, its helpers' runs included. It is asked after the
    /// runs have gone, and also when none was left, because a memory outlives the runs.
    /// **Idempotent**: a call that failed is made again.
    ///
    /// # Errors
    ///
    /// Anything: the erase answers [`RuntimeError::Contended`], and the caller tries again.
    async fn forget(&self, conversation: &str) -> Result<(), BoxError>;
}

/// Whether a caller may erase a run of the conversation; see [`Runtime::erase_conversation`].
pub type MayErase<'a> = &'a (dyn Fn(&RunView) -> bool + Send + Sync);

impl Runtime {
    /// Erase `conversation` of `agent` and nothing else: its runs, the runs of its helpers (every
    /// session and one-shot child below it, whatever their agent), their journals, transcripts and
    /// push configurations, and the files no other run names. Returns how many runs went: 0 when
    /// nothing was left, so repeating the call is harmless.
    ///
    /// * **Open runs are cancelled first**, and nothing is erased while a worker still holds one of
    ///   the runs: a step that is ending could start another helper, which nobody would find once
    ///   the run that started it is gone.
    /// * **`may`** is asked about each run of the conversation itself before anything is cancelled
    ///   or erased; one `false` and the answer is `None`, with nothing changed. `None` asks nothing.
    /// * The runs go from the deepest helper up, so an erase that stopped half way is finished by
    ///   the next call.
    /// * A run a helper of this conversation started **in another conversation** stays: it belongs to
    ///   that one.
    ///
    /// What is not in the run store is not reached (a schedule, an export, a backup), but for two
    /// things the agent gave this process an eraser of. The files ([`ConversationFiles`]) go first,
    /// while the store still says whose they are. What it remembers ([`ConversationMemory`]) goes
    /// last, when no worker can add to it, and also when no run was left. `may` has nothing to be
    /// asked about then, so the conversation's name, which holds the caller, is what says whose it is.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::Contended`] when a worker still held a run after five seconds, or new runs
    /// kept arriving: call again. [`RuntimeError::UnknownAgent`], and the errors of the store and of
    /// [`cancel`](Self::cancel).
    #[tracing::instrument(skip_all, fields(agent))]
    pub async fn erase_conversation(
        &self,
        agent: &str,
        conversation: &str,
        may: Option<MayErase<'_>>,
    ) -> Result<Option<u64>, RuntimeError> {
        if !self.agent_names().iter().any(|name| name == agent) {
            return Err(RuntimeError::UnknownAgent(agent.to_owned()));
        }
        let mut erased = 0;
        for _ in 0..ROUNDS {
            let Some(levels) = self.runs_below(agent, conversation, may).await? else {
                return Ok(None);
            };
            if levels.is_empty() {
                if let Some(memory) = &self.inner.memory
                    && let Err(e) = memory.forget(conversation).await
                {
                    tracing::warn!(error = %adam_error::report(&*e), "cannot forget what was learned in a conversation; the next try does");
                    return Err(RuntimeError::Contended(
                        "the memory of a conversation that is being erased".to_owned(),
                    ));
                }
                return Ok(Some(erased));
            }
            let now = self.now();
            let mut busy = false;
            for run in levels.iter().flatten() {
                if !run.status.is_terminal() {
                    // Read again after the cancel: a worker may have claimed it since this read.
                    busy = true;
                    match self.cancel(run.id, "the conversation was erased").await {
                        Ok(()) | Err(RuntimeError::NotFound(_)) => {}
                        Err(e) => return Err(e),
                    }
                }
                busy |= run.lease_until.is_some_and(|until| until > now);
            }
            if busy {
                tokio::time::sleep(WAIT).await;
                continue;
            }
            if let Some(files) = &self.inner.files {
                let ids: Vec<RunId> = levels.iter().flatten().map(|run| run.id).collect();
                if let Err(e) = files.erase(conversation, &ids).await {
                    tracing::warn!(error = %adam_error::report(&*e), "cannot erase the files of a conversation; its runs stay for the next try");
                    return Err(RuntimeError::Contended(
                        "the files of a conversation that is being erased".to_owned(),
                    ));
                }
            }
            for level in levels.iter().rev() {
                let ids: Vec<RunId> = level.iter().map(|run| run.id).collect();
                erased += self.store().erase_runs(&ids).await?;
            }
        }
        Err(RuntimeError::Contended(
            "the runs of a conversation that is being erased".to_owned(),
        ))
    }

    /// The runs of `conversation` (level 0, with every session directly below it), then what they
    /// started, level by level. `None` when `may` refused one of the conversation's own.
    async fn runs_below(
        &self,
        agent: &str,
        conversation: &str,
        may: Option<MayErase<'_>>,
    ) -> Result<Option<Vec<Vec<RunHeader>>>, RuntimeError> {
        let exact = ConversationScope::Exact(conversation.to_owned());
        let Some(mut level) = self.headers(agent, exact, may).await? else {
            return Ok(None);
        };
        let agents = self.agent_names();
        let mut seen: HashSet<RunId> = level.iter().map(|run| run.id).collect();
        let mut opened: HashSet<String> = HashSet::new();
        // The sessions a person opened are their own parents, so they are found by the
        // conversation they are in and not by the run that started them.
        self.add_sessions(&agents, conversation, &mut opened, &mut seen, &mut level)
            .await?;
        let mut levels = Vec::new();
        while !level.is_empty() {
            let ids: Vec<RunId> = level.iter().map(|run| run.id).collect();
            let mut next: Vec<RunHeader> = self
                .store()
                .children_of(&ids)
                .await?
                .into_iter()
                .filter(|run| {
                    run.conversation_id
                        .as_deref()
                        .is_none_or(|id| is_below(id, conversation))
                })
                .filter(|run| seen.insert(run.id))
                .collect();
            let below: HashSet<String> = level
                .iter()
                .filter_map(|run| run.conversation_id.clone())
                .collect();
            for id in below {
                self.add_sessions(&agents, &id, &mut opened, &mut seen, &mut next)
                    .await?;
            }
            levels.push(std::mem::replace(&mut level, next));
        }
        Ok(Some(levels))
    }

    /// Add the runs of every session directly below `conversation`, once per conversation.
    async fn add_sessions(
        &self,
        agents: &[String],
        conversation: &str,
        opened: &mut HashSet<String>,
        seen: &mut HashSet<RunId>,
        into: &mut Vec<RunHeader>,
    ) -> Result<(), RuntimeError> {
        if !opened.insert(conversation.to_owned()) {
            return Ok(());
        }
        for agent in agents {
            let scope = ConversationScope::Prefix(session_conversation_prefix(conversation));
            let found = self.headers(agent, scope, None).await?;
            into.extend(
                found
                    .into_iter()
                    .flatten()
                    .filter(|run| seen.insert(run.id)),
            );
        }
        Ok(())
    }

    /// The headers (with their leases) of every run of `agent` in `scope`; `None` when `may`
    /// refused one.
    async fn headers(
        &self,
        agent: &str,
        scope: ConversationScope,
        may: Option<MayErase<'_>>,
    ) -> Result<Option<Vec<RunHeader>>, RuntimeError> {
        let mut query = RunQuery::new(agent, scope, PAGE);
        let mut found = Vec::new();
        loop {
            let page = self.store().list_runs(&query).await?;
            let full = page.len() == PAGE;
            query.after = page.last().map(|run| (run.updated_at, run.id));
            for run in page {
                let id = run.id;
                if let Some(may) = may
                    && !may(&view_from_record(run, false)?)
                {
                    return Ok(None);
                }
                found.extend(self.store().run_header(id).await?);
            }
            if !full {
                return Ok(Some(found));
            }
        }
    }
}

/// Whether `id` is a session's or a timer's conversation somewhere below `conversation`.
fn is_below(id: &str, conversation: &str) -> bool {
    let mut id = id.to_owned();
    while let Some(parent) = parse_session_conversation_id(&id)
        .map(|(parent, _)| parent)
        .or_else(|| parse_timer_conversation_id(&id))
    {
        if parent == conversation {
            return true;
        }
        id = parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_conversation_id;

    #[test]
    fn a_conversation_is_below_the_one_its_id_names_and_no_other() {
        let one = session_conversation_id("alice:ctx1", RunId::new());
        let nested = session_conversation_id(&one, RunId::new());
        assert!(is_below(&one, "alice:ctx1"));
        assert!(is_below(&nested, "alice:ctx1"));
        assert!(is_below(&nested, &one));
        assert!(!is_below("alice:ctx1", "alice:ctx1"));
        assert!(!is_below(&one, "alice:ctx10"));
        assert!(!is_below(&one, "bob:ctx1"));
        assert!(!is_below(&one, &nested));
    }
}
