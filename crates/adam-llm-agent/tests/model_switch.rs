//! A run that goes on at another model, gateway or wire (ADR 0097, decision 5, amended 2026-11-29):
//! the switch is found against the last call, the person is told what it costs before the call,
//! the run waits for a yes by default (`MODEL_SWITCH_CONFIRM=on`), a refusal keeps the old binding
//! when it can, and every switch is a journal record. A scripted `MockModel`, a real `Runtime`.
#![allow(clippy::unwrap_used, clippy::expect_used)] // integration tests assert by unwrapping

use std::sync::Arc;
use std::time::{Duration, Instant};

use adam_core::{DynStore, MemoryStore, RunId, RunStatus};
use adam_llm_agent::switch::{SwitchDecision, SwitchKind, SwitchOrigin};
use adam_llm_agent::{
    AnswerCheck, Conversation, LlmAgent, LlmAgentBuilder, MODEL_CONTEXT_KEY, ModelBinding,
    PendingWait, Tool, ToolCtx, ToolError, ToolOutput, user_message,
};
use adam_model::{
    DynModel, MockModel, ModelClient, ModelDelta, ModelError, ModelRequest, ModelResponse,
    SwitchConfirm, ToolCall, ToolSpec, Wire,
};
use adam_runtime::{
    CollectingSink, Inbound, ManualClock, RetryPolicy, RunEvent, RunView, Runtime, StepState,
};
use async_trait::async_trait;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tokio::sync::{Mutex, oneshot};

const BASE: &str = "big-model";
const LITE: &str = "lite-model";

/// Asks "which?" and takes any answer.
struct Ask;

#[async_trait]
impl Tool for Ask {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ask".into(),
            description: "Ask which.".into(),
            parameters: json!({"type": "object"}),
        }
    }

    fn asks_user(&self) -> bool {
        true
    }

    async fn call(&self, _ctx: &ToolCtx, _args: Value) -> Result<ToolOutput, ToolError> {
        Err(ToolError::needs_input("which?"))
    }

    fn read_answer(&self, _: &str, _: &Value, _: Option<&Value>, _: &Value) -> AnswerCheck {
        AnswerCheck::Accept
    }
}

/// The mock, with a note, at each call, of how many switch notices the sink already held: the
/// proof that the warning precedes the call.
struct Watching {
    inner: Arc<MockModel>,
    sink: CollectingSink,
    notices_seen: Mutex<Vec<(String, bool)>>,
}

impl Watching {
    async fn note(&self, req: &ModelRequest) {
        let notices = self
            .sink
            .events()
            .iter()
            .filter(|e| matches!(&e.event, RunEvent::Step(s) if s.id.starts_with("switch:") && !s.id.ends_with(":decided")))
            .count();
        self.notices_seen
            .lock()
            .await
            .push((req.model.clone(), notices > 0));
    }
}

#[async_trait]
impl ModelClient for Watching {
    async fn complete(&self, req: ModelRequest) -> Result<ModelResponse, ModelError> {
        self.note(&req).await;
        self.inner.complete(req).await
    }

    async fn stream(
        &self,
        req: ModelRequest,
    ) -> Result<BoxStream<'static, Result<ModelDelta, ModelError>>, ModelError> {
        self.note(&req).await;
        self.inner.stream(req).await
    }

    fn wire(&self) -> Wire {
        self.inner.wire()
    }

    fn endpoint(&self) -> Option<&str> {
        self.inner.endpoint()
    }

    fn context_window(&self, model: &str) -> Option<u64> {
        self.inner.context_window(model)
    }
}

struct Rig {
    mock: Arc<MockModel>,
    watch: Arc<Watching>,
    sink: CollectingSink,
    store: DynStore,
    rt: Runtime,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<tokio::task::JoinHandle<()>>,
}

fn lite() -> ModelBinding {
    ModelBinding::new(LITE, 2048)
}

