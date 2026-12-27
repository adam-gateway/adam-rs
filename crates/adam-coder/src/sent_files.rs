//! A reply that says a file went to the person when none did.
//!
//! A file reaches the person only through a tool that hands it over (`share_file`, or an MCP tool's
//! file). A model that wrote an archive in the worktree sometimes ends with "it is attached to this
//! conversation" and never calls the tool (2026-12-27). The person then looks for a file that is
//! nowhere. The model is told once and sends it or says so ([`SEND_OR_SAY`]); when nothing
//! went out after that either, the reply gets a line that says so ([`NOTHING_SENT`]).
//!
//! What is read are the words, in the languages of [`HANDED_OVER`]. A claim in another language, or
//! one that names no file, is not seen: this lowers the number of false claims, it proves nothing.

use adam_llm_agent::Conversation;
use adam_model::Message;

/// The turn a model gets when its reply says that a file went out and none did. It is no saying of
/// the person's (`person_sayings` leaves it out).
pub const SEND_OR_SAY: &str = "Your reply says that the person has a file, and no file went out: writing \
    a file in the worktree sends nothing. Send each file you named now with `share_file` (one call a \
    file; make an archive first when it is a folder). Then answer with one short line that names what \
    was sent. If a file cannot be sent, say so plainly in that line, and why. The person has your \
    reply, so do not repeat it. If your reply meant no file of yours, answer only `OK`.";

/// What a reply ends with when the model was told and still nothing was sent.
pub const NOTHING_SENT: &str = "No file was sent with this answer.";

/// How a reply says that a file is with the person: English, German, French, Spanish, Portuguese.
const HANDED_OVER: &[&str] = &[
    "attached",
    "attachment",
    "download",
    "shared with you",
    "shared the",
    "sent you",
    "in this conversation",
    "in this chat",
    "angehängt",
    "im anhang",
    "beigefügt",
    "herunterladen",
    "ci-joint",
    "pièce jointe",
    "en pièces jointes",
    "télécharger",
    "adjunt",
    "descargar",
    "em anexo",
    "anexad",
    "baixar",
];

/// Words that make a sentence say something else: that it did not happen, or that the person sent it.
const SAYS_OTHERWISE: &[&str] = &[
    "not ",
    "n't",
    "cannot",
    "unable",
    "you attached",
    "you've attached",
    "you sent",
    "you shared",
    "you uploaded",
    "your attachment",
    "your upload",
    "pull request",
    "nicht",
    "kein",
    " pas ",
    "du angehängt",
    "sie angehängt",
    "vous avez",
    "tu as",
    "no se ",
    "não ",
];

/// Whether the reply `text` says that a file went to the person and none of the files it names did.
pub fn claims_a_file(state: &Conversation, text: &str) -> bool {
    let said = without_fences(text);
    if !said.split(['\n', '.', '!']).any(says_handed_over) && !said.lines().any(says_handed_over) {
        return false;
    }
    let named = files_named(&said);
    if named.is_empty() || sent_since_the_person_wrote(state) {
        return false;
    }
    // One handed over earlier in the conversation is still there.
    let sent: Vec<String> = sent_lines(&state.messages).map(str::to_lowercase).collect();
    !named
        .iter()
        .any(|name| sent.iter().any(|line| line.contains(name.as_str())))
}

/// Whether a file went out since the person's last message.
pub fn sent_since_the_person_wrote(state: &Conversation) -> bool {
    let from = state
        .messages
        .iter()
        .rposition(|m| matches!(m, Message::User { .. }) && m.text() != SEND_OR_SAY)
        .unwrap_or(0);
    sent_lines(&state.messages[from..]).next().is_some()
}

/// What every tool that hands a file over answers (`Artifact::shared_line`, `by_reference_line`).
fn sent_lines(messages: &[Message]) -> impl Iterator<Item = &str> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::Tool {
                content,
                is_error: false,
                ..
            } => Some(content.as_str()),
            _ => None,
        })
        .flat_map(str::lines)
        .filter(|line| line.starts_with("Shared "))
}

