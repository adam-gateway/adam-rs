//! `context-erase/v1`: a caller has the agent erase one context of theirs (ADR 0118).
//!
//! * A message that **activated** the extension carries `metadata[<URI>] = {"op": "erase"}` and
//!   **starts no run**. Its `contextId` names the context, and nothing else can. The answer is a task
//!   that is already `completed`, with one artifact named `context-erase` whose data part is
//!   `{"erased": n}`: how many tasks went, helpers' included, and 0 when nothing was left.
//! * **Only the caller's own.** The caller is a part of the stored conversation's id
//!   ([`convert::encode_conversation`](crate::convert::encode_conversation)), so the context of
//!   another caller is never found: the answer is the 0 of a context that does not exist. The
//!   anonymous caller is every client and is refused.
//! * **Only the person's own**, where the person gate is on: a task that names a verified person is
//!   erased for that person, or for a member of the project it was asked in. Another person, or a
//!   call that names nobody, is refused and nothing is touched.
//! * Open tasks are cancelled first. A task a worker still holds makes the call `unavailable`: it is
//!   safe to send again, and is meant to be.
//!
//! The contract, and what it does not reach: `docs/reference/extensions/context-erase.md`.

use a2a::Task;
use adam_a2a::{BackendError, CONTEXT_ERASE_EXTENSION, Caller};
use adam_runtime::{RunView, Runtime};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::backend::map_err;
use crate::convert::encode_conversation;
use crate::verified_person::{Said, is_not_theirs, other_person};

/// The name of the artifact of an answer.
const ANSWER: &str = "context-erase";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    op: Op,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Op {
    Erase,
}

/// Answer a message that names the extension.
pub(crate) async fn call(
    runtime: &Runtime,
    agent: &str,
    caller: &Caller,
    said: &Said,
    entry: &Value,
    context_id: Option<&str>,
) -> Result<Task, BackendError> {
    let invalid = |text: &str| Err(BackendError::InvalidParams(text.to_owned()));
    if !caller.has_extension(CONTEXT_ERASE_EXTENSION) {
        return invalid("context-erase/v1 is not activated by this request");
    }
    if caller.subject == Caller::ANONYMOUS {
        return invalid(
            "context-erase/v1 needs an authenticated caller: the anonymous caller is every client",
        );
    }
    let Ok(Entry { op: Op::Erase }) = Entry::deserialize(entry) else {
        return invalid("a context-erase/v1 call is {\"op\": \"erase\"}");
    };
    let Some(context) = context_id.filter(|context| !context.is_empty()) else {
        return invalid("a context-erase/v1 call names its context in `contextId`");
    };
    let theirs = |view: &RunView| !is_not_theirs(view, said);
    let may: Option<adam_runtime::MayErase<'_>> = said.is_some().then_some(&theirs);
    let erased = runtime
        .erase_conversation(agent, &encode_conversation(&caller.subject, context), may)
        .await
        .map_err(map_err)?
        .ok_or_else(other_person)?;
    tracing::info!(erased, "a context was erased at its owner's request");
    Ok(crate::schedules::answer(
        context,
        ANSWER,
        &format!("{erased} erased."),
        json!({ "erased": erased }),
    ))
}
