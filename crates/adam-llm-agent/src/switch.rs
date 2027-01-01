//! A run that goes on at another model, gateway or wire (ADR 0097, decision 5, amended
//! 2026-11-29).
//!
//! The loop records the binding of each model call it makes ([`LastCall`]). Before the next call it
//! compares that binding with the one the call is about to use ([`classify`]); a difference is a
//! switch ([`SwitchKind`]), and the run tells the person what it costs, and, by default, waits for
//! a yes before it calls ([`SwitchConfirm`](adam_model::SwitchConfirm)). Every switch is a journal
//! record ([`SwitchRecord`]): the notice is a journaled step and so is the person's answer, so a
//! replay after a crash neither asks twice nor calls the model before the decision.

use adam_model::Wire;
use adam_questions::{Answers, FileLookup, QuestionSet, validate_answers_with};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The tool name a switch's question carries in [`PendingQuestion::tool`](crate::PendingQuestion):
/// there is no tool, and no tool's step is ended when the person answers.
pub const MODEL_SWITCH_TOOL: &str = "adam.model-switch";

/// What a model call was made to: the model alias, the wire of the client and the id of its
/// endpoint. What a provider's opaque items are bound to ([`adam_model::ProviderTurn`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallBinding {
    /// The model alias the request named.
    pub model: String,
    /// The wire of the client.
    pub wire: Wire,
    /// The stable id of the client's endpoint ([`adam_model::ModelClient::endpoint`]); absent when
    /// the client does not say, and then never compared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

/// The binding of the last model call of a run, and what the call said of its prompt: the base of
/// the estimate a switch warns with. Carried by a run that continues this one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastCall {
    /// What the call was made to.
    pub binding: CallBinding,
    /// The prompt tokens the call was charged for, cached ones included.
    #[serde(default)]
    pub input_tokens: u64,
    /// The part of them read from the provider's cache, when the provider said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
}

/// What differs between the last call's binding and the next one's. Closed on purpose: a new kind
/// must fail to compile in every host that matches on it. When several differ, the dearest wins
/// (wire, then gateway, then model).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchKind {
    /// The same wire and the same endpoint, another model: the cache is lost (it is per model) and
    /// so are the provider's items for the old one.
    Model,
    /// The same wire, another endpoint (another gateway): nothing the provider kept is reused.
    Gateway,
    /// Another wire: the conversation is rendered anew from its neutral fields.
    Wire,
}

impl SwitchKind {
    /// The word a record and a log spell it with.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Gateway => "gateway",
            Self::Wire => "wire",
        }
    }
}

/// Who made the switch: decides whether the run may ask. Closed on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchOrigin {
    /// A message picked another model (`model-pick/v1`).
    Pick,
    /// The endpoint refused the model as locked and the run continues on its fallback (ADR 0064):
    /// nobody chose it, so it never waits.
    Fallback,
    /// The deployment changed under the run (another gateway, wire or default model since the last
    /// call).
    Config,
}

/// What became of a switch. Closed on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchDecision {
    /// The run told the person and went on (`MODEL_SWITCH_CONFIRM=off`, a switch nobody chose, a
    /// pick its person confirmed before the message was sent, a run nobody can answer).
    Warned,
    /// The run asked and waits for the answer.
    Asked,
    /// The person said yes: the run calls the new binding.
    Confirmed,
    /// The person said anything else: the run stays on the old binding, or ends when it cannot.
    Declined,
}

/// A switch, as the journal and the run's state hold it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchRecord {
    /// The id of the notice, and of the question when the run asked (`switch:<turn>:<n>`).
    pub id: String,
    /// The turn of the call the switch precedes ([`Conversation::turns`](crate::Conversation::turns)).
    pub turn: u32,
    /// The binding of the last call.
    pub from: CallBinding,
    /// The binding the next call would use.
    pub to: CallBinding,
    /// What differs.
    pub kind: SwitchKind,
    /// Who made it.
    pub origin: SwitchOrigin,
    /// The prompt tokens of the last call, which the new binding reads uncached; `0` when unknown.
    #[serde(default)]
    pub prompt_tokens: u64,
    /// The part of them the last call read from the cache, when it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    /// The conversation is over what the new model may hold, so its older turns are summed up before
    /// the call, by the model that held them when it can.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sums_up: bool,
    /// The alias a refusal keeps the run on, when the deployment still serves it; absent when it
    /// does not (a refusal then ends the run).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<String>,
    /// What became of it.
    pub decision: SwitchDecision,
}

