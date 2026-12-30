//! What a gateway that says so saves a chained call: the tools named instead of listed, a body as gzip, and no need to echo the
//! id. And what happens when it stops saying so, or loses what it held: the whole request goes once more, and the model never
//! sees less than the conversation. Against a mock of adam-gateway as 6.19 answers (*verified* 2026-12-28 against its image).
#![allow(clippy::unwrap_used, clippy::expect_used)] // integration tests assert by unwrapping

mod common;

use std::collections::BTreeMap;
use std::io::Read as _;
use std::sync::Arc;

use adam_cell::Cell;
use adam_model::{Message, ModelClient, ModelDelta, ModelRequest, ToolSpec};
use adam_model_responses::{ResponsesClient, ResponsesConfig};
use adam_model_testkit::Reply;
use common::{call_item, message_item, stream_of};
use futures::StreamExt;
use secrecy::SecretString;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// How the gateway behaves; a test changes it in the middle of a chat.
#[derive(Clone, Copy)]
struct Manner {
    /// 6.19: takes `"tools": "previous"` and gzip, and says both on every answer.
    modern: bool,
    /// Its store answers.
    store: bool,
    /// The gateway of 2026-12-10: takes the id without a word and gives the model the new input alone.
    drops_the_id: bool,
}

const MODERN: Manner = Manner {
    modern: true,
    store: true,
    drops_the_id: false,
};
const OLDER: Manner = Manner {
    modern: false,
    ..MODERN
};

/// What reached the model: the whole input the gateway put together, and the tools.
#[derive(Clone, Debug)]
struct Seen {
    input: Vec<Value>,
    tools: Value,
}

struct Gateway {
    manner: Arc<Cell<Manner>>,
    /// By response id: everything up to and with the answer, and the tools.
    kept: Arc<Cell<BTreeMap<String, Seen>>>,
    seen: Arc<Cell<Vec<Seen>>>,
}

fn refused(status: u16, code: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(
        json!({"error": {"code": code, "message": code, "param": null, "type": "x"}}),
    )
}

fn body_of(request: &Request) -> Option<Value> {
    if request.headers.contains_key("content-encoding") {
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(request.body.as_slice())
            .read_to_end(&mut plain)
            .ok()?;
        return serde_json::from_slice(&plain).ok();
    }
    serde_json::from_slice(&request.body).ok()
}

impl Gateway {
    fn answer(&self, request: &Request, manner: Manner) -> ResponseTemplate {
        if request.headers.contains_key("content-encoding") && !manner.modern {
            return refused(400, "invalid_request");
        }
        let body = body_of(request).unwrap();
        let mut input = body["input"].as_array().unwrap().clone();
        let mut tools = body["tools"].clone();
        if let Some(previous) = body["previous_response_id"].as_str()
            && !manner.drops_the_id
        {
            if !manner.store {
                return refused(503, "response_store_unavailable");
            }
            let Some(before) = self.kept.with(|kept| kept.get(previous).cloned()) else {
                return refused(404, "response_not_found");
            };
            if manner.modern && tools == "previous" {
                if before.tools.is_null() {
                    return refused(404, "previous_tools_not_found");
                }
                tools = before.tools;
            }
            input = before.input.into_iter().chain(input).collect();
        }
        let steps = input
            .iter()
            .filter(|i| i["type"] == "function_call_output")
            .count();
        self.seen.with(|seen| {
            seen.push(Seen {
                input: input.clone(),
                tools: tools.clone(),
            });
        });
        let item = if input.last().unwrap()["role"] == "user" {
            call_item(
                &format!("call_{steps}"),
                "weather",
                &json!({"city": "Paris"}),
            )
        } else {
            message_item("sunny")
        };
        let number = self.seen.with(|seen| seen.len());
        let id = format!("resp_{number}");
        if manner.store && body["store"] == true {
            input.push(item.clone());
            self.kept
                .with(|kept| kept.insert(id.clone(), Seen { input, tools }));
        }
        // It puts the history together itself and never echoes the id.
        let object = json!({"id": id, "object": "response", "status": "completed", "error": null,
            "incomplete_details": null, "output": [item], "previous_response_id": null});
        let reply = if body["stream"] == true {
            stream_of(
                &[(object["output"][0].clone(), vec![])],
                "response.completed",
                object,
            )
        } else {
            Reply::json(&object)
        };
        ResponseTemplate::new(200).set_body_raw(reply.body, &reply.content_type)
    }
}

impl Respond for Gateway {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let manner = self.manner.with(|manner| *manner);
        let answer = self.answer(request, manner);
        if manner.modern {
            answer
                .insert_header("Another-Tools", "previous")
                .insert_header("Accept-Encoding", "gzip")
        } else {
            answer
        }
    }
}

struct Rig {
    server: MockServer,
    client: ResponsesClient,
    manner: Arc<Cell<Manner>>,
    kept: Arc<Cell<BTreeMap<String, Seen>>>,
    seen: Arc<Cell<Vec<Seen>>>,
    messages: Vec<Message>,
    tools: Vec<ToolSpec>,
}

