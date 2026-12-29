//! The self-improvement memory's group (ADR 0081 decision 6): loading it reads it. A small model that
//! had loaded the two tools told the person that it had checked its memory and found nothing, and
//! never called `si_recall`.
#![allow(clippy::unwrap_used, clippy::expect_used)] // integration tests assert by unwrapping

mod common;

use std::sync::Arc;

use adam_assembly::{Assembly, FIND_TOOLS, SiMemoryCeiling};
use adam_llm_agent::{SiMemoryHandle, ToolSet, user_message};
use adam_memory::{
    AttemptDraft, AttemptId, InProcessSiMemory, Provenance, Scope, Scrubber, Settings, SiMemory,
};
use adam_model::{MockModel, ModelRequest, ToolCall};
use serde_json::{Value, json};

const LESSON: &str = "the answers were too long";
const LOADER: &str = "load__group__memory";

fn scope() -> Scope {
    Scope::agent("dep", "-", "root").with_caller("caller")
}

async fn memory(lesson: Option<&str>) -> Arc<InProcessSiMemory> {
    let memory = Arc::new(InProcessSiMemory::new(Settings::new(Scrubber::new(
        |text: &str| text.to_owned(),
    ))));
    if let Some(lesson) = lesson {
        let run = adam_core::RunId::new();
        let draft = AttemptDraft::new(
            lesson,
            AttemptId::for_call(run, "c0"),
            Provenance::new(run, "another-chat"),
        );
        memory.record(&scope(), draft).await.unwrap();
    }
    memory
}

fn agent(mock: &Arc<MockModel>, memory: Arc<InProcessSiMemory>, front: &str) -> Assembly {
    let text = common::instructions(&format!("name: root\n{front}"), "You are root.");
    common::def(&[("agent/instructions.md", &text)])
        .si_memory_ceiling(SiMemoryCeiling::On)
        .si_memory_handle(SiMemoryHandle::one_caller(
            memory,
            Scope::agent("dep", "-", "root"),
            "caller",
        ))
        .bind(ToolSet::new())
        .unwrap()
        .model(mock.clone(), "default")
        .unwrap()
}

async fn run(mock: &Arc<MockModel>, assembly: &Assembly) -> Vec<ModelRequest> {
    let runtime = common::runtime(assembly);
    let run = runtime
        .start("root", user_message("What have you learnt?"), None)
        .await
        .unwrap();
    let worker = common::spawn_worker(&runtime);
    common::wait_done(&runtime, run).await;
    worker.stop().await;
    mock.requests()
}

fn loads(mock: &MockModel, tool: &str, arguments: Value) {
    mock.push_tool_calls(vec![ToolCall {
        id: "c1".into(),
        name: tool.into(),
        arguments,
        ..Default::default()
    }])
    .push_text("done");
}

/// The next request after the load holds the lesson, with no other call.
#[tokio::test]
async fn loading_the_memory_reads_it() {
    let mock = Arc::new(MockModel::new());
    loads(&mock, LOADER, json!({}));
    let requests = run(&mock, &agent(&mock, memory(Some(LESSON)).await, "")).await;
    assert_eq!(requests.len(), 2);
    let sent = format!("{:?}", requests[1].messages);
    assert!(sent.contains(LESSON), "{sent}");
    assert!(sent.contains("already read for you"), "{sent}");
}

/// An empty memory says so: the model is not left to guess.
#[tokio::test]
async fn loading_an_empty_memory_says_that_it_is_empty() {
    let mock = Arc::new(MockModel::new());
    loads(&mock, LOADER, json!({}));
    let requests = run(&mock, &agent(&mock, memory(None).await, "")).await;
    let sent = format!("{:?}", requests[1].messages);
    assert!(sent.contains("No lesson is saved here yet"), "{sent}");
}

/// The search over every group loads it the same way.
#[tokio::test]
async fn finding_the_memory_reads_it_too() {
    let mock = Arc::new(MockModel::new());
    loads(
        &mock,
        FIND_TOOLS,
        json!({"query": "learnt in earlier conversations", "limit": 1}),
    );
    let assembly = agent(
        &mock,
        memory(Some(LESSON)).await,
        "tools_loading: searchable",
    );
    let requests = run(&mock, &assembly).await;
    let sent = format!("{:?}", requests[1].messages);
    assert!(sent.contains(LESSON), "{sent}");
}