/// A switch the run asked about and waits on ([`Conversation::pending_switch`](crate::Conversation::pending_switch)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSwitch {
    /// The switch, with decision [`SwitchDecision::Asked`].
    pub record: SwitchRecord,
}

/// A refusal's effect on the model a run's context names: while the context still names `declined`
/// the run calls `keep`; a message that names another model ends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelHold {
    /// The alias the context names and the person refused.
    pub declined: String,
    /// The alias the run stays on.
    pub keep: String,
}

/// What differs between two bindings, `None` when nothing the run should warn about does.
///
/// Endpoints are compared only when both are known: a client that does not say its endpoint is
/// never reported as having changed gateway.
#[must_use]
pub fn classify(from: &CallBinding, to: &CallBinding) -> Option<SwitchKind> {
    if from.wire != to.wire {
        return Some(SwitchKind::Wire);
    }
    if let (Some(a), Some(b)) = (&from.endpoint, &to.endpoint)
        && a != b
    {
        return Some(SwitchKind::Gateway);
    }
    (from.model != to.model).then_some(SwitchKind::Model)
}

/// What the switch is and costs, in few plain words: what the person reads in the step and, when the run asks in words, at
/// the head of the question.
#[must_use]
pub fn warning(record: &SwitchRecord) -> String {
    let from = &record.from.model;
    let to = &record.to.model;
    let moved = match record.kind {
        SwitchKind::Model => format!("This chat moves from `{from}` to `{to}`."),
        SwitchKind::Gateway => {
            format!("This chat moves to another gateway, to call `{to}` (it was `{from}`).")
        }
        SwitchKind::Wire => format!(
            "This chat moves from the `{}` protocol to `{}`, to call `{to}` (it was `{from}`).",
            record.from.wire, record.to.wire
        ),
    };
    format!("{moved} {}", cost(record))
}

/// What a yes costs. The rest (the lost cache, what the provider kept for the old model) is in the docs and in the record.
fn cost(record: &SwitchRecord) -> String {
    let size = match record.prompt_tokens {
        0 => String::new(),
        tokens => format!(", about {} tokens", rounded(tokens)),
    };
    if record.sums_up {
        let who = match &record.keep {
            Some(keep) => format!("`{keep}`"),
            None => format!("`{}`", record.to.model),
        };
        return format!(
            "This chat is too long to hand to `{}` whole{size}. First {who} sums up the older \
             messages, and the next answer goes on from that summary. You still see every message.",
            record.to.model
        );
    }
    format!("The next answer reads the whole chat again at full price{size}.")
}

/// What the person reads when their newest message alone is more than the model they picked can read.
pub(crate) fn too_long(model: &str, tokens: u64, window: u64) -> String {
    format!(
        "`{model}` cannot read this message: it is about {} tokens long, and `{model}` reads {} at \
         most. Pick a model that reads more, or send less.",
        rounded(tokens),
        grouped(window)
    )
}

/// `16288` as `16,000`: two figures that count, and commas between the thousands.
fn rounded(tokens: u64) -> String {
    let unit = 10u64.pow(tokens.checked_ilog10().unwrap_or(0).saturating_sub(1));
    grouped(tokens.saturating_add(unit / 2) / unit * unit)
}

/// `n` with commas between the thousands.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The id of the one question of a switch's set ([`question_set`]).
const QUESTION_ID: &str = "switch";
/// The ids of its two options, the ones every yes or no of this workspace has.
const YES: &str = "yes";
const NO: &str = "no";

/// The question as a set of `questions/v1`: a yes or a no, under the warning, so that a client draws two choices and not a
/// box to type in. `None` when the names in it break a limit of the contract: the question then goes out in words alone.
#[must_use]
pub fn question_set(record: &SwitchRecord) -> Option<Value> {
    let no = match &record.keep {
        Some(keep) => format!("No, keep {keep}"),
        None => "No, end this run".to_owned(),
    };
    let set: QuestionSet = serde_json::from_value(json!({
        "v": adam_questions::limits::VERSION,
        "askId": format!("ask-{}", record.id),
        // The question and its answers name both models already.
        "intro": match record.kind {
            SwitchKind::Model => cost(record),
            SwitchKind::Gateway | SwitchKind::Wire => warning(record),
        },
        "questions": [{
            "id": QUESTION_ID,
            "kind": "single",
            "prompt": format!("Switch to {}?", record.to.model),
            "options": [{"id": YES, "label": "Yes, switch"}, {"id": NO, "label": no}],
        }],
    }))
    .ok()?;
    set.validate().ok()?;
    serde_json::to_value(set).ok()
}

