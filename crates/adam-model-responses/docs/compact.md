# adam-model-responses: compact answers

An event stream of the Responses API repeats the request's instructions and tools in several events, and the whole answer in the last ones. adam-gateway can answer with `application/cbor-seq` (`Another-Stream: llm/1`) instead: the answer once, in batches. `with_compact(true)` asks for it with `Accept`. Only streams ask; `complete`, background and batch calls do not.

The client reads both forms, whatever it asked for, and decides by the answer's `Content-Type` and version header. The compact items become the events of the Responses API (`src/compact.rs`), so one assembler reads both. The codec is `adam-llm-stream` of adam-gateway/adam-stream.

What the form leaves out:

- **Pieces of a tool call.** A call comes whole, so no `ToolCallArguments` is said. A host that draws a call while the model writes it should leave this off.
- **`encrypted_content`.** The thinking comes back as its text. A whole history replays that text as a `reasoning` item with no id.
- **The echo of `previous_response_id`.** A chained compact answer needs the header `Another-Tools: previous` as proof ([chained conversations](chain.md)). Without it the answer is dropped and the whole history goes.

The billing id of the call is in the last item of a gateway that sends it (`usage.billing_id`).
