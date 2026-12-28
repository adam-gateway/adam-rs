//! The compact answer of adam-gateway (`application/cbor-seq`), asked for with `with_compact`: it says what the event stream says,
//! wherever the network cuts it, and a provider that does not know it is read as before.
#![allow(clippy::unwrap_used, clippy::expect_used)] // integration tests assert by unwrapping

mod common;

use std::io::Write as _;
use std::time::Duration;

use adam_llm_stream::{ErrorClass, Item, Stop, encode};
use adam_model::{
    FinishReason, Message, ModelClient, ModelDelta, ModelError, ModelRequest, ModelResponse,
};
use adam_model_responses::{ResponsesClient, ResponsesConfig};
use common::{message_item, stream_of};
use futures::StreamExt;
use secrecy::SecretString;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BILL: &str = "01JGA0M7D0M2W5T3V8Q4K6N9RB";

fn header() -> Item {
    Item::Header {
        id: "resp_7".into(),
        model: "m".into(),
        created: None,
    }
}

fn trailer(stop: Stop) -> Item {
    Item::Trailer {
        stop,
        input_tokens: 30,
        output_tokens: 9,
        cached_input_tokens: Some(20),
        reasoning_output_tokens: Some(4),
        billing_id: Some(BILL.into()),
    }
}

fn with_a_call() -> Vec<Item> {
    vec![
        header(),
        Item::Reasoning("I should ".into()),
        Item::Reasoning("look.".into()),
        Item::KeepAlive,
        Item::Text("Looking: é".into()),
        Item::Unknown(9),
        Item::ToolCall {
            call_id: "call_1".into(),
            name: "weather".into(),
            arguments: r#"{"city":"Paris"}"#.into(),
        },
        trailer(Stop::ToolCalls),
    ]
}

fn bytes_of(items: &[Item]) -> Vec<u8> {
    let mut out = Vec::new();
    for item in items {
        // The encoder writes no unknown item: a later gateway's, by hand.
        if matches!(item, Item::Unknown(_)) {
            out.extend_from_slice(&[0x81, 0x09]);
        } else {
            encode(item, &mut out);
        }
    }
    out
}

fn client(url: &str) -> ResponsesClient {
    ResponsesClient::new(ResponsesConfig::new(url, SecretString::from("k")))
        .unwrap()
        .with_compact(true)
}

fn request(messages: Vec<Message>) -> ModelRequest {
    let mut request = ModelRequest::new("m");
    request.messages = std::sync::Arc::new(messages);
    request
}

async fn answers(body: Vec<u8>, chained: bool) -> (MockServer, ResponsesClient) {
    let server = MockServer::start().await;
    let mut template = ResponseTemplate::new(200)
        .set_body_raw(body, "application/cbor-seq")
        .insert_header("Another-Stream", "llm/1");
    if chained {
        template = template.insert_header("Another-Tools", "previous");
    }
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(template)
        .mount(&server)
        .await;
    let client = client(&format!("{}/v1", server.uri()));
    (server, client)
}

async fn read(
    client: &ResponsesClient,
    messages: Vec<Message>,
) -> Result<(Vec<ModelDelta>, ModelResponse), ModelError> {
    let mut stream = client.stream(request(messages)).await?;
    let mut said = Vec::new();
    while let Some(delta) = stream.next().await {
        match delta? {
            ModelDelta::Finished(response) => return Ok((said, response)),
            other => said.push(other),
        }
    }
    panic!("a stream ends with its answer or an error")
}

fn check(said: &[ModelDelta], response: &ModelResponse) {
    let join = |pick: fn(&ModelDelta) -> Option<&str>| -> String {
        said.iter().filter_map(pick).collect()
    };
    assert_eq!(
        join(|d| match d {
            ModelDelta::Reasoning(t) => Some(t),
            _ => None,
        }),
        "I should look."
    );
    assert_eq!(
        join(|d| match d {
            ModelDelta::Text(t) => Some(t),
            _ => None,
        }),
        "Looking: é"
    );
    assert_eq!(response.message.text(), "Looking: é");
    assert_eq!(response.reasoning.as_deref(), Some("I should look."));
    assert_eq!(response.finish, FinishReason::ToolCalls);
    let calls = response.message.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "call_1");
    assert_eq!(calls[0].name, "weather");
    assert_eq!(calls[0].arguments, json!({"city": "Paris"}));
    let started = said
        .iter()
        .filter(|d| matches!(d, ModelDelta::ToolCallStarted { id, .. } if id == "call_1"))
        .count();
    let complete = said
        .iter()
        .filter(|d| matches!(d, ModelDelta::ToolCallComplete(call) if *call == calls[0]))
        .count();
    assert_eq!((started, complete), (1, 1));
    let usage = &response.usage;
    assert_eq!((usage.input_tokens, usage.output_tokens), (30, 9));
    assert_eq!(usage.cached_input_tokens, Some(20));
    assert_eq!(usage.reasoning_tokens, Some(4));
    assert_eq!(usage.billing_id.as_deref(), Some(BILL));
}