fn says_handed_over(sentence: &str) -> bool {
    let sentence = format!("{} ", sentence.to_lowercase());
    HANDED_OVER.iter().any(|words| sentence.contains(words))
        && !SAYS_OTHERWISE.iter().any(|words| sentence.contains(words))
}

/// `text` without its fenced code blocks. Inline code stays: that is how a file is named.
fn without_fences(text: &str) -> String {
    let mut fenced = false;
    let mut kept = String::with_capacity(text.len());
    for line in text.lines() {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            fenced = !fenced;
        } else if !fenced {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    kept
}

/// The names of files in `text`, in lower case and without their folder: a word with an extension
/// that starts with a letter. An address is none.
fn files_named(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || "`*()[]<>\"',;:|".contains(c))
        .filter(|word| !word.contains("//") && !word.starts_with("www."))
        .filter_map(|word| {
            let word = word.trim_end_matches(['.', '!', '?']);
            let name = word.rsplit('/').next().unwrap_or(word);
            let (stem, extension) = name.rsplit_once('.')?;
            let known = !stem.is_empty()
                && (2..=10).contains(&extension.len())
                && extension.chars().all(|c| c.is_ascii_alphanumeric())
                && extension.starts_with(|c: char| c.is_ascii_alphabetic());
            known.then(|| name.to_lowercase())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(messages: Vec<Message>) -> Conversation {
        Conversation {
            messages: messages.into(),
            ..Conversation::default()
        }
    }

    fn shared(line: &str) -> Message {
        Message::Tool {
            call_id: "c1".into(),
            content: line.into(),
            is_error: false,
            images: Vec::new(),
            extra_content: None,
        }
    }

    const CLAIM: &str = "The project is ready.\n\nIt is attached to this conversation:\n\n- `nde-rencontres.tar.gz` (43 KiB)";

    #[test]
    fn a_claim_with_no_file_sent_is_seen_in_each_language() {
        let asked = after(vec![Message::user_text("Send me the zip")]);
        for said in [
            CLAIM,
            "You can download project.zip now.",
            "Die Datei projekt.zip ist angehängt.",
            "Le fichier projet.zip est en pièce jointe.",
            "El archivo proyecto.zip está adjunto.",
            "O arquivo projeto.zip está em anexo.",
        ] {
            assert!(claims_a_file(&asked, said), "{said}");
        }
    }

    #[test]
    fn a_reply_that_says_something_else_is_left_alone() {
        let asked = after(vec![Message::user_text("Look at this")]);
        for said in [
            "I wrote src/main.rs and it compiles.",
            "I could not attach project.zip: it is 12 MiB, so it is not attached.",
            "The report.pdf you attached has three pages.",
            "The chart is attached to the pull request as chart.svg.",
            "Everything is attached.",
            "Run this:\n\n```sh\n# download it\ncurl -O file.zip\n```",
            "The docs are at https://example.org/download/guide.html",
        ] {
            assert!(!claims_a_file(&asked, said), "{said}");
        }
    }

    #[test]
    fn a_file_that_went_out_backs_the_claim_now_and_later() {
        let sent = "Shared nde-rencontres.tar.gz (43.0 KiB, application/gzip).";
        let now = after(vec![Message::user_text("Send it"), shared(sent)]);
        assert!(!claims_a_file(&now, CLAIM));
        let later = after(vec![
            Message::user_text("Send it"),
            shared(sent),
            Message::user_text("Where is it?"),
        ]);
        assert!(!claims_a_file(&later, CLAIM));
        assert!(claims_a_file(
            &later,
            "Another one, other.zip, is attached."
        ));
    }

    #[test]
    fn the_turn_that_asks_for_the_file_is_not_the_persons() {
        let told = after(vec![
            Message::user_text("Send it"),
            shared("Shared a.zip (1.0 KiB, application/zip)."),
            Message::user_text(SEND_OR_SAY),
        ]);
        assert!(sent_since_the_person_wrote(&told));
    }
}