fn tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        // Long enough for a body worth packing.
        description: "Get the weather of a city, now or on a day. ".repeat(40),
        parameters: json!({"type": "object", "properties": {"city": {"type": "string"}}}),
    }
}

impl Rig {
    async fn new(manner: Manner) -> Self {
        let server = MockServer::start().await;
        let manner = Arc::new(Cell::new(manner));
        let (kept, seen) = (Arc::default(), Arc::default());
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(Gateway {
                manner: Arc::clone(&manner),
                kept: Arc::clone(&kept),
                seen: Arc::clone(&seen),
            })
            .mount(&server)
            .await;
        let client = ResponsesClient::new(ResponsesConfig::new(
            format!("{}/v1", server.uri()),
            SecretString::from("k"),
        ))
        .unwrap()
        .with_gzip(true);
        Self {
            server,
            client,
            manner,
            kept,
            seen,
            messages: Vec::new(),
            tools: vec![tool("weather")],
        }
    }

    fn becomes(&self, manner: Manner) {
        self.manner.with(|now| *now = manner);
    }

    /// The person asks, the model calls the tool, the tool answers and the model says so: two calls, streamed.
    async fn turn(&mut self, text: &str) {
        self.messages.push(Message::user_text(text));
        let call = self.call().await;
        let id = call.tool_calls()[0].id.clone();
        self.messages.push(call);
        self.messages
            .push(Message::tool_result(id, "sunny, 21 degrees"));
        let answer = self.call().await;
        self.messages.push(answer);
    }

    async fn call(&self) -> Message {
        let mut request = ModelRequest::new("m");
        request.system = Some("be brief".into());
        request.tools.clone_from(&self.tools);
        request.messages = Arc::new(self.messages.clone());
        let mut stream = self.client.stream(request).await.unwrap();
        while let Some(delta) = stream.next().await {
            if let ModelDelta::Finished(response) = delta.unwrap() {
                return response.message;
            }
        }
        panic!("the stream did not finish");
    }

    /// The bodies sent, unpacked, each with whether it was packed.
    async fn sent(&self) -> Vec<(Value, bool)> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                (
                    body_of(r).unwrap(),
                    r.headers.contains_key("content-encoding"),
                )
            })
            .collect()
    }

    /// What nobody may lose: every answer the client kept came from a model that saw the whole conversation and all the tools.
    /// `dropped` are the calls whose answer the client threw away.
    fn assert_the_model_saw_everything(&self, dropped: &[usize]) {
        let whole: Vec<_> = self.seen.with(|seen| {
            seen.iter()
                .enumerate()
                .filter(|(call, _)| !dropped.contains(call))
                .map(|(_, seen)| seen.clone())
                .collect()
        });
        for (call, seen) in whole.iter().enumerate() {
            // Question, call, output, answer: call `n` of the chat has `2n + 1` items before it.
            assert_eq!(
                seen.input.len(),
                2 * call + 1,
                "call {call}: {:?}",
                seen.input
            );
            assert_eq!(seen.input[0]["content"], "one", "call {call} lost the task");
            assert_eq!(
                seen.tools.as_array().map(Vec::len),
                Some(self.tools.len()),
                "call {call} lost the tools"
            );
        }
    }
}

#[tokio::test]
async fn a_gateway_that_says_so_gets_only_what_is_new_packed_and_without_the_tools() {
    let mut rig = Rig::new(MODERN).await;
    rig.turn("one").await;
    rig.turn("two").await;
    let sent = rig.sent().await;
    assert_eq!(
        sent.len(),
        4,
        "no call was made twice, though no id was echoed"
    );
    assert!(
        !sent[0].1,
        "nothing is packed before the gateway said it reads gzip"
    );
    assert!(sent[0].0["tools"].is_array());
    for (call, (body, _)) in sent.iter().enumerate().skip(1) {
        assert_eq!(body["previous_response_id"], format!("resp_{call}"));
        assert_eq!(body["tools"], "previous");
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
    }
    rig.assert_the_model_saw_everything(&[]);
}

#[tokio::test]
async fn new_tools_are_listed_once_and_named_after() {
    let mut rig = Rig::new(MODERN).await;
    rig.turn("one").await;
    rig.tools.push(tool("forecast"));
    rig.messages.push(Message::user_text("two"));
    rig.messages.push(rig.call().await);
    rig.messages.push(Message::tool_result("call_1", "rain"));
    rig.call().await;
    let sent = rig.sent().await;
    assert_eq!(sent[2].0["tools"].as_array().unwrap().len(), 2);
    assert!(
        sent[2].0["previous_response_id"].is_string(),
        "still chained"
    );
    assert!(sent[2].1, "a list of tools is worth packing");
    assert_eq!(sent[3].0["tools"], "previous");
}