impl Rig {
    fn with(
        mock: MockModel,
        store: DynStore,
        sink: CollectingSink,
        configure: impl FnOnce(LlmAgentBuilder) -> LlmAgentBuilder,
    ) -> Self {
        let mock = Arc::new(mock);
        let watch = Arc::new(Watching {
            inner: mock.clone(),
            sink: sink.clone(),
            notices_seen: Mutex::new(Vec::new()),
        });
        let model: DynModel = watch.clone();
        let agent: LlmAgent = configure(LlmAgent::builder("llm", model, BASE).tool(Ask)).build();
        let rt = Runtime::builder(store.clone())
            .clock(ManualClock::new())
            .event_sink(sink.clone())
            .worker_id("w")
            .poll_interval(Duration::from_millis(10))
            .lease_ttl(Duration::from_secs(10))
            .retry(RetryPolicy::new(3).with_backoff(Duration::ZERO, Duration::ZERO))
            .agent(agent)
            .build();
        let (stop, rx) = oneshot::channel::<()>();
        let worker_rt = rt.clone();
        let worker = tokio::spawn(async move {
            worker_rt
                .run_worker(async {
                    let _ = rx.await;
                })
                .await
                .expect("worker result");
        });
        Self {
            mock,
            watch,
            sink,
            store,
            rt,
            stop: Some(stop),
            worker: Some(worker),
        }
    }

    fn new(configure: impl FnOnce(LlmAgentBuilder) -> LlmAgentBuilder) -> Self {
        Self::with(
            MockModel::new(),
            Arc::new(MemoryStore::new()),
            CollectingSink::new(),
            configure,
        )
    }

    async fn start(&self) -> RunId {
        self.rt
            .start("llm", user_message("go"), None)
            .await
            .expect("start")
    }