#[tokio::test]
async fn a_compact_answer_says_the_text_the_thinking_the_call_and_the_bill() {
    let (server, client) = answers(bytes_of(&with_a_call()), true).await;
    let (said, response) = read(&client, vec![Message::user_text("Weather?")])
        .await
        .unwrap();
    check(&said, &response);
    let sent = &server.received_requests().await.unwrap()[0];
    let accept = sent.headers["accept"].to_str().unwrap();
    assert!(accept.starts_with("application/cbor-seq"), "{accept}");
}

/// Every byte in a chunk of its own: no item and no character is lost at a cut.
#[tokio::test]
async fn a_compact_answer_may_be_cut_anywhere() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let body = bytes_of(&with_a_call());
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 16 * 1024];
        let _ = socket.read(&mut request).await.unwrap();
        let mut head = Vec::new();
        write!(
            head,
            "HTTP/1.1 200 OK\r\ncontent-type: application/cbor-seq\r\nanother-stream: llm/1\r\ncontent-length: {}\r\n\r\n",
            body.len()
        )
        .unwrap();
        socket.set_nodelay(true).unwrap();
        socket.write_all(&head).await.unwrap();
        for byte in body {
            socket.write_all(&[byte]).await.unwrap();
            socket.flush().await.unwrap();
            tokio::time::sleep(Duration::from_micros(200)).await;
        }
    });
    let (said, response) = read(&client(&url), vec![Message::user_text("Weather?")])
        .await
        .unwrap();
    check(&said, &response);
}

/// The next call names the compact answer, and a whole history holds its text, its thinking and its call.
#[tokio::test]
async fn the_next_call_chains_to_a_compact_answer_and_a_whole_one_replays_it() {
    let (server, client) = answers(bytes_of(&with_a_call()), true).await;
    let (_, first) = read(&client, vec![Message::user_text("Weather?")])
        .await
        .unwrap();
    let history = vec![
        Message::user_text("Weather?"),
        first.message,
        Message::tool_result("call_1", "sunny"),
    ];
    read(&client, history.clone()).await.unwrap();
    read(&client.with_chaining(false), history).await.unwrap();
    let sent: Vec<Value> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[1]["previous_response_id"], "resp_7");
    assert_eq!(sent[1]["input"].as_array().unwrap().len(), 1);
    assert_eq!(sent[2]["store"], false);
    let kinds: Vec<&str> = sent[2]["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["type"].as_str().unwrap_or("message"))
        .collect();
    assert_eq!(
        kinds,
        [
            "message",
            "reasoning",
            "message",
            "function_call",
            "function_call_output"
        ]
    );
    assert_eq!(sent[2]["input"][1]["summary"][0]["text"], "I should look.");
}

/// A gateway that keeps no word about the chain: the compact form cannot echo the id, so the whole history goes.
#[tokio::test]
async fn a_chained_compact_answer_without_proof_is_dropped() {
    let (server, client) = answers(bytes_of(&with_a_call()), false).await;
    let (_, first) = read(&client, vec![Message::user_text("Weather?")])
        .await
        .unwrap();
    let history = vec![
        Message::user_text("Weather?"),
        first.message,
        Message::tool_result("call_1", "sunny"),
    ];
    let (said, response) = read(&client, history).await.unwrap();
    check(&said, &response);
    let sent = server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 3);
    let last: Value = serde_json::from_slice(&sent[2].body).unwrap();
    assert!(last.get("previous_response_id").is_none());
    assert_eq!(last["input"].as_array().unwrap().len(), 5);
}

#[tokio::test]
async fn an_answer_that_ends_early_or_in_an_error_is_no_answer() {
    let mut cut = with_a_call();
    cut.pop();
    let error = Item::Error {
        class: ErrorClass::Silent,
        retryable: true,
        message: "The provider stopped answering.".into(),
    };
    let half = {
        let mut bytes = bytes_of(&with_a_call());
        bytes.truncate(bytes.len() - 3);
        bytes
    };
    for body in [bytes_of(&cut), bytes_of(&[header(), error]), half] {
        let (_server, client) = answers(body, true).await;
        let failed = read(&client, vec![Message::user_text("Weather?")])
            .await
            .unwrap_err();
        assert!(matches!(failed, ModelError::Transient { .. }), "{failed:?}");
    }
}

#[tokio::test]
async fn an_answer_cut_at_the_limit_says_so() {
    let (_server, client) = answers(
        bytes_of(&[header(), Item::Text("a".into()), trailer(Stop::Length)]),
        true,
    )
    .await;
    let (_, response) = read(&client, vec![Message::user_text("Weather?")])
        .await
        .unwrap();
    assert_eq!(response.finish, FinishReason::Length);
}

#[tokio::test]
async fn a_provider_that_answers_with_events_is_read_as_before() {
    let server = MockServer::start().await;
    let object = json!({"id": "resp_1", "object": "response", "status": "completed", "output": [message_item("sunny")]});
    let reply = stream_of(
        &[(message_item("sunny"), vec![])],
        "response.completed",
        object,
    );
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(reply.body, &reply.content_type))
        .mount(&server)
        .await;
    let (_, response) = read(
        &client(&format!("{}/v1", server.uri())),
        vec![Message::user_text("Weather?")],
    )
    .await
    .unwrap();
    assert_eq!(response.message.text(), "sunny");
}