/// 2026-12-10: the gateway took the id without a word and the model saw the tool's output alone.
#[tokio::test]
async fn a_gateway_that_drops_the_id_never_loses_the_task() {
    let mut rig = Rig::new(Manner {
        drops_the_id: true,
        ..OLDER
    })
    .await;
    rig.turn("one").await;
    rig.turn("two").await;
    // The second call was answered without the task; its answer was dropped, and no later call was chained.
    rig.assert_the_model_saw_everything(&[1]);
    let sent = rig.sent().await;
    assert_eq!(sent.len(), 5);
    assert!(
        sent[2..]
            .iter()
            .all(|(body, _)| body.get("previous_response_id").is_none())
    );
}

/// The same, when it comes back in the middle of a chat the new one kept.
#[tokio::test]
async fn a_gateway_that_starts_to_drop_the_id_never_loses_the_task() {
    let mut rig = Rig::new(MODERN).await;
    rig.turn("one").await;
    rig.becomes(Manner {
        drops_the_id: true,
        ..OLDER
    });
    rig.turn("two").await;
    // Call 2 lost the conversation and the tools, and call 4 (the one after the whole resend) the conversation.
    rig.assert_the_model_saw_everything(&[2, 4]);
    // The new one is back: the first answer says so, and the next call is short again.
    rig.becomes(MODERN);
    rig.messages.push(Message::user_text("three"));
    rig.messages.push(rig.call().await);
    rig.messages.push(Message::tool_result("call_2", "sunny"));
    rig.messages.push(rig.call().await);
    rig.messages.push(Message::user_text("four"));
    rig.call().await;
    let sent = rig.sent().await;
    let last = &sent.last().unwrap().0;
    assert_eq!(last["tools"], "previous", "the chain was taken up again");
    rig.assert_the_model_saw_everything(&[2, 4]);
}

#[tokio::test]
async fn an_older_gateway_in_the_middle_of_a_chat_gets_the_whole_request() {
    let mut rig = Rig::new(MODERN).await;
    rig.turn("one").await;
    rig.becomes(OLDER);
    rig.turn("two").await;
    let seen = rig.seen.with(|seen| seen.clone());
    // Every answer that was kept: the last of the calls with each length.
    let last = seen.last().unwrap();
    assert_eq!(last.input.len(), 7);
    assert!(last.tools.is_array());
}

#[tokio::test]
async fn a_response_that_is_gone_or_a_store_that_is_down_costs_one_whole_call() {
    for lost in [true, false] {
        let mut rig = Rig::new(MODERN).await;
        rig.turn("one").await;
        if lost {
            rig.kept.with(BTreeMap::clear);
        } else {
            rig.becomes(Manner {
                store: false,
                ..MODERN
            });
        }
        rig.messages.push(Message::user_text("two"));
        rig.messages.push(rig.call().await);
        rig.assert_the_model_saw_everything(&[]);
        let sent = rig.sent().await;
        assert_eq!(sent.len(), 4);
        assert!(sent[3].0.get("previous_response_id").is_none());
        assert!(sent[3].0["tools"].is_array());
        assert!(sent[3].1, "the whole history goes packed");
    }
}

#[tokio::test]
async fn a_client_that_does_not_chain_keeps_nothing_and_still_packs() {
    let mut rig = Rig::new(MODERN).await;
    rig.client = rig.client.clone().with_chaining(false);
    rig.turn("one").await;
    rig.turn("two").await;
    rig.assert_the_model_saw_everything(&[]);
    assert!(rig.kept.with(|kept| kept.is_empty()));
    let sent = rig.sent().await;
    assert!(
        sent.iter()
            .all(|(body, _)| body["store"] == false && body["tools"].is_array())
    );
    assert!(sent[1..].iter().all(|(_, packed)| *packed));
}

/// A host that knows its gateway packs the first body too.
#[tokio::test]
async fn gzip_at_once_packs_the_first_body() {
    let mut rig = Rig::new(MODERN).await;
    rig.client = rig.client.clone().with_gzip_at_once();
    rig.turn("one").await;
    let sent = rig.sent().await;
    assert_eq!(sent.len(), 2, "no call was made twice");
    assert!(sent[0].1, "the first body is packed");
    rig.assert_the_model_saw_everything(&[]);
}

/// A gateway that reads no gzip costs that host one more call, the first time only.
#[tokio::test]
async fn gzip_at_once_goes_plain_to_a_gateway_that_refuses_it() {
    let mut rig = Rig::new(Manner {
        modern: false,
        ..MODERN
    })
    .await;
    rig.client = rig.client.clone().with_gzip_at_once();
    rig.turn("one").await;
    let packed = rig
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| r.headers.contains_key("content-encoding"))
        .collect::<Vec<_>>();
    assert!(packed[0], "{packed:?}");
    assert!(!packed[1..].contains(&true), "{packed:?}");
    // An older gateway is sent the whole conversation again when it does not show that it kept it, as with `with_gzip(true)`.
    let last = rig.seen.with(|seen| seen.last().cloned()).unwrap();
    assert_eq!(last.input.len(), 3);
    assert!(last.tools.is_array());
}