/// What an inbound `payload` answers to the switch's set `ui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetAnswer {
    /// It holds no answer to a set: its words are the answer.
    Words,
    /// Yes.
    Yes,
    /// No, Not now, or an answer of the person's own.
    No,
    /// An answer to another set, or one that breaks a rule: it decides nothing.
    Stranger,
}

/// Read the answer in `payload` against the set `ui`, with the checks of the contract.
pub(crate) fn read_answer(ui: Option<&Value>, payload: &Value) -> SetAnswer {
    let Some(raw) = payload.get(crate::QUESTIONS_ANSWER_KEY) else {
        return SetAnswer::Words;
    };
    let set = ui.and_then(|ui| QuestionSet::deserialize(ui).ok());
    let (Some(set), Ok(answers)) = (set, Answers::deserialize(raw)) else {
        return SetAnswer::Stranger;
    };
    if validate_answers_with(&set, &answers, |_| FileLookup::NotInThread).is_err() {
        return SetAnswer::Stranger;
    }
    let yes = answers.answers.iter().any(|answer| {
        answer.id == QUESTION_ID
            && answer.other.is_none()
            && answer.choices.as_deref() == Some(&[YES.to_owned()])
    });
    if yes { SetAnswer::Yes } else { SetAnswer::No }
}

/// The question a person reads when the run asks: the warning, then what each answer does. A client that draws the set
/// ([`question_set`]) shows that in its place.
#[must_use]
pub fn question(record: &SwitchRecord) -> String {
    let refusal = match &record.keep {
        Some(keep) => format!("any other answer keeps `{keep}`"),
        None => format!(
            "any other answer ends this run, because `{}` is not served here any more",
            record.from.model
        ),
    };
    format!(
        "{}\n\nSwitch to `{}`? Answer yes to switch; {refusal}.",
        warning(record),
        record.to.model
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // a test asserts by unwrapping

    use super::*;

    fn at(model: &str, wire: Wire, endpoint: Option<&str>) -> CallBinding {
        CallBinding {
            model: model.into(),
            wire,
            endpoint: endpoint.map(str::to_owned),
        }
    }

    #[test]
    fn each_kind_is_found_and_the_dearest_wins() {
        let base = at("a", Wire::Responses, Some("gw1"));
        assert_eq!(classify(&base, &base), None);
        assert_eq!(
            classify(&base, &at("b", Wire::Responses, Some("gw1"))),
            Some(SwitchKind::Model)
        );
        assert_eq!(
            classify(&base, &at("a", Wire::Responses, Some("gw2"))),
            Some(SwitchKind::Gateway)
        );
        assert_eq!(
            classify(&base, &at("b", Wire::Responses, Some("gw2"))),
            Some(SwitchKind::Gateway)
        );
        assert_eq!(
            classify(&base, &at("b", Wire::Chat, Some("gw2"))),
            Some(SwitchKind::Wire)
        );
    }

    #[test]
    fn an_endpoint_nobody_named_is_never_a_gateway_switch() {
        let known = at("a", Wire::Chat, Some("gw1"));
        let unknown = at("a", Wire::Chat, None);
        assert_eq!(classify(&known, &unknown), None);
        assert_eq!(classify(&unknown, &known), None);
    }

    fn record(kind: SwitchKind, keep: Option<&str>) -> SwitchRecord {
        SwitchRecord {
            id: "switch:3:0".into(),
            turn: 3,
            from: at("old-model", Wire::Chat, None),
            to: at("new-model", Wire::Responses, None),
            kind,
            origin: SwitchOrigin::Pick,
            prompt_tokens: 12_000,
            cached_input_tokens: Some(11_000),
            sums_up: false,
            keep: keep.map(str::to_owned),
            decision: SwitchDecision::Asked,
        }
    }

    #[test]
    fn the_warning_names_the_costs_in_plain_words() {
        let words = warning(&record(SwitchKind::Wire, Some("old-model")));
        for part in [
            "`old-model`",
            "`new-model`",
            "protocol",
            "at full price, about 12,000 tokens.",
        ] {
            assert!(words.contains(part), "{part}: {words}");
        }
        let mut unknown = record(SwitchKind::Model, None);
        unknown.prompt_tokens = 0;
        assert_eq!(
            warning(&unknown),
            "This chat moves from `old-model` to `new-model`. The next answer reads the whole chat again at full price."
        );
    }

    #[test]
    fn a_count_is_rounded_to_what_a_person_reads() {
        for (tokens, words) in [
            (7, "7"),
            (94, "94"),
            (999, "1,000"),
            (16_288, "16,000"),
            (1_250_000, "1,300,000"),
        ] {
            assert_eq!(rounded(tokens), words);
        }
        assert!(!rounded(u64::MAX).is_empty());
    }

    #[test]
    fn the_question_says_what_a_refusal_does() {
        assert!(
            question(&record(SwitchKind::Model, Some("old-model")))
                .contains("any other answer keeps `old-model`")
        );
        assert!(
            question(&record(SwitchKind::Model, None)).contains("any other answer ends this run")
        );
    }

    #[test]
    fn the_set_is_a_yes_or_a_no_that_says_what_a_no_does() {
        let set = question_set(&record(SwitchKind::Model, Some("old-model"))).unwrap();
        assert_eq!(set["askId"], "ask-switch:3:0");
        assert_eq!(
            set["intro"],
            "The next answer reads the whole chat again at full price, about 12,000 tokens."
        );
        assert!(!set.to_string().contains("Answer yes"), "{set}");
        let question = &set["questions"][0];
        assert_eq!(question["kind"], "single");
        assert_eq!(question["prompt"], "Switch to new-model?");
        assert_eq!(
            question["options"],
            json!([{"id": "yes", "label": "Yes, switch"}, {"id": "no", "label": "No, keep old-model"}])
        );
        let ends = question_set(&record(SwitchKind::Wire, None)).unwrap();
        assert_eq!(
            ends["questions"][0]["options"][1]["label"],
            "No, end this run"
        );
    }

    #[test]
    fn a_name_too_long_for_a_set_is_asked_in_words() {
        let mut long = record(SwitchKind::Model, None);
        long.to.model = "m".repeat(300);
        assert_eq!(question_set(&long), None);
    }

    #[test]
    fn only_a_yes_to_this_very_set_is_a_yes() {
        let set = question_set(&record(SwitchKind::Model, Some("old-model")));
        let read = |answer: Value| {
            read_answer(
                set.as_ref(),
                &json!({"text": "yes", "questionsAnswer": answer}),
            )
        };
        let chose = |ask: &str, option: &str| json!({"askId": ask, "answers": [{"id": "switch", "choices": [option]}]});
        assert_eq!(read(chose("ask-switch:3:0", "yes")), SetAnswer::Yes);
        assert_eq!(read(chose("ask-switch:3:0", "no")), SetAnswer::No);
        assert_eq!(
            read(json!({"askId": "ask-switch:3:0", "skipped": true})),
            SetAnswer::No
        );
        assert_eq!(
            read(json!({"askId": "ask-switch:3:0", "answers": [{"id": "switch", "other": "yes"}]})),
            SetAnswer::No
        );
        assert_eq!(read(chose("ask-c1", "yes")), SetAnswer::Stranger);
        assert_eq!(read(chose("ask-switch:3:0", "maybe")), SetAnswer::Stranger);
        assert_eq!(read(json!("yes")), SetAnswer::Stranger);
        assert_eq!(
            read_answer(set.as_ref(), &json!({"text": "yes"})),
            SetAnswer::Words
        );
    }

    #[test]
    fn a_chat_that_is_too_long_says_who_sums_it_up() {
        let mut record = SwitchRecord {
            id: "switch:0:0".into(),
            turn: 0,
            from: at("large", Wire::Responses, None),
            to: at("small", Wire::Responses, None),
            kind: SwitchKind::Model,
            origin: SwitchOrigin::Pick,
            prompt_tokens: 151_234,
            cached_input_tokens: None,
            sums_up: true,
            keep: Some("large".into()),
            decision: SwitchDecision::Asked,
        };
        let words = warning(&record);
        for part in [
            "about 150,000 tokens",
            "First `large` sums up",
            "every message",
        ] {
            assert!(words.contains(part), "{part}: {words}");
        }
        assert!(!words.contains("full price"), "{words}");
        // The old one is not served any more: the new one does it.
        record.keep = None;
        assert!(warning(&record).contains("First `small` sums up"));
    }
}
