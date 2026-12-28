//! `context-erase/v1` on the A2A backend (ADR 0118): a caller has one context of theirs erased. Who
//! may, what is refused, and that nothing else goes. What the erase itself reaches is tested in
//! `adam-runtime` (`tests/erase.rs`), on every store.
#![allow(clippy::unwrap_used, clippy::expect_used)] // integration tests assert by unwrapping

use std::collections::HashMap;
use std::sync::Arc;

use a2a::{Message, Part, Role, TaskState};
use adam_a2a::{BackendError, CONTEXT_ERASE_EXTENSION, Caller, IDENTITY_EXTENSION, TaskBackend};
use adam_a2a_runtime::RuntimeTaskBackend;
use adam_core::{MemoryStore, RunId};
use adam_llm_agent::LlmAgent;
use adam_model::{DynModel, MockModel};
use adam_person::testkit::{ManualClock, Minter, StaticKeys, claims};
use adam_person::{PersonGate, PersonMode, Project, ProjectRole};
use adam_runtime::{BroadcastSink, Runtime};
use serde_json::{Value, json};

const ISS: &str = "https://orchestrator.example.test";
const AUD: &str = "https://agent.example.test/.well-known/agent-card.json";
const IAT: i64 = 1_800_000_000;

fn minter() -> Minter {
    Minter::new("k1", std::array::from_fn(|i| u8::try_from(i).unwrap()))
}

fn caller(subject: &str) -> Caller {
    Caller::new(subject).with_extensions([CONTEXT_ERASE_EXTENSION, IDENTITY_EXTENSION])
}

/// Who a message is sent for, and in which project.
#[derive(Clone, Copy)]
struct Person(&'static str, Option<&'static str>);

fn message(entry: Option<Value>, person: Option<Person>) -> Message {
    let mut message = Message::new(Role::User, vec![Part::text("hi")]);
    message.message_id = format!("m-{}", RunId::new());
    let mut metadata = HashMap::new();
    metadata.extend(entry.map(|entry| (CONTEXT_ERASE_EXTENSION.to_owned(), entry)));
    if let Some(Person(sub, project)) = person {
        let mut claims = claims(ISS, AUD, sub, "thread-1", &message.message_id, IAT, 300);
        claims.project = project.map(|id| Project {
            id: id.to_owned(),
            role: ProjectRole::Member,
            memory: None,
        });
        let assertion = json!({ "assertion": minter().mint(&claims) });
        metadata.insert(IDENTITY_EXTENSION.to_owned(), assertion);
    }
    message.metadata = Some(metadata);
    message
}

struct Rig(RuntimeTaskBackend);

impl Rig {
    /// No worker runs, so a task stays as it was submitted until it is erased.
    fn new(on: bool, gate: bool) -> Self {
        let model: DynModel = Arc::new(MockModel::new());
        let events = BroadcastSink::default();
        let runtime = Runtime::builder(Arc::new(MemoryStore::new()))
            .agent(LlmAgent::builder("scribe", model, "m").build())
            .event_sink(events.clone())
            .build();
        let mut backend = RuntimeTaskBackend::new(runtime, events, "scribe".to_owned());
        if gate {
            backend = backend.with_person_gate(Arc::new(PersonGate::with_clock(
                PersonMode::Optional,
                ISS,
                AUD,
                Arc::new(StaticKeys::new(minter().key_set())),
                ManualClock::at(IAT + 10),
            )));
        }
        if on {
            backend = backend.with_context_erase();
        }
        Self(backend)
    }

    /// A task of `subject` in `context`; its id.
    async fn task(&self, subject: &str, context: &str, person: Option<Person>) -> String {
        let context = Some(context.to_owned());
        let sent = self
            .0
            .submit(caller(subject), message(None, person), None, context);
        sent.await.unwrap().id
    }

    async fn has(&self, subject: &str, task: &str) -> bool {
        self.0.get(&caller(subject), task).await.unwrap().is_some()
    }