    async fn until(&self, run: RunId, what: &str, ok: impl Fn(&RunView) -> bool) -> RunView {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let view = self.rt.view(run).await.expect("view").expect("run exists");
            if ok(&view) {
                return view;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; last view: {view:#?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn status(&self, run: RunId, status: RunStatus) -> RunView {
        self.until(run, &format!("{status:?}"), |v| v.status == status)
            .await
    }

    /// Parked on the question of the tool, or of a switch (`tool`).
    async fn parked_on(&self, run: RunId, tool: &'static str) -> Conversation {
        self.until(run, tool, |v| {
            let head: Conversation = serde_json::from_value(v.state.clone()).unwrap();
            v.waiting
                && matches!(&head.pending_wait, Some(PendingWait::Question(q)) if q.tool == tool)
        })
        .await;
        self.state(run).await
    }

    async fn state(&self, run: RunId) -> Conversation {
        let state = self.rt.state(run).await.expect("state").expect("the run");
        serde_json::from_value(state).expect("a Conversation")
    }

    async fn journal_names(&self, run: RunId) -> Vec<String> {
        self.store
            .journal_list(run)
            .await
            .expect("journal")
            .into_iter()
            .map(|e| e.name)
            .collect()
    }

    /// The answer to the tool's question, which may pick a model for the rest of the run.
    async fn answer_with_pick(&self, run: RunId, alias: &str) {
        self.deliver_pick(run, "pick", json!({ "model": alias }))
            .await;
    }

    async fn deliver_pick(&self, run: RunId, id: &str, pick: Value) {
        let payload = json!({"text": "ok", "context": {MODEL_CONTEXT_KEY: pick}});
        self.rt
            .deliver(run, Inbound::new("message", payload).with_id(id))
            .await
            .unwrap();
    }

    async fn say(&self, run: RunId, id: &str, text: &str) {
        self.rt
            .deliver(
                run,
                Inbound::new("message", json!({ "text": text })).with_id(id),
            )
            .await
            .unwrap();
    }

    fn switch_steps(&self, run: RunId) -> Vec<(String, StepState)> {
        self.sink
            .events_for(run)
            .into_iter()
            .filter_map(|e| match e {
                RunEvent::Step(s) if s.id.starts_with("switch:") => Some((s.id, s.state)),
                _ => None,
            })
            .collect()
    }

    /// Stop the worker, keeping the runtime and the store.
    async fn pause(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take() {
            worker.await.expect("worker task");
        }
    }

    /// A new worker over the same runtime.
    fn resume(&mut self) {
        let (stop, rx) = oneshot::channel::<()>();
        let worker_rt = self.rt.clone();
        self.stop = Some(stop);
        self.worker = Some(tokio::spawn(async move {
            worker_rt
                .run_worker(async {
                    let _ = rx.await;
                })
                .await
                .expect("worker result");
        }));
    }

    async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take() {
            tokio::time::timeout(Duration::from_secs(10), worker)
                .await
                .expect("worker stops in time")
                .expect("worker task");
        }
    }
}

fn ask_call() -> Vec<ToolCall> {
    vec![ToolCall {
        id: "c1".into(),
        name: "ask".into(),
        arguments: json!({}),
        ..Default::default()
    }]
}

fn models(requests: &[ModelRequest]) -> Vec<&str> {
    requests.iter().map(|r| r.model.as_str()).collect()
}

/// A run on `BASE` that has made one call and asks "which?", with `mock` ready for the rest.
async fn asking(rig: &Rig) -> RunId {
    rig.mock.push_tool_calls(ask_call());
    let run = rig.start().await;
    rig.parked_on(run, "ask").await;
    run
}

/// Another model on the same gateway: by default the run tells the person what it costs and waits;
/// no model is called until the person says yes, and the switch is in the journal and the state.
#[tokio::test]
async fn another_model_waits_for_a_yes_and_the_warning_precedes_the_call() {
    let rig = Rig::new(|b| b.model_choices(vec![lite()]));
    let run = asking(&rig).await;
    rig.mock.push_text("answered on the new model");
    rig.answer_with_pick(run, LITE).await;

    let state = rig.parked_on(run, "adam.model-switch").await;
    assert_eq!(rig.mock.requests().len(), 1, "no call before the decision");
    let Some(PendingWait::Question(q)) = &state.pending_wait else {
        panic!("{:?}", state.pending_wait);
    };
    for part in [BASE, LITE, "full price", "Answer yes"] {
        assert!(q.question.contains(part), "{part}: {}", q.question);
    }
    assert_eq!(
        rig.switch_steps(run),
        [("switch:1:0".to_owned(), StepState::Waiting)]
    );
    assert!(rig.sink.events_for(run).iter().any(|e| matches!(
        e,
        RunEvent::Custom { kind, payload }
            if kind == "input_required" && payload["call_id"] == "switch:1:0"
    )));
    let pending = state.pending_switch.expect("the pending switch");
    assert_eq!(pending.record.kind, SwitchKind::Model);
    assert_eq!(pending.record.origin, SwitchOrigin::Pick);
    assert_eq!(pending.record.decision, SwitchDecision::Asked);

    rig.say(run, "yes", "yes").await;
    rig.status(run, RunStatus::Done).await;
    assert_eq!(models(&rig.mock.requests()), [BASE, LITE]);
    let state = rig.state(run).await;
    assert_eq!(state.switches.len(), 1);
    assert_eq!(state.switches[0].decision, SwitchDecision::Confirmed);
    assert_eq!(state.last_call.unwrap().binding.model, LITE);
    let names = rig.journal_names(run).await;
    assert!(names.contains(&"switch:1:0".to_owned()), "{names:?}");
    assert!(
        names.contains(&"switch:1:0:decided".to_owned()),
        "{names:?}"
    );
    assert_eq!(
        rig.watch.notices_seen.lock().await.clone(),
        [(BASE.to_owned(), false), (LITE.to_owned(), true)],
        "the notice was out before the second call"
    );
    rig.stop().await;
}

/// Any answer but yes keeps the old model: the run goes on on it, and says so.
#[tokio::test]
async fn a_no_keeps_the_old_model() {
    let rig = Rig::new(|b| b.model_choices(vec![lite()]));
    let run = asking(&rig).await;
    rig.mock.push_text("still on the old model");
    rig.answer_with_pick(run, LITE).await;
    rig.parked_on(run, "adam.model-switch").await;
    rig.say(run, "no", "no thanks").await;
    rig.status(run, RunStatus::Done).await;
    assert_eq!(models(&rig.mock.requests()), [BASE, BASE]);
    let state = rig.state(run).await;
    assert_eq!(state.switches[0].decision, SwitchDecision::Declined);
    assert_eq!(state.last_call.unwrap().binding.model, BASE);
    assert_eq!(
        rig.switch_steps(run).last(),
        Some(&("switch:1:0".to_owned(), StepState::Failed))
    );
    rig.stop().await;
}

/// The question is a set with a yes and a no (`questions/v1`), and the option chosen decides: an answer that comes as data
/// has no words of the person's, and one to another set decides nothing.
#[tokio::test]
async fn the_question_is_a_yes_or_a_no_and_the_option_decides() {
    for (option, decision, model) in [
        ("yes", SwitchDecision::Confirmed, LITE),
        ("no", SwitchDecision::Declined, BASE),
    ] {
        let rig = Rig::new(|b| b.model_choices(vec![lite()]));
        let run = asking(&rig).await;
        rig.mock.push_text("answered");
        rig.answer_with_pick(run, LITE).await;
        let state = rig.parked_on(run, "adam.model-switch").await;
        let Some(PendingWait::Question(q)) = state.pending_wait else {
            panic!("no question");
        };
        let set = q.ui.expect("a set");
        assert_eq!(set["questions"][0]["options"][0]["id"], "yes");
        assert_eq!(set["questions"][0]["options"][1]["id"], "no");
        let say = async |id: &str, ask: &Value, option: &str| {
            let payload = json!({
                "text": "The person answered the questions.",
                "questionsAnswer": {"askId": ask, "answers": [{"id": "switch", "choices": [option]}]},
            });
            rig.rt
                .deliver(run, Inbound::new("message", payload).with_id(id))
                .await
                .unwrap();
        };
        say("stranger", &json!("ask-c1"), "yes").await;
        rig.until(run, "the stranger is read", |v| {
            v.waiting && v.state["read_ids"].to_string().contains("stranger")
        })
        .await;
        rig.parked_on(run, "adam.model-switch").await;
        say("answer", &set["askId"], option).await;
        rig.status(run, RunStatus::Done).await;
        assert_eq!(models(&rig.mock.requests()), [BASE, model]);
        assert_eq!(rig.state(run).await.switches[0].decision, decision);
        rig.stop().await;
    }
}

/// `off` tells and goes on: the notice is out before the call, and nothing waits.
#[tokio::test]
async fn off_warns_and_goes_on() {
    let rig = Rig::new(|b| {
        b.model_choices(vec![lite()])
            .model_switch_confirm(SwitchConfirm::Off)
    });
    let run = asking(&rig).await;
    rig.mock.push_text("done");
    rig.answer_with_pick(run, LITE).await;
    rig.status(run, RunStatus::Done).await;
    assert_eq!(models(&rig.mock.requests()), [BASE, LITE]);
    let state = rig.state(run).await;
    assert_eq!(state.switches[0].decision, SwitchDecision::Warned);
    assert_eq!(
        rig.switch_steps(run),
        [("switch:1:0".to_owned(), StepState::Completed)]
    );
    assert_eq!(
        rig.watch.notices_seen.lock().await.clone(),
        [(BASE.to_owned(), false), (LITE.to_owned(), true)]
    );
    rig.stop().await;
}

/// A pick its sender marks as confirmed (a scheduled message, whose person chose the model when they made
/// the schedule) is told and never asked, also after an earlier no to the same model. Only `true` counts.
#[tokio::test]
async fn a_confirmed_pick_warns_and_goes_on() {
    let rig = Rig::new(|b| b.model_choices(vec![lite()]));
    let run = asking(&rig).await;
    rig.mock.push_tool_calls(ask_call());
    rig.answer_with_pick(run, LITE).await;
    rig.parked_on(run, "adam.model-switch").await;
    rig.say(run, "no", "no thanks").await;
    rig.parked_on(run, "ask").await;
    rig.mock.push_text("done");
    rig.deliver_pick(run, "confirmed", json!({"model": LITE, "confirmed": true}))
        .await;
    rig.status(run, RunStatus::Done).await;
    assert_eq!(models(&rig.mock.requests()), [BASE, BASE, LITE]);
    let state = rig.state(run).await;
    let decisions: Vec<_> = state.switches.iter().map(|s| s.decision).collect();
    assert_eq!(
        decisions,
        [SwitchDecision::Declined, SwitchDecision::Warned]
    );
    rig.stop().await;
}

#[tokio::test]
async fn a_confirmation_that_is_not_true_still_asks() {
    for word in [json!(false), json!("true"), json!(1), Value::Null] {
        let rig = Rig::new(|b| b.model_choices(vec![lite()]));
        let run = asking(&rig).await;
        rig.deliver_pick(run, "pick", json!({"model": LITE, "confirmed": word}))
            .await;
        rig.parked_on(run, "adam.model-switch").await;
        assert_eq!(models(&rig.mock.requests()), [BASE], "{word}");
        rig.stop().await;
    }
}

/// A run that goes on after a restart at another gateway, or on another wire: found against the
/// last call, each its own kind. The first process answers up to the question; the second is a new
/// runtime over the same store with another client.
async fn restarted(first: MockModel, second: MockModel, confirm: SwitchConfirm) -> (Rig, RunId) {
    let store: DynStore = Arc::new(MemoryStore::new());
    let sink = CollectingSink::new();
    let one = Rig::with(first, store.clone(), sink.clone(), |b| b);
    let run = asking(&one).await;
    one.stop().await;
    let two = Rig::with(second, store, sink, move |b| {
        b.model_switch_confirm(confirm)
    });
    (two, run)
}

#[tokio::test]
async fn another_gateway_is_its_own_kind() {
    let (rig, run) = restarted(
        MockModel::new().with_endpoint("openai:aaaa"),
        MockModel::new().with_endpoint("openai:bbbb"),
        SwitchConfirm::Off,
    )
    .await;
    rig.mock.push_text("answered");
    rig.say(run, "ok", "ok").await;
    rig.status(run, RunStatus::Done).await;
    let state = rig.state(run).await;
    assert_eq!(state.switches.len(), 1);
    assert_eq!(state.switches[0].kind, SwitchKind::Gateway);
    assert_eq!(state.switches[0].origin, SwitchOrigin::Config);
    assert_eq!(state.switches[0].decision, SwitchDecision::Warned);
    assert_eq!(models(&rig.mock.requests()), [BASE]);
    rig.stop().await;
}

#[tokio::test]
async fn another_wire_asks_and_a_no_ends_a_run_that_cannot_stay() {
    let (rig, run) = restarted(
        MockModel::new().with_wire(Wire::Chat),
        MockModel::new().with_wire(Wire::Responses),
        SwitchConfirm::On,
    )
    .await;
    rig.say(run, "ok", "ok").await;
    let state = rig.parked_on(run, "adam.model-switch").await;
    assert_eq!(rig.mock.requests().len(), 0, "the new client is not called");
    let pending = state.pending_switch.unwrap();
    assert_eq!(pending.record.kind, SwitchKind::Wire);
    assert!(matches!(&state.pending_wait, Some(PendingWait::Question(q))
            if q.question.contains("protocol") && q.question.contains("ends this run")));
    rig.say(run, "no", "no").await;
    let view = rig.status(run, RunStatus::Failed).await;
    assert!(
        view.error
            .as_deref()
            .unwrap_or_default()
            .contains("declined the switch"),
        "{:?}",
        view.error
    );
    assert_eq!(rig.mock.requests().len(), 0);
    rig.stop().await;
}

/// A client that does not say its endpoint is never reported as a gateway switch, and a run with
/// no earlier call is not a switch at all.
#[tokio::test]
async fn nothing_to_compare_is_no_switch() {
    let rig = Rig::new(|b| b);
    rig.mock.push_text("hello");
    let run = rig.start().await;
    rig.status(run, RunStatus::Done).await;
    assert!(rig.state(run).await.switches.is_empty());
    assert!(rig.switch_steps(run).is_empty());
    rig.stop().await;
}

/// The fallback of a locked model is a switch nobody chose: it says so and never waits.
#[tokio::test]
async fn the_locked_model_fallback_never_asks() {
    let rig = Rig::new(|b| b.model_fallback(lite()));
    rig.mock.push_tool_calls(ask_call());
    let run = rig.start().await;
    rig.parked_on(run, "ask").await;
    rig.mock
        .push_error(ModelError::ModelLocked { model: BASE.into() })
        .push_text("on the fallback");
    rig.say(run, "ok", "ok").await;
    rig.status(run, RunStatus::Done).await;
    let state = rig.state(run).await;
    assert_eq!(state.switches.len(), 1);
    assert_eq!(state.switches[0].origin, SwitchOrigin::Fallback);
    assert_eq!(state.switches[0].decision, SwitchDecision::Warned);
    rig.stop().await;
}

/// A crash between the notice and the commit that parks the run: the replay finds the notice in the
/// journal, so the person is told and asked once, and the model is called once per turn.
#[tokio::test]
async fn a_lost_commit_neither_asks_twice_nor_calls_early() {
    use adam_store_testkit::fault::{FaultyStore, Method};

    let faulty = Arc::new(FaultyStore::new(Arc::new(MemoryStore::new())));
    let store: DynStore = faulty.clone();
    let mut rig = Rig::with(MockModel::new(), store, CollectingSink::new(), |b| {
        b.model_choices(vec![lite()])
    });
    let run = asking(&rig).await;
    rig.mock.push_text("answered");
    // The worker rests while the message is delivered and the fault is armed, so that the commit
    // that is lost is the one of the transition that tells and asks.
    rig.pause().await;
    rig.answer_with_pick(run, LITE).await;
    faulty.fail_run(Method::CommitRun, run, 1);
    rig.resume();
    rig.parked_on(run, "adam.model-switch").await;
    assert_eq!(
        faulty.injected(Method::CommitRun),
        1,
        "the commit was lost once"
    );
    assert_eq!(rig.mock.requests().len(), 1);
    assert_eq!(
        rig.switch_steps(run),
        [("switch:1:0".to_owned(), StepState::Waiting)],
        "told once"
    );
    let asked = rig
        .sink
        .events_for(run)
        .into_iter()
        .filter(|e| matches!(e, RunEvent::Custom { kind, payload } if kind == "input_required" && payload["call_id"] == "switch:1:0"))
        .count();
    assert_eq!(asked, 1, "asked once");
    rig.say(run, "yes", "yes").await;
    rig.status(run, RunStatus::Done).await;
    assert_eq!(models(&rig.mock.requests()), [BASE, LITE]);
    rig.stop().await;
}

/// A run that continues another carries its last call, so that a pick in the next run is a switch
/// against the conversation (the engine's test of the fallback covers the told-not-asked return).
#[tokio::test]
async fn a_continued_run_carries_the_last_call() {
    let rig = Rig::new(|b| b.model_choices(vec![lite()]));
    let run = asking(&rig).await;
    rig.mock.push_text("on the picked model");
    rig.answer_with_pick(run, LITE).await;
    rig.parked_on(run, "adam.model-switch").await;
    rig.say(run, "yes", "yes").await;
    rig.status(run, RunStatus::Done).await;
    // The conversation goes on in a new run whose context names no model.
    let state = rig.state(run).await;
    let next = state.continued("and again", run);
    assert_eq!(next.last_call.as_ref().unwrap().binding.model, LITE);
    rig.stop().await;
}

/// A pick that names a person's own model (`own.` and a well-formed name) is called as named, with no
/// binding for it in the agent: the gateway is the authority on whether it is the person's.
/// Later turns keep it. Anything else with no binding runs on the agent's own model.
#[tokio::test]
async fn an_own_model_pick_is_called_as_named_and_kept() {
    let rig = Rig::new(|b| b.model_switch_confirm(SwitchConfirm::Off));
    let run = asking(&rig).await;
    rig.mock.push_tool_calls(ask_call());
    rig.answer_with_pick(run, "own.openai.gpt-4.1").await;
    rig.parked_on(run, "ask").await;
    rig.mock.push_text("done");
    rig.say(run, "again", "go on").await;
    rig.status(run, RunStatus::Done).await;
    assert_eq!(
        models(&rig.mock.requests()),
        [BASE, "own.openai.gpt-4.1", "own.openai.gpt-4.1"]
    );
    rig.stop().await;
}

#[tokio::test]
async fn a_pick_that_is_not_a_well_formed_own_name_keeps_the_agents_model() {
    for alias in [
        "own.",
        "own.a b",
        "own.a/b",
        "own.a:b",
        "Own.openai.x",
        "own.openai.GPT-4",
        "other.openai.x",
        "unbound-model",
    ] {
        let rig = Rig::new(|b| b.model_switch_confirm(SwitchConfirm::Off));
        let run = asking(&rig).await;
        rig.mock.push_text("done");
        rig.answer_with_pick(run, alias).await;
        rig.status(run, RunStatus::Done).await;
        assert_eq!(models(&rig.mock.requests()), [BASE, BASE], "{alias:?}");
        rig.stop().await;
    }
}

/// The window of the small model in the tests of a chat that is too long for it, in tokens.
const SMALL_WINDOW: u64 = 16_000;

/// Two models, one that reads 1,000,000 tokens and one that reads [`SMALL_WINDOW`].
fn two_sizes() -> MockModel {
    MockModel::new()
        .with_context_window(BASE, 1_000_000)
        .with_context_window(LITE, SMALL_WINDOW)
}

fn sized(configure: impl FnOnce(LlmAgentBuilder) -> LlmAgentBuilder) -> Rig {
    Rig::with(
        two_sizes(),
        Arc::new(MemoryStore::new()),
        CollectingSink::new(),
        |b| configure(b.model_choices(vec![lite()])),
    )
}

/// An answer of about `tokens` tokens that starts with `name`.
fn long(name: &str, tokens: usize) -> String {
    format!("{name} {}", "word ".repeat(tokens * 4 / 5))
}

/// A chat of six questions and answers on `BASE`, about 24,000 tokens: each message is a run that
/// continues the one before.
async fn long_chat(rig: &Rig) -> RunId {
    let mut last: Option<RunId> = None;
    for n in 0..6 {
        rig.mock.push_text(long(&format!("ANSWER-{n}"), 4_000));
        last = Some(next_message(rig, last, &format!("question {n}"), None).await);
        rig.status(last.unwrap(), RunStatus::Done).await;
    }
    last.unwrap()
}

/// The person's next message, with a pick of a model when it names one.
async fn next_message(rig: &Rig, after: Option<RunId>, text: &str, pick: Option<Value>) -> RunId {
    let run = RunId::new();
    let mut payload = json!({ "text": text });
    if let Some(pick) = pick {
        payload["context"] = json!({ MODEL_CONTEXT_KEY: pick });
    }
    let message = Inbound::new("message", payload);
    let started = match after {
        Some(after) => {
            rig.rt
                .start_with_id_continuing(run, "llm", message, Some("conv"), after)
                .await
        }
        None => {
            rig.rt
                .start_with_id(run, "llm", message, Some("conv"))
                .await
        }
    };
    assert!(started.expect("start"));
    run
}

fn picked(alias: &str) -> Option<Value> {
    Some(json!({ "model": alias, "confirmed": true }))
}

/// What a request holds, in tokens, at four characters each.
fn size(request: &ModelRequest) -> u64 {
    let chars: usize = request.messages.iter().map(|m| m.text().len()).sum();
    (chars / 4) as u64
}

fn words(request: &ModelRequest) -> String {
    request
        .messages
        .iter()
        .map(adam_model::Message::text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The chat is too long for the model the person picked: the model that held it writes the summary,
/// from the whole chat, and the picked one answers from that.
#[tokio::test]
async fn the_model_that_held_the_chat_sums_it_up_for_a_smaller_one() {
    let rig = sized(|b| b);
    let last = long_chat(&rig).await;
    rig.mock
        .push_text("SUMMARY of the chat")
        .push_text("answered by the small one");
    let run = next_message(&rig, Some(last), "the newest question", picked(LITE)).await;
    rig.status(run, RunStatus::Done).await;
    let requests = rig.mock.requests().split_off(6);
    assert_eq!(models(&requests), [BASE, LITE]);
    assert!(words(&requests[0]).contains("ANSWER-0"), "the whole chat");
    let sent = words(&requests[1]);
    assert!(sent.contains("SUMMARY of the chat"), "{sent}");
    assert!(sent.contains("the newest question"));
    assert!(!sent.contains("ANSWER-0"));
    assert!(size(&requests[1]) < SMALL_WINDOW);
    rig.stop().await;
}

/// Nothing is summed up before the yes, the question says that it will be, and a no leaves the chat whole.
#[tokio::test]
async fn nothing_is_summed_up_before_the_yes() {
    for (answer, called) in [("yes", vec![BASE, LITE]), ("no", vec![BASE])] {
        let rig = sized(|b| b);
        let last = long_chat(&rig).await;
        let run = next_message(
            &rig,
            Some(last),
            "the newest question",
            Some(json!({ "model": LITE })),
        )
        .await;
        let state = rig.parked_on(run, "adam.model-switch").await;
        assert_eq!(rig.mock.requests().len(), 6, "no call before the decision");
        let Some(PendingWait::Question(q)) = &state.pending_wait else {
            panic!("no question");
        };
        assert!(q.question.contains("sums up"), "{}", q.question);
        let set = q.ui.as_ref().expect("a set");
        assert!(set["intro"].as_str().unwrap().contains("sums up"), "{set}");
        if answer == "yes" {
            rig.mock.push_text("SUMMARY of the chat");
        }
        rig.mock.push_text("answered");
        rig.say(run, "a", answer).await;
        rig.status(run, RunStatus::Done).await;
        let requests = rig.mock.requests().split_off(6);
        assert_eq!(models(&requests), called, "{answer}");
        assert_eq!(
            words(requests.last().unwrap()).contains("ANSWER-0"),
            answer == "no"
        );
        rig.stop().await;
    }
}

/// The model that held the chat cannot write the summary: the picked one writes it, in parts that
/// each fit, and the chat goes on.
#[tokio::test]
async fn the_small_model_sums_up_in_parts_when_the_old_one_cannot() {
    for refusal in [
        ModelError::invalid_request("the old model is off"),
        ModelError::transient("the old model is down"),
        ModelError::ModelLocked { model: BASE.into() },
    ] {
        let rig = sized(|b| b);
        let last = long_chat(&rig).await;
        rig.mock.push_error(refusal);
        for n in 0..8 {
            rig.mock.push_text(format!("PART-{n}"));
        }
        let run = next_message(&rig, Some(last), "the newest question", picked(LITE)).await;
        rig.status(run, RunStatus::Done).await;
        let requests = rig.mock.requests().split_off(6);
        assert_eq!(requests[0].model, BASE);
        let own = &requests[1..];
        assert!(own.len() > 2, "several parts: {}", own.len());
        assert!(own.iter().all(|r| r.model == LITE));
        for request in own {
            assert!(size(request) < SMALL_WINDOW, "{}", size(request));
        }
        let parts = &own[..own.len() - 1];
        let read: String = parts.iter().map(words).collect();
        for n in 0..5 {
            assert!(read.contains(&format!("ANSWER-{n}")), "answer {n} was read");
        }
        assert!(
            words(&parts[1]).contains("PART-0"),
            "each goes on from the last"
        );
        let sent = words(own.last().unwrap());
        assert!(
            sent.contains(&format!("PART-{}", parts.len() - 1)),
            "{sent}"
        );
        assert!(sent.contains("the newest question"));
        rig.stop().await;
    }
}

/// From a small model to a larger one nothing is summed up, and the chat goes over whole.
#[tokio::test]
async fn a_larger_model_reads_the_chat_whole() {
    let rig = sized(|b| b);
    rig.mock.push_text(long("ANSWER-0", 1_000));
    let first = next_message(&rig, None, "question 0", picked(LITE)).await;
    rig.status(first, RunStatus::Done).await;
    rig.mock.push_text("answered by the large one");
    let run = next_message(&rig, Some(first), "question 1", picked(BASE)).await;
    rig.status(run, RunStatus::Done).await;
    let requests = rig.mock.requests();
    assert_eq!(models(&requests), [LITE, BASE]);
    assert!(words(&requests[1]).contains("ANSWER-0"));
    rig.stop().await;
}

/// A message that is longer than the picked model reads is refused in words the person can act on,
/// with no call made, and the old model still has the chat whole.
#[tokio::test]
async fn a_message_too_long_for_the_picked_model_says_so() {
    let rig = sized(|b| b);
    rig.mock.push_text("ANSWER-0");
    let first = next_message(&rig, None, "question 0", None).await;
    rig.status(first, RunStatus::Done).await;
    let text = long("PASTED", 20_000);
    let run = next_message(&rig, Some(first), &text, picked(LITE)).await;
    let view = rig.status(run, RunStatus::Failed).await;
    let error = view.error.expect("an error");
    for part in [LITE, "16,000", "Pick a model that reads more"] {
        assert!(error.contains(part), "{part}: {error}");
    }
    assert_eq!(rig.mock.requests().len(), 1, "no call was made");
    rig.stop().await;
}
