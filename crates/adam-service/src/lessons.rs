//! [`with_lessons_erased`]: a conversation that is erased takes the lessons learned in it along
//! (`context-erase/v1`, ADR 0118).

use std::sync::Arc;

use adam_error::BoxError;
use adam_memory::DynSiMemory;
use adam_runtime::ConversationMemory;
use async_trait::async_trait;

use crate::Agents;

/// `agents` whose erased conversations are also forgotten by `l1`, in every scope it holds.
///
/// `None` is an L1 this process should hold and could not open: lessons may be in it, so an erase is
/// then refused as one to try again. A process that holds no L1 does not call this.
///
/// The L2 lessons and their evidence are not reached: a lesson there was judged over several
/// conversations and names none.
#[must_use]
pub fn with_lessons_erased(mut agents: Agents, l1: Option<DynSiMemory>) -> Agents {
    let memory = Arc::new(Lessons(l1));
    let register = std::mem::replace(&mut agents.register, Box::new(|builder| builder));
    agents.register = Box::new(move |builder| register(builder).conversation_memory(memory));
    agents
}

struct Lessons(Option<DynSiMemory>);

#[async_trait]
impl ConversationMemory for Lessons {
    /// One scope that fails does not keep the others: the first error is the answer, at the end.
    async fn forget(&self, conversation: &str) -> Result<(), BoxError> {
        let Some(l1) = &self.0 else {
            return Err("the self-improvement memory was not opened at start".into());
        };
        let (mut gone, mut failed) = (0, None);
        for scope in l1.scopes().await? {
            match l1.forget_conversation(&scope, conversation).await {
                Ok(attempts) => gone += attempts,
                Err(error) => failed = failed.or(Some(error)),
            }
        }
        if gone > 0 {
            tracing::info!(
                attempts = gone,
                "lessons of an erased conversation were forgotten"
            );
        }
        failed.map_or(Ok(()), |error| Err(error.into()))
    }
}

#[cfg(test)]
mod tests {
    use adam_core::RunId;
    use adam_memory::{
        AttemptDraft, AttemptId, FolderSiMemory, Place, Provenance, Reader, Scope, Scrubber,
        Settings, SiMemory,
    };

    use super::*;

    fn draft(root_cause: &str, id: &str, conversation: &str) -> AttemptDraft {
        let provenance = Provenance::new(RunId::new(), conversation);
        AttemptDraft::new(root_cause, AttemptId::new(id), provenance).remedy("wait")
    }

    #[tokio::test]
    async fn every_scope_is_asked_also_after_one_that_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::new(Scrubber::new(str::to_owned));
        let l1 = Arc::new(FolderSiMemory::open(dir.path(), settings).unwrap());
        let scopes = ["ada", "bob"].map(|who| Scope::of(&Reader::new(who), &Place::Person));
        for scope in &scopes {
            l1.record(scope, draft("a", "1", "server:gone"))
                .await
                .unwrap();
            l1.record(scope, draft("b", "2", "server:kept"))
                .await
                .unwrap();
        }
        let lessons = Lessons(Some(l1.clone()));
        // A damaged file in the first scope the memory lists; a readable one is beside it.
        let first = l1.scopes().await.unwrap().remove(0);
        let damaged = dir
            .path()
            .read_dir()
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .find_map(|path| {
                let mut files = path.read_dir().unwrap().map(|file| file.unwrap().path());
                let text = files
                    .next()
                    .map(|file| (std::fs::read_to_string(&file).unwrap(), path));
                text.filter(|(text, _)| {
                    let stored: serde_json::Value = serde_json::from_str(text).unwrap();
                    stored["scope"] == serde_json::to_value(&first).unwrap()
                })
            })
            .unwrap()
            .1
            .join("damaged.json");
        std::fs::write(&damaged, "{").unwrap();
        assert!(lessons.forget("server:gone").await.is_err());
        std::fs::remove_file(&damaged).unwrap();
        for scope in &scopes {
            let left = l1.recall(scope).await.unwrap();
            assert_eq!(left.len(), 1, "gone, though the first scope failed");
            assert_eq!(left[0].root_cause, "b");
        }
        lessons.forget("server:gone").await.unwrap();
    }

    #[tokio::test]
    async fn a_memory_that_did_not_open_refuses_the_erase() {
        assert!(Lessons(None).forget("server:gone").await.is_err());
    }
}
