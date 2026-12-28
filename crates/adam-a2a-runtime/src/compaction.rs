//! `compaction/v1`: when a conversation's history is summarised, as a message names it, reaches the
//! run as its inbound context (ADR 0119).
//!
//! A message that **activated** the extension must carry `{"when": "<word>"}` under its URI
//! ([`adam_a2a::requested_compaction`]); anything else is refused before the message is written. The
//! word becomes the context key [`CONTEXT_COMPACTION`], and `default` becomes `null`, which deletes
//! an earlier choice. The key is a protected one of the loop: a message whose rest of context is
//! too large keeps it, and a child run starts with its parent's.

use adam_a2a::CompactionAsk;
use adam_runtime::Inbound;
use serde_json::{Value, json};

/// The context key the loop reads: `{"when": "early" | "normal" | "late"}`. It is
/// `adam_llm_agent::COMPACTION_CONTEXT_KEY` (a test keeps the two equal).
pub const CONTEXT_COMPACTION: &str = "vymalo.compaction";

/// Put what the message asked into the context `inbound` carries to the run.
///
/// # Errors
///
/// The sentence for the A2A error when the payload cannot carry a context: the choice is never
/// dropped silently.
pub(crate) fn put(inbound: &mut Inbound, ask: CompactionAsk) -> Result<(), String> {
    if let Value::String(text) = &inbound.payload {
        inbound.payload = json!({ "text": text });
    }
    let context = inbound
        .payload
        .as_object_mut()
        .ok_or_else(|| {
            "the message cannot say when its history is summarised: its payload is not text"
                .to_owned()
        })?
        .entry("context")
        .or_insert_with(|| Value::Object(Default::default()))
        .as_object_mut()
        .ok_or_else(|| {
            "the message cannot say when its history is summarised: its context is not an object"
                .to_owned()
        })?;
    context.insert(
        CONTEXT_COMPACTION.to_owned(),
        ask.point()
            .map_or(Value::Null, |point| json!({ "when": point.as_str() })),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use adam_a2a::CompactionPoint;

    use super::*;

    #[test]
    fn the_key_is_the_loops_own() {
        assert_eq!(CONTEXT_COMPACTION, adam_llm_agent::COMPACTION_CONTEXT_KEY);
        assert!(adam_llm_agent::PROTECTED_CONTEXT_KEYS.contains(&CONTEXT_COMPACTION));
    }

    #[test]
    fn a_point_is_set_and_default_deletes_it() {
        let mut inbound = Inbound::new("message", json!("go"));
        put(&mut inbound, CompactionAsk::At(CompactionPoint::Late)).expect("put");
        assert_eq!(inbound.payload["text"], "go");
        assert_eq!(
            inbound.payload["context"][CONTEXT_COMPACTION],
            json!({"when": "late"})
        );
        let mut inbound = Inbound::new("message", json!({"text": "go", "context": {"k": 1}}));
        put(&mut inbound, CompactionAsk::AgentDefault).expect("put");
        assert_eq!(
            inbound.payload["context"],
            json!({"k": 1, CONTEXT_COMPACTION: null})
        );
        for payload in [json!(3), json!({"context": 3})] {
            let mut inbound = Inbound::new("message", payload);
            assert!(put(&mut inbound, CompactionAsk::AgentDefault).is_err());
        }
    }
}
