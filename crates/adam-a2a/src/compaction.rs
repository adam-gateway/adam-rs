//! `compaction/v1`: when the history of a message's conversation is summarised (ADR 0119).
//!
//! A client that lets the person choose names the point in the message's metadata under
//! [`COMPACTION_EXTENSION`], as `{"when": "early" | "normal" | "late" | "default"}`. The choice
//! holds for the conversation until a later message names another; `default` goes back to the
//! agent's own, which the card says. The words are [`adam_model::CompactionPoint`]'s: this crate
//! keeps no second list.
//!
//! **Only an activated extension is read**, which is the caller's check
//! ([`Caller::has_extension`](crate::Caller::has_extension)), and an entry of another shape is a
//! sentence to be the `InvalidParams` (`-32602`) message before anything is written. Other members
//! of the entry are ignored.

use a2a::Message;
use adam_model::{CompactionAsk, CompactionPoint};
use serde_json::Value;

use crate::extensions::COMPACTION_EXTENSION;

/// The member of the entry under [`COMPACTION_EXTENSION`] that carries the word.
pub const COMPACTION_WHEN_MEMBER: &str = "when";

/// The point `message` names, from `metadata[COMPACTION_EXTENSION] = {"when": "<word>"}`.
///
/// # Errors
///
/// The refusal sentence, naming the words the extension takes.
pub fn requested_compaction(message: &Message) -> Result<CompactionAsk, String> {
    let entry = message
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get(COMPACTION_EXTENSION))
        .ok_or_else(|| {
            format!(
                "the message activates {COMPACTION_EXTENSION} and carries no entry for it; {}",
                takes()
            )
        })?;
    let word = entry
        .get(COMPACTION_WHEN_MEMBER)
        .and_then(Value::as_str)
        .ok_or_else(|| {
            format!(
                "the {COMPACTION_EXTENSION} entry has no string {COMPACTION_WHEN_MEMBER:?}; {}",
                takes()
            )
        })?;
    word.parse().map_err(|_| {
        format!(
            "{word:?} is not when a history is summarised ({COMPACTION_EXTENSION}); {}",
            takes()
        )
    })
}

/// The words a refusal lists, from the enum, so that a new point cannot leave it stale.
fn takes() -> String {
    let words: Vec<&str> = CompactionPoint::ALL
        .iter()
        .map(|point| point.as_str())
        .collect();
    format!(
        "it takes {} or {}",
        words.join(", "),
        CompactionAsk::AgentDefault.as_str()
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use a2a::{Part, Role};
    use serde_json::json;

    use super::*;

    fn saying(entry: Option<Value>) -> Message {
        let mut message = Message::new(Role::User, vec![Part::text("go on")]);
        message.metadata =
            entry.map(|entry| HashMap::from([(COMPACTION_EXTENSION.to_owned(), entry)]));
        message
    }

    #[test]
    fn every_word_is_read_and_other_members_are_ignored() {
        for point in CompactionPoint::ALL {
            let message = saying(Some(json!({"when": point.as_str(), "why": "cheaper"})));
            assert_eq!(requested_compaction(&message), Ok(CompactionAsk::At(point)));
        }
        assert_eq!(
            requested_compaction(&saying(Some(json!({"when": "default"})))),
            Ok(CompactionAsk::AgentDefault)
        );
    }

    #[test]
    fn anything_else_is_refused_with_the_words_it_takes() {
        for entry in [
            None,
            Some(json!("late")),
            Some(json!({})),
            Some(json!({"when": null})),
            Some(json!({"when": 3})),
            Some(json!({"when": "Late"})),
            Some(json!({"when": "never"})),
        ] {
            let error = requested_compaction(&saying(entry.clone())).expect_err("refused");
            assert!(
                error.contains("early, normal, late or default"),
                "{entry:?}: {error}"
            );
        }
    }
}
