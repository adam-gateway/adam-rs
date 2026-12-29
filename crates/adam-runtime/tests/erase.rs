//! `Runtime::erase_conversation` (ADR 0118) on every store: what goes, what stays, and what happens
//! while a worker still holds a run. `MemoryStore` always, PostgreSQL and MongoDB when their
//! variables are set.
#![allow(clippy::unwrap_used, clippy::expect_used)] // integration tests assert by unwrapping

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use adam_core::store::now;
use adam_core::{ClaimScope, DynStore, MemoryStore, NewRun, RunId, RunStatus};
use adam_runtime::{
    Agent, AgentError, ConversationFiles, ConversationMemory, Ctx, Inbound, Runtime, RuntimeError,
    Transition, session_conversation_id,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Notify;

async fn memory_store() -> Option<DynStore> {
    Some(Arc::new(MemoryStore::new()))
}

async fn postgres_store() -> Option<DynStore> {
    let url = adam_core::testing::test_env("ADAM_TEST_POSTGRES_URL")?;
    let store = adam_store_postgres::PgStore::connect(&url).await.unwrap();
    adam_core::Store::migrate(&store).await.unwrap();
    Some(Arc::new(store))
}

async fn mongodb_store() -> Option<DynStore> {
    let uri = adam_core::testing::test_env("ADAM_TEST_MONGODB_URI")?;
    let store = adam_store_mongodb::MongoStore::connect(&uri, "adam_test")
        .await
        .unwrap()
        .with_collection_prefix("adam_rt_erase_")
        .unwrap();
    adam_core::Store::migrate(&store).await.unwrap();
    Some(Arc::new(store))
}

/// Parks for a person's word (`{"park": true}`), finishes at once, or keeps the worker past its
/// cancel and starts a helper on its way out (`{"linger": true}`).
#[derive(Clone)]
struct Actor {
    name: String,
    helper: String,
    stepping: Arc<Notify>,
    started: Arc<AtomicBool>,
}

#[async_trait]
impl Agent for Actor {
    type State = Value;

    fn name(&self) -> &str {
        &self.name
    }

    fn init(&self, input: Inbound) -> Result<Value, AgentError> {
        Ok(input.payload)
    }

    async fn step(&self, ctx: &mut Ctx, state: Value) -> Result<Transition<Value>, AgentError> {
        if state["park"] == true {
            return Ok(Transition::Park {
                state,
                wake_at: None,
            });
        }
        if state["linger"] == true {
            self.stepping.notify_one();
            ctx.cancelled().await;
            tokio::time::sleep(Duration::from_millis(250)).await;
            let made = ctx
                .child_starter()
                .start(RunId::new(), &self.helper, input(json!({"park": true})))
                .await;
            self.started.store(made.is_ok(), Ordering::SeqCst);
        }
        Ok(Transition::Done {
            state,
            output: json!("done"),
        })
    }
}

fn input(payload: Value) -> Inbound {
    Inbound::new("start", payload)
}

struct Rig {
    store: DynStore,
    runtime: Runtime,
    main: Actor,
    /// The caller's part of every conversation id, unique to the case.
    who: String,
}

impl Rig {
    fn new(store: DynStore) -> Self {
        let id = RunId::new();
        let main = Actor {
            name: format!("main-{id}"),
            helper: format!("helper-{id}"),
            stepping: Arc::default(),
            started: Arc::default(),
        };
        let helper = Actor {
            name: main.helper.clone(),
            ..main.clone()
        };
        let runtime = Runtime::builder(store.clone())
            .agent(main.clone())
            .agent(helper)
            .poll_interval(Duration::from_millis(10))
            .cancel_poll_interval(Duration::from_millis(20))
            .build();
        Self {
            store,
            runtime,
            main,
            who: format!("alice-{id}"),
        }
    }

    fn chat(&self, name: &str) -> String {
        format!("{}:{name}", self.who)
    }

    /// A finished run as a conversation leaves behind.
    async fn finished(
        &self,
        agent: &str,
        conversation: Option<&str>,
        parent: Option<RunId>,
    ) -> RunId {
        let id = RunId::new();
        self.seed(id, agent, conversation, parent).await;
        id
    }

    async fn seed(
        &self,
        id: RunId,
        agent: &str,
        conversation: Option<&str>,
        parent: Option<RunId>,
    ) {
        let mut new = NewRun::new(agent, json!({"v": 1})).with_id(id);
        new = new.status(RunStatus::Done);
        new.conversation_id = conversation.map(str::to_owned);
        new.parent_id = parent;
        self.store.create_run(new).await.unwrap();
    }

    async fn left(&self, runs: &[RunId]) -> usize {
        let mut left = 0;
        for run in runs {
            left += usize::from(self.store.load_run(*run).await.unwrap().is_some());
        }
        left
    }

    async fn erase(&self, chat: &str) -> Result<Option<u64>, RuntimeError> {
        self.runtime
            .erase_conversation(&self.main.name, chat, None)
            .await
    }
}

async fn takes_the_conversation_and_its_helpers_and_nothing_else(store: DynStore) {
    let rig = Rig::new(store);
    let (main, helper) = (rig.main.name.as_str(), rig.main.helper.as_str());
    let chat = rig.chat("ctx1");

    let mut gone = Vec::new();
    for _ in 0..3 {
        gone.push(rig.finished(main, Some(&chat), None).await);
    }
    // A helper called once, one of its own, a session the agent opened, and one below that.
    let once = rig.finished(helper, None, Some(gone[0])).await;
    gone.push(once);
    gone.push(rig.finished(helper, None, Some(once)).await);
    let session = RunId::new();
    let in_session = session_conversation_id(&chat, session);
    rig.seed(session, helper, Some(&in_session), Some(gone[1]))
        .await;
    gone.push(session);
    let nested = RunId::new();
    let in_nested = session_conversation_id(&in_session, nested);
    rig.seed(nested, helper, Some(&in_nested), Some(session))
        .await;
    gone.push(nested);
    // A session a person opened is its own parent.
    let persons = RunId::new();
    let in_persons = session_conversation_id(&chat, persons);
    rig.seed(persons, helper, Some(&in_persons), Some(persons))
        .await;
    gone.push(persons);

    let other_chat = rig.chat("ctx10");
    let mut stays = vec![
        rig.finished(main, Some(&other_chat), None).await,
        rig.finished(main, Some(&format!("bob-{chat}")), None).await,
        rig.finished(helper, Some(&chat), None).await,
        rig.finished(helper, None, None).await,
    ];
    // Work a run of this chat started in another chat belongs to that one.
    let elsewhere = RunId::new();
    let in_elsewhere = session_conversation_id(&other_chat, elsewhere);
    rig.seed(elsewhere, helper, Some(&in_elsewhere), Some(gone[0]))
        .await;
    stays.push(elsewhere);

    assert_eq!(rig.erase(&chat).await.unwrap(), Some(gone.len() as u64));
    assert_eq!(rig.left(&gone).await, 0);
    assert_eq!(rig.left(&stays).await, stays.len());
    assert_eq!(rig.erase(&chat).await.unwrap(), Some(0), "a repeat");
    assert_eq!(rig.left(&stays).await, stays.len());
    assert!(matches!(
        rig.runtime.erase_conversation("nobody", &chat, None).await,
        Err(RuntimeError::UnknownAgent(_))
    ));
}

async fn an_erase_that_stopped_half_way_is_finished_by_the_next(store: DynStore) {
    let rig = Rig::new(store);
    let chat = rig.chat("ctx1");
    let root = rig.finished(&rig.main.name, Some(&chat), None).await;
    let once = rig.finished(&rig.main.helper, None, Some(root)).await;
    let below = rig.finished(&rig.main.helper, None, Some(once)).await;
    // The deepest go first, so this is what a crash leaves.
    assert_eq!(rig.store.erase_runs(&[below]).await.unwrap(), 1);
    assert_eq!(rig.erase(&chat).await.unwrap(), Some(2));
    assert_eq!(rig.left(&[root, once, below]).await, 0);
}

async fn a_run_that_waits_for_a_person_goes_too(store: DynStore) {
    let rig = Rig::new(store);
    let chat = rig.chat("ctx1");
    let stop = Arc::new(Notify::new());
    let (runtime, until) = (rig.runtime.clone(), stop.clone());
    let worker = tokio::spawn(async move {
        runtime
            .run_worker(async move { until.notified().await })
            .await
    });
    let run = rig
        .runtime
        .start(&rig.main.name, input(json!({"park": true})), Some(&chat))
        .await
        .unwrap();
    while rig.store.load_run(run).await.unwrap().unwrap().status != RunStatus::Parked {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(rig.erase(&chat).await.unwrap(), Some(1));
    assert_eq!(rig.left(&[run]).await, 0);
    stop.notify_one();
    worker.await.unwrap().unwrap();
}

/// The step hears its cancel, takes a while, and starts one more helper before it ends. The erase
/// waits for it, so the helper is found and goes with the rest.
async fn a_step_that_is_ending_leaves_nothing_behind(store: DynStore) {
    let rig = Rig::new(store);
    let chat = rig.chat("ctx1");
    let stop = Arc::new(Notify::new());
    let (runtime, until) = (rig.runtime.clone(), stop.clone());
    let worker = tokio::spawn(async move {
        runtime
            .run_worker(async move { until.notified().await })
            .await
    });
    let run = rig
        .runtime
        .start(&rig.main.name, input(json!({"linger": true})), Some(&chat))
        .await
        .unwrap();
    rig.main.stepping.notified().await;
    assert_eq!(rig.erase(&chat).await.unwrap(), Some(2));
    assert!(rig.main.started.load(Ordering::SeqCst), "a late helper");
    assert!(rig.store.children_of(&[run]).await.unwrap().is_empty());
    assert_eq!(rig.left(&[run]).await, 0);
    stop.notify_one();
    worker.await.unwrap().unwrap();
}

async fn a_refused_run_leaves_everything_as_it_was(store: DynStore) {
    let rig = Rig::new(store);
    let chat = rig.chat("ctx1");
    let done = rig
        .runtime
        .start(&rig.main.name, input(json!({"who": "a"})), Some(&chat))
        .await
        .unwrap();
    let asked = |view: &adam_runtime::RunView| view.state["who"] != "a";
    let answer = rig
        .runtime
        .erase_conversation(&rig.main.name, &chat, Some(&asked))
        .await;
    assert_eq!(answer.unwrap(), None);
    let kept = rig.store.load_run(done).await.unwrap().unwrap();
    assert_eq!(kept.status, RunStatus::Runnable, "not even cancelled");
    let allowed = |_: &adam_runtime::RunView| true;
    let answer = rig
        .runtime
        .erase_conversation(&rig.main.name, &chat, Some(&allowed))
        .await;
    assert_eq!(answer.unwrap(), Some(1));
}

macro_rules! on_every_store {
    ($($case:ident),+ $(,)?) => {
        on_every_store!(@in memory, memory_store; $($case),+);
        on_every_store!(@in postgres, postgres_store; $($case),+);
        on_every_store!(@in mongodb, mongodb_store; $($case),+);
    };
    (@in $module:ident, $make:ident; $($case:ident),+) => {
        mod $module {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $case() {
                if let Some(store) = super::$make().await {
                    super::$case(store).await;
                }
            })+
        }
    };
}

on_every_store!(
    takes_the_conversation_and_its_helpers_and_nothing_else,
    an_erase_that_stopped_half_way_is_finished_by_the_next,
    a_run_that_waits_for_a_person_goes_too,
    a_step_that_is_ending_leaves_nothing_behind,
    a_refused_run_leaves_everything_as_it_was,
);

/// A worker that never lets go (it died with its lease): the erase says so, nothing is erased, and
/// the call after the lease ran out ends it.
#[tokio::test(start_paused = true)]
async fn a_run_a_worker_still_holds_is_a_conflict_to_try_again() {
    let rig = Rig::new(memory_store().await.unwrap());
    let chat = rig.chat("ctx1");
    let run = rig
        .runtime
        .start(&rig.main.name, input(json!({})), Some(&chat))
        .await
        .unwrap();
    let agents = [rig.main.name.clone()];
    let hour = Duration::from_secs(3600);
    let claimed = rig
        .store
        .claim_due(&agents, "dead", ClaimScope::Any, &[], now(), hour, 1)
        .await
        .unwrap();
    assert_eq!(claimed.len(), 1);
    assert!(matches!(
        rig.erase(&chat).await,
        Err(RuntimeError::Contended(_))
    ));
    assert_eq!(rig.left(&[run]).await, 1);
    rig.store.release_lease(run, "dead").await.unwrap();
    assert_eq!(rig.erase(&chat).await.unwrap(), Some(1));
}

/// What a run keeps outside the store: it notes what it was asked, and fails while told to.
#[derive(Default)]
struct Files {
    down: AtomicBool,
    asked: tokio::sync::Mutex<Vec<(String, Vec<RunId>)>>,
}

#[async_trait]
impl ConversationFiles for Files {
    async fn erase(&self, conversation: &str, runs: &[RunId]) -> Result<(), adam_error::BoxError> {
        if self.down.load(Ordering::SeqCst) {
            return Err("the volume is away".into());
        }
        let mut runs = runs.to_vec();
        runs.sort();
        self.asked
            .lock()
            .await
            .push((conversation.to_owned(), runs));
        Ok(())
    }
}

/// The files go before the rows that say whose they are: an eraser that fails keeps every run, and
/// the next call hands it the same ones.
#[tokio::test]
async fn the_files_of_a_conversation_go_before_its_runs() {
    let mut rig = Rig::new(memory_store().await.unwrap());
    let files = Arc::new(Files::default());
    rig.runtime = Runtime::builder(rig.store.clone())
        .agent(rig.main.clone())
        .conversation_files(files.clone())
        .build();
    let chat = rig.chat("ctx1");
    let root = rig.finished(&rig.main.name, Some(&chat), None).await;
    let helper = rig.finished(&rig.main.helper, None, Some(root)).await;
    files.down.store(true, Ordering::SeqCst);
    assert!(matches!(
        rig.erase(&chat).await,
        Err(RuntimeError::Contended(_))
    ));
    assert_eq!(rig.left(&[root, helper]).await, 2, "nothing went");
    files.down.store(false, Ordering::SeqCst);
    assert_eq!(rig.erase(&chat).await.unwrap(), Some(2));
    let mut runs = vec![root, helper];
    runs.sort();
    assert_eq!(*files.asked.lock().await, [(chat.clone(), runs)]);
    assert_eq!(rig.erase(&chat).await.unwrap(), Some(0));
    assert_eq!(files.asked.lock().await.len(), 1, "nothing left to erase");
}

/// What the agent remembers: it notes what it was asked, and how many runs were left then.
struct Remembered {
    down: AtomicBool,
    asked: tokio::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl ConversationMemory for Remembered {
    async fn forget(&self, conversation: &str) -> Result<(), adam_error::BoxError> {
        if self.down.load(Ordering::SeqCst) {
            return Err("the memory is away".into());
        }
        self.asked.lock().await.push(conversation.to_owned());
        Ok(())
    }
}

/// A memory outlives the runs: it is asked after they went, again when it failed, and also for a
/// conversation with no run left. A person who may not erase never reaches it.
#[tokio::test]
async fn what_was_learned_in_a_conversation_goes_with_it_and_after_its_runs() {
    let mut rig = Rig::new(memory_store().await.unwrap());
    let memory = Arc::new(Remembered {
        down: AtomicBool::new(true),
        asked: tokio::sync::Mutex::default(),
    });
    rig.runtime = Runtime::builder(rig.store.clone())
        .agent(rig.main.clone())
        .conversation_memory(memory.clone())
        .build();
    let chat = rig.chat("ctx1");
    let root = rig
        .runtime
        .start(&rig.main.name, input(json!({})), Some(&chat))
        .await
        .unwrap();
    let refused = rig
        .runtime
        .erase_conversation(&rig.main.name, &chat, Some(&|_| false))
        .await
        .unwrap();
    assert_eq!(refused, None);
    assert!(matches!(
        rig.erase(&chat).await,
        Err(RuntimeError::Contended(_))
    ));
    assert_eq!(rig.left(&[root]).await, 0, "the runs do not wait for it");
    memory.down.store(false, Ordering::SeqCst);
    assert_eq!(rig.erase(&chat).await.unwrap(), Some(0));
    assert_eq!(*memory.asked.lock().await, [chat]);
}