    async fn erase(
        &self,
        subject: &str,
        context: &str,
        person: Option<Person>,
    ) -> Result<u64, BackendError> {
        let message = message(Some(json!({"op": "erase"})), person);
        let context = Some(context.to_owned());
        let task = self
            .0
            .submit(caller(subject), message, None, context.clone())
            .await?;
        assert_eq!(task.status.state, TaskState::Completed);
        assert_eq!(Some(task.context_id), context);
        let artifact = &task.artifacts.unwrap()[0];
        assert_eq!(artifact.name.as_deref(), Some("context-erase"));
        let data = serde_json::to_value(&artifact.parts[0]).unwrap()["data"].clone();
        Ok(data["erased"].as_u64().unwrap())
    }
}

fn refused(answer: Result<u64, BackendError>) -> String {
    match answer {
        Err(BackendError::InvalidParams(text)) => text,
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test]
async fn a_caller_erases_one_context_of_theirs_and_nothing_else() {
    let rig = Rig::new(true, false);
    let gone = rig.task("alice", "ctx1", None).await;
    let other_context = rig.task("alice", "ctx10", None).await;
    let bobs = rig.task("bob", "ctx1", None).await;

    // Another caller's context is one that does not exist.
    assert_eq!(rig.erase("mallory", "ctx1", None).await.unwrap(), 0);
    assert!(rig.has("alice", &gone).await);

    assert_eq!(rig.erase("alice", "ctx1", None).await.unwrap(), 1);
    assert!(!rig.has("alice", &gone).await);
    assert!(rig.has("alice", &other_context).await);
    assert!(rig.has("bob", &bobs).await);
    assert_eq!(rig.erase("alice", "ctx1", None).await.unwrap(), 0, "again");
}

#[tokio::test]
async fn a_verified_persons_context_goes_for_them_and_for_their_project_only() {
    let rig = Rig::new(true, true);
    let (ann, ben) = (Person("ann", None), Person("ben", None));
    let task = rig.task("server", "ctx1", Some(ann)).await;
    refused(rig.erase("server", "ctx1", Some(ben)).await);
    refused(rig.erase("server", "ctx1", None).await);
    refused(
        rig.erase("server", "ctx1", Some(Person("ann", Some("p1"))))
            .await,
    );
    assert!(rig.has("server", &task).await, "a refusal touches nothing");
    assert_eq!(rig.erase("server", "ctx1", Some(ann)).await.unwrap(), 1);

    rig.task("server", "ctx2", Some(Person("ann", Some("p1"))))
        .await;
    refused(
        rig.erase("server", "ctx2", Some(Person("ben", Some("p2"))))
            .await,
    );
    let member = Some(Person("ben", Some("p1")));
    assert_eq!(rig.erase("server", "ctx2", member).await.unwrap(), 1);

    // A task that names nobody is the caller's to erase, as it is to go on with.
    rig.task("server", "ctx3", None).await;
    assert_eq!(rig.erase("server", "ctx3", None).await.unwrap(), 1);
}

#[tokio::test]
async fn a_call_that_cannot_be_honoured_is_refused_and_never_read_as_a_message() {
    let call = || message(Some(json!({"op": "erase"})), None);
    let ctx = || Some("ctx1".to_owned());

    let off = Rig::new(false, false);
    let task = off.task("alice", "ctx1", None).await;
    assert!(refused(off.erase("alice", "ctx1", None).await).contains("not enabled"));
    assert!(off.has("alice", &task).await);

    let rig = Rig::new(true, false);
    let task = rig.task("alice", "ctx1", None).await;
    let submit = |who: Caller, message: Message, task: Option<String>, context: Option<String>| async {
        let answer = rig.0.submit(who, message, task, context).await;
        refused(answer.map(|_| 0))
    };
    let plain = Caller::new("alice");
    assert!(
        submit(plain, call(), None, ctx())
            .await
            .contains("not activated")
    );
    let anonymous = Caller::anonymous().with_extensions([CONTEXT_ERASE_EXTENSION]);
    assert!(
        submit(anonymous, call(), None, ctx())
            .await
            .contains("authenticated")
    );
    submit(caller("alice"), call(), Some(task.clone()), ctx()).await;
    submit(caller("alice"), call(), None, None).await;
    submit(caller("alice"), call(), None, Some(String::new())).await;
    for entry in [
        json!({}),
        json!("erase"),
        json!({"op": "list"}),
        json!({"op": "erase", "contextId": "ctx2"}),
        json!({"op": "erase", "all": true}),
    ] {
        submit(caller("alice"), message(Some(entry), None), None, ctx()).await;
    }
    assert!(rig.has("alice", &task).await);
}
