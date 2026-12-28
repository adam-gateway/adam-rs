//! `adam-agent chat`, the binary as a client, against a scripted A2A server.

#![allow(clippy::expect_used)]

use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sse(results: &[Value]) -> ResponseTemplate {
    let events: String = results
        .iter()
        .map(|r| {
            format!(
                "data: {}\n\n",
                json!({"jsonrpc": "2.0", "id": "1", "result": r})
            )
        })
        .collect();
    ResponseTemplate::new(200).set_body_raw(events, "text/event-stream")
}

fn status(state: &str, text: &str) -> Value {
    json!({"statusUpdate": {"taskId": "t1", "contextId": "c1", "status": {"state": state, "message":
        {"messageId": "m", "role": "ROLE_AGENT", "parts": [{"text": text}]}}}})
}

async fn agent(bindings: Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/agent-card.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "Adam", "supportedInterfaces": bindings})))
        .mount(&server)
        .await;
    server
}

async fn chat(server: &MockServer, args: &[&str], dir: &std::path::Path) -> std::process::Output {
    tokio::process::Command::new(env!("CARGO_BIN_EXE_adam-agent"))
        .env_clear()
        .env("ADAM_AGENT_URL", server.uri())
        .env("ADAM_AGENT_TOKEN", "secret-token")
        .arg("chat")
        .args(args)
        .current_dir(dir)
        .output()
        .await
        .expect("run adam-agent chat")
}

#[tokio::test]
async fn one_message_prints_the_steps_the_answer_and_keeps_the_file() {
    let server = agent(json!([{"protocolBinding": "JSONRPC"}])).await;
    Mock::given(method("POST"))
        .and(header("authorization", "Bearer secret-token"))
        .and(body_partial_json(json!({"method": "SendStreamingMessage",
            "params": {"message": {"parts": [{"text": "how much is free?"}]}}})))
        .respond_with(sse(&[
            status("TASK_STATE_WORKING", "running: df"),
            json!({"artifactUpdate": {"taskId": "t1", "contextId": "c1", "artifact": {"artifactId": "a",
                "name": "r", "parts": [{"raw": "aGk=", "filename": "../report.md"}]}}}),
            status("TASK_STATE_COMPLETED", "59 GB \u{1b}[2Jare free."),
        ]))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let out = chat(&server, &["how much", "is free?"], dir.path()).await;
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "{said}{:?}",
        String::from_utf8(out.stderr)
    );
    assert!(said.contains("· running: df"), "{said}");
    assert!(said.contains("Adam: 59 GB [2Jare free."), "{said}");
    assert_eq!(
        std::fs::read(dir.path().join("files/report.md")).unwrap(),
        b"hi"
    );
}

#[tokio::test]
async fn a_task_is_found_again_after_its_stream_broke() {
    let server = agent(json!([{"protocolBinding": "JSONRPC"}])).await;
    Mock::given(body_partial_json(json!({"method": "SendStreamingMessage"})))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!(
                "data: {}\n\ndata: not json\n\n",
                json!({"jsonrpc": "2.0", "id": "1", "result": status("TASK_STATE_WORKING", "one")})
            ),
            "text/event-stream",
        ))
        .mount(&server)
        .await;
    let done = status("TASK_STATE_COMPLETED", "all done")["statusUpdate"]["status"].clone();
    Mock::given(body_partial_json(
        json!({"method": "GetTask", "params": {"id": "t1"}}),
    ))
    .respond_with(
        ResponseTemplate::new(200).set_body_json(json!({"jsonrpc": "2.0", "id": "1",
            "result": {"id": "t1", "contextId": "c1", "status": done}})),
    )
    .expect(1)
    .mount(&server)
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = chat(&server, &["go"], dir.path()).await;
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "{said}{:?}",
        String::from_utf8(out.stderr)
    );
    assert!(said.contains("Adam: all done"), "{said}");
}

#[tokio::test]
async fn a_failed_task_and_an_agent_without_the_binding_end_with_1() {
    let server = agent(json!([{"protocolBinding": "JSONRPC"}])).await;
    Mock::given(method("POST"))
        .respond_with(sse(&[status("TASK_STATE_FAILED", "no model")]))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        chat(&server, &["go"], dir.path()).await.status.code(),
        Some(1)
    );

    let closed = agent(json!([])).await;
    let out = chat(&closed, &["go"], dir.path()).await;
    assert_eq!(out.status.code(), Some(1));
    let why = String::from_utf8(out.stderr).unwrap();
    assert!(why.contains("A2A_BINDINGS=standard"), "{why}");
}
