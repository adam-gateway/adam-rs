//! `compaction/v1` on the A2A backend (ADR 0119): a message that activated the extension says when
//! its conversation is summarised, and it reaches the run as its context; a word it does not take is
//! refused before anything is written; a message whose request did not activate it says nothing.
#![allow(clippy::unwrap_used, clippy::expect_used)] // integration tests assert by unwrapping

use std::collections::HashMap;
use std::sync::Arc;

use a2a::{Message, Part, Role, Task};
use adam_a2a::{BackendError, COMPACTION_EXTENSION, Caller, TaskBackend as _};
use adam_a2a_runtime::{CONTEXT_COMPACTION, RuntimeTaskBackend, task_id_for};
use adam_core::{DynStore, MemoryStore, RunId};
use adam_llm_agent::LlmAgent;
use adam_model::MockModel;
use adam_runtime::{BroadcastSink, Runtime};
use serde_json::{Value, json};

const AGENT: &str = "writer";

fn rig() -> (Runtime, RuntimeTaskBackend) {
    let store: DynStore = Arc::new(MemoryStore::new());
    let events = BroadcastSink::default();
    let runtime = Runtime::builder(store)
        .agent(LlmAgent::builder(AGENT, Arc::new(MockModel::new()), "own").build())
        .event_sink(events.clone())
        .build();
    let backend = RuntimeTaskBackend::new(runtime.clone(), events, AGENT);
    (runtime, backend)
}

fn naming(id: &str, entry: Value) -> Message {
    let mut message = Message::new(Role::User, vec![Part::text("go")]);
    message.message_id = id.into();
    message.metadata = Some(HashMap::from([(COMPACTION_EXTENSION.to_owned(), entry)]));
    message
}

async fn context_of(runtime: &Runtime, task: &Task) -> Value {
    let run = RunId(task.id.parse().unwrap());
    let state = runtime.view(run).await.unwrap().unwrap().state;
    state["context"][CONTEXT_COMPACTION].clone()
}

#[tokio::test]
async fn an_activated_message_says_when_and_a_plain_one_says_nothing() {
    let (runtime, backend) = rig();
    let caller = Caller::new("token");
    let asking = caller.clone().with_extensions([COMPACTION_EXTENSION]);
    for (id, who, word, expected) in [
        ("m-0", &asking, "early", json!({"when": "early"})),
        ("m-1", &asking, "default", Value::Null),
        ("m-2", &caller, "early", Value::Null),
    ] {
        let task = backend
            .submit(who.clone(), naming(id, json!({"when": word})), None, None)
            .await
            .unwrap();
        assert_eq!(context_of(&runtime, &task).await, expected, "{id}");
    }
}

#[tokio::test]
async fn a_word_it_does_not_take_is_refused_and_writes_nothing() {
    let (runtime, backend) = rig();
    let asking = Caller::new("token").with_extensions([COMPACTION_EXTENSION]);
    let error = backend
        .submit(asking, naming("m-0", json!({"when": "never"})), None, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, BackendError::InvalidParams(m) if m.contains("early, normal, late or default")),
        "{error:?}"
    );
    let run = task_id_for(AGENT, "token", None, "m-0");
    assert!(runtime.view(run).await.unwrap().is_none());
}
