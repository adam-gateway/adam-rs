//! The compact answer of an adam-gateway (`application/cbor-seq`, `Another-Stream: llm/1`): the answer once, in batches, where the
//! Responses API's events repeat the request's instructions and tools and the whole answer. It is read here into those events,
//! so that one assembler decides what an answer is, whatever carried it.

use std::io;

use adam_llm_stream::{Decoder, Item, MEDIA_TYPE, Stop, VERSION, VERSION_HEADER};
use bytes::Bytes;
use futures::stream::{BoxStream, StreamExt};
use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};

/// The `Accept` of a call that would like a compact answer and reads the other form as well.
pub(crate) const ACCEPT: &str = "application/cbor-seq, text/event-stream;q=0.5";

/// Whether `response` is a compact answer of the version this reads.
pub(crate) fn is_compact(response: &reqwest::Response) -> bool {
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    header(CONTENT_TYPE.as_str())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case(MEDIA_TYPE))
        && header(VERSION_HEADER) == Some(VERSION)
}

/// A compact answer as the bytes of the Responses API's event stream, a piece for each piece that came in.
pub(crate) fn as_events<S, E>(bytes: S) -> BoxStream<'static, io::Result<Bytes>>
where
    S: futures::Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: std::error::Error + Send + Sync + 'static,
{
    let mut reader = Reader::default();
    bytes
        .map(move |chunk| reader.read(&chunk.map_err(io::Error::other)?))
        .boxed()
}

/// The text or the reasoning that is being written.
struct Open {
    reasoning: bool,
    text: String,
}

#[derive(Default)]
struct Reader {
    decoder: Decoder,
    id: String,
    /// How many output items are whole.
    items: usize,
    open: Option<Open>,
}

impl Reader {
    fn read(&mut self, chunk: &[u8]) -> io::Result<Bytes> {
        let mut out = Vec::new();
        for item in self.decoder.push(chunk).map_err(io::Error::other)? {
            self.item(item, &mut out);
        }
        // A comment for a piece with nothing to say (a keep-alive, half an item), which an event stream's reader skips.
        if out.is_empty() {
            return Ok(Bytes::from_static(b":\n\n"));
        }
        Ok(Bytes::from(out))
    }

    fn item(&mut self, item: Item, out: &mut Vec<u8>) {
        match item {
            Item::Header { id, .. } => self.id = id,
            Item::Text(text) => self.piece(false, &text, out),
            Item::Reasoning(text) => self.piece(true, &text, out),
            Item::ToolCall {
                call_id,
                name,
                arguments,
            } => {
                self.close(out);
                self.done(
                    &json!({"type": "function_call", "call_id": call_id, "name": name, "arguments": arguments,
                        "status": "completed"}),
                    out,
                );
            }
            Item::Trailer {
                stop,
                input_tokens,
                output_tokens,
                cached_input_tokens,
                reasoning_output_tokens,
                billing_id,
            } => {
                self.close(out);
                let reason = match stop {
                    Stop::Stop | Stop::ToolCalls => None,
                    Stop::Length => Some("max_output_tokens"),
                    Stop::Other => Some("other"),
                };
                let (kind, status) = if reason.is_some() {
                    ("response.incomplete", "incomplete")
                } else {
                    ("response.completed", "completed")
                };
                let mut usage = json!({
                    "input_tokens": input_tokens,
                    "input_tokens_details": {"cached_tokens": cached_input_tokens},
                    "output_tokens": output_tokens,
                    "output_tokens_details": {"reasoning_tokens": reasoning_output_tokens},
                });
                if let Some(id) = billing_id {
                    usage["billing_id"] = json!(id);
                }
                // No output: the assembler takes the items said before.
                event(
                    &json!({"type": kind, "response": {"id": self.id, "status": status, "output": [], "usage": usage,
                        "incomplete_details": reason.map(|reason| json!({"reason": reason}))}}),
                    out,
                );
            }
            Item::Error { message, .. } => event(
                &json!({"type": "response.failed", "response": {"id": self.id, "status": "failed",
                    "error": {"code": "server_error", "message": message}}}),
                out,
            ),
            // A kind of a later gateway is skipped, as the format asks.
            Item::KeepAlive | Item::Unknown(_) => {}
        }
    }

    fn piece(&mut self, reasoning: bool, text: &str, out: &mut Vec<u8>) {
        if self.open.as_ref().is_some_and(|o| o.reasoning != reasoning) {
            self.close(out);
        }
        self.open
            .get_or_insert_with(|| Open {
                reasoning,
                text: String::new(),
            })
            .text
            .push_str(text);
        let kind = if reasoning {
            "response.reasoning_summary_text.delta"
        } else {
            "response.output_text.delta"
        };
        event(
            &json!({"type": kind, "output_index": self.items, "delta": text}),
            out,
        );
    }

    /// The item being written is whole. It has no id: the gateway's own is not in the compact form, and none is invented.
    fn close(&mut self, out: &mut Vec<u8>) {
        let Some(Open { reasoning, text }) = self.open.take() else {
            return;
        };
        let item = if reasoning {
            json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": text}]})
        } else {
            json!({"type": "message", "role": "assistant", "status": "completed",
                "content": [{"type": "output_text", "text": text, "annotations": []}]})
        };
        self.done(&item, out);
    }

    fn done(&mut self, item: &Value, out: &mut Vec<u8>) {
        event(
            &json!({"type": "response.output_item.done", "output_index": self.items, "item": item}),
            out,
        );
        self.items += 1;
    }
}

fn event(event: &Value, out: &mut Vec<u8>) {
    out.extend_from_slice(b"data: ");
    out.extend_from_slice(event.to_string().as_bytes());
    out.extend_from_slice(b"\n\n");
}
