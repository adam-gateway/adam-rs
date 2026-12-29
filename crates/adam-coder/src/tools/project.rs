//! What a repository says about itself, read by the coder and shown to the model as a **tool
//! result** (ADR 0044, decision 10).
//!
//! * **At prepare** `prepare_workspace` appends the text of the slot's `AGENTS.md`, else `CLAUDE.md`,
//!   else `README.md` ([`at_prepare`]), and after its closing line, when the deployment named an L2
//!   store (`MEMORY_URL`), the repository's approved lessons in a block of their own ([`lessons`]).
//! * **Below the root** the first read tool call that touches a directory with an `AGENTS.md` or a
//!   `CLAUDE.md` gets that file in front of its page ([`nested`]), once per run.
//!
//! The text is the repository's, not the person's: it is never a user message (the agent reads
//! every user message as the person's words and would add the repositories it names to
//! `RunNotes::named_repos`) and never part of the system prompt (that would move the cached
//! prefix). It names no repository the run may use, grants no access tier and approves nothing: the
//! gates read the notes the agent filled from the person's own messages.
//!
//! Finding, reading and rendering the files is `adam_code_tools::instructions`, which a person's own
//! folder uses too. Files are opened through the slot's descriptor ([`SlotDir`]), never by path: a link that stays
//! inside the slot is followed, one that leaves it, a file that is not a regular one (a FIFO is
//! opened without waiting) and text that is not UTF-8 count as absent, with a note. The text is
//! scrubbed before it is cut, so a secret is never cut in half. Names are exact (`AGENTS.md`, not
//! `agents.md`; a case-insensitive file system is not handled specially).
//!
//! **The text cannot forge anything.** Whoever can commit to the repository writes it, so it is
//! shown the way `read_file` shows a file: every line behind its number and a tab, control characters
//! (ESC, `\r`, the C1 range) written `\xNN`. No line of it starts with `[`, so it cannot write the
//! paging line, the closing line of its block, the header of another block or the marker of a
//! shortened history. Numbered lines also make plain that this is file content, and the numbers are
//! the ones `read_file` counts, so `offset=K` of the paging line means what it says. A kept-output
//! pointer planted in it is harmless: the history keeps one only for the id of its own call.
//!
//! **The lessons after the closing line are not the repository's text**: they are what other runs of
//! this repository learnt and a reviewer approved (ADR 0081), read from the L2 store `MEMORY_URL`
//! named and **served by the audience** `repository:<host>/<owner>/<name>` — the three fields of
//! `adam_memory::Repository` from the slot's repository URL ([`audience_of`]), the one convention
//! the promotion pass (M7/M8) records under and this block recalls from. A slot with no repository,
//! or one whose URL names none, serves no lesson; no L2, no active lesson, or a read that fails
//! (warned, never failed: decision 12) leaves the result exactly as it was. Their block sits after
//! the closing line, is cut at [`LESSONS_CAP`] bytes at a whole lesson (the first always shows, as a
//! cut file's first line does) with `[cut: N more lessons]` counting what is left out, and its
//! lines pass the same escaping and clipping as the file's, indented so that none can start at the
//! left margin and forge the note or a header.
//!
//! "Shown" is recorded in [`RunNotes::instructions_shown`] with the id of the call that showed it:
//! the same call shows the text again (a retry of a step whose result was not journaled), any
//! other call does not. The history may shorten what was shown like any old tool result; the
//! header line names the file, and the paging line of a cut text names the call that reads on.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use adam::prelude::*;
use adam_code_tools::Target;
use adam_code_tools::instructions::{
    MAX_PATH_BYTES, NAMES as NESTED_NAMES, NESTED_CAP, ROOT_CAP, Shown, clipped, dirs_touched,
    find_in, render, slash,
};
use adam_llm_agent::paging;
use adam_memory::{Audience, Lesson, Repository};
use adam_workspace::Slot;

use super::named::{key_of_argument, split_key};
use super::notes::MAX_NESTED_INSTRUCTIONS;
use super::{ToolEnv, notes_error};

/// Most bytes of the lessons block shown; the rest is left out and counted by its note
/// ([`render_lessons`]).
pub const LESSONS_CAP: usize = 2 * 1024;

/// The files read at the root of a slot, in order; the first usable one wins.
const ROOT_NAMES: [&str; 3] = ["AGENTS.md", "CLAUDE.md", "README.md"];
/// The heading of the lessons block: its own block, after the instructions' closing line.
const LESSONS_HEADING: &str = "Lessons from earlier runs on this repository:";

/// The audience the slot's repository's lessons are served to: the repository scope's key,
/// `repository:<host>/<owner>/<name>` — the three fields of `adam_memory::Repository`, taken from
/// the slot's repository URL as [`key_of_argument`] names it (http(s) URLs are compared without
/// case, as the workspace's own keys are).
///
/// This is the one convention: the promotion pass (ADR 0081 M7/M8) records a repository's lessons
/// under this audience and this block recalls them from it. Format it here through
/// `adam_memory::Repository::key`, never by hand: a second spelling would split one repository's
/// lessons in two. A URL that names no repository (`None`) serves no lessons.
fn audience_of(url: &str) -> Option<Audience> {
    let key = key_of_argument(url)?;
    let (host, owner, name) = split_key(&key)?;
    Some(Audience::new(Repository::new(host, owner, name).key()))
}

/// What `prepare_workspace` appends after the root instructions block: the repository's approved
/// L2 lessons that are the run's to read, in their own block ([`audience_of`] for who they are served
/// to).
///
/// `None` when the deployment has no L2 (`MEMORY_URL` unset), the slot names no repository, there
/// is no active lesson, or the read fails — a warning, never a failed prepare (ADR 0081 decision
/// 12).
async fn lessons(env: &ToolEnv, ctx: &ToolCtx, slot: &Slot) -> Option<String> {
    let l2 = env.settings.memory.as_ref()?;
    let audience = audience_of(&slot.checkout()?.repo().url)?;
    let found = match l2.of_run(ctx).await {
        Ok(lessons) => lessons.recall(&audience).await,
        // Nobody's run has nobody's lessons: that is how it is meant to be, not a failure.
        Err(adam_memory::MemoryError::NoPerson) => return None,
        Err(error) => Err(error),
    };
    let found = match found {
        Ok(lessons) => lessons,
        Err(error) => {
            tracing::warn!(
                error = %adam_error::report(&error),
                slot = %slot.dir(),
                "the repository's lessons cannot be read; the run goes on without them"
            );
            return None;
        }
    };
    let active: Vec<&Lesson> = found
        .iter()
        .filter(|lesson| lesson.state.is_served())
        .collect();
    if active.is_empty() {
        return None;
    }
    Some(render_lessons(&active, ctx))
}

/// One lesson as lines: its root cause under `- `, its remedy, and its rationale when there is one.
/// Scrubbed first ([`ToolCtx::scrub`], as the file's text is) and only then cut: a secret cut in
/// half would escape the layer that scrubs the result. Every line goes through
/// [`paging::escape_text`] and [`clipped`], and a line of a field past the first is indented like a
/// continuation, so **nothing in a lesson starts at the left margin** and can forge the note, a
/// block's header or the marker of a shortened history.
fn lesson_lines(lesson: &Lesson, ctx: &ToolCtx) -> Vec<String> {
    let mut lines = Vec::new();
    push_field(&mut lines, "- ", &ctx.scrub(&lesson.root_cause));
    push_field(&mut lines, "  remedy: ", &ctx.scrub(&lesson.remedy));
    if !lesson.rationale.is_empty() {
        push_field(&mut lines, "  why: ", &ctx.scrub(&lesson.rationale));
    }
    lines
}

/// The lines of one lesson field: `lead` on its first line, `  ` on the rest.
fn push_field(lines: &mut Vec<String>, lead: &str, text: &str) {
    for (at, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let lead = if at == 0 { lead } else { "  " };
        lines.push(format!(
            "{lead}{}",
            clipped(&paging::escape_text(line.as_bytes()))
        ));
    }
}

/// The lessons as their own block: [`LESSONS_HEADING`], one lesson per group of lines separated by
/// a blank line, and, when the list is over [`LESSONS_CAP`], the `[cut: N more lessons]` note that
/// counts what is not shown.
///
/// Cut at a whole lesson that fits the cap; the first lesson always shows, as the first line of a
/// cut file does.
fn render_lessons(lessons: &[&Lesson], ctx: &ToolCtx) -> String {
    let bodies: Vec<Vec<String>> = lessons
        .iter()
        .map(|lesson| lesson_lines(lesson, ctx))
        .collect();
    let mut shown = 0usize;
    let mut used = 0usize;
    let mut items = String::new();
    for body in &bodies {
        // The lines and the blank line that separates one lesson from the next.
        let size = body
            .iter()
            .map(|line| line.len() + 1)
            .sum::<usize>()
            .saturating_add(1);
        if shown > 0 && used.saturating_add(size) > LESSONS_CAP {
            break;
        }
        if shown > 0 {
            items.push('\n');
        }
        for line in body {
            items.push_str(line);
            items.push('\n');
        }
        used = used.saturating_add(size);
        shown += 1;
    }
    items.truncate(items.trim_end_matches('\n').len());
    let mut out = format!("{LESSONS_HEADING}\n\n{items}");
    let left = lessons.len() - shown;
    if left > 0 {
        let noun = if left == 1 { "lesson" } else { "lessons" };
        out.push_str(&format!("\n[cut: {left} more {noun}]"));
    }
    out
}

/// What `prepare_workspace` appends for the slot it prepared: the instructions of its root, the
/// first time a call makes them (with the repository's approved lessons after them, when the
/// deployment has an L2 store: [`lessons`]), and `None` when there are none or an earlier call
/// showed them.
///
/// # Errors
///
/// The run notes cannot be read or written, or the read was interrupted: a transient error, and a
/// retry of the call shows the text.
pub(super) async fn at_prepare(
    env: &ToolEnv,
    ctx: &ToolCtx,
    slot: &Slot,
) -> Result<Option<String>, ToolError> {
    let run = ctx.run_id().to_string();
    let key = slot.dir().to_owned();
    // `prepare_workspace` runs alone, so nothing changes the notes while this reads them; the write
    // below still goes through `update`, as every write of the notes that a tool makes does.
    let notes = env.notes.load(&run).await.map_err(|e| notes_error(&e))?;
    if !notes.may_show_instructions(&key, ctx.call_id()) {
        return Ok(None);
    }
    let root = Arc::clone(slot.root());
    let found = tokio::task::spawn_blocking(move || find_in(&root, Path::new(""), &ROOT_NAMES))
        .await
        .map_err(|e| ToolError::Transient(format!("the read was interrupted: {e}")))?;
    if found.is_empty() {
        return Ok(None);
    }
    // Scrubbed before it is cut: a secret cut in half would escape the layer that scrubs the result.
    let text = found.text.as_deref().map(|t| ctx.scrub(t));
    // Claimed in one step: of two calls of one turn that read in this repository at the same time,
    // the one that gets here first shows the text, and the other shows nothing.
    let call = ctx.call_id();
    let mine = env
        .notes
        .update(&run, |notes| {
            let mine = notes.may_show_instructions(&key, call);
            if mine {
                notes.record_instructions_shown(&key, call);
            }
            mine
        })
        .await
        .map_err(|e| notes_error(&e))?;
    if !mine {
        return Ok(None);
    }
    let mut shown = render(
        &found,
        text.as_deref(),
        "",
        Shown::Slot(slot.dir()),
        ROOT_CAP,
    );
    // The repository's approved lessons, their own block after the closing line, shown with the
    // instructions and once (the claim above covers both). Never a failure of the prepare: `lessons`
    // warns and answers `None` when the read fails (ADR 0081 decision 12).
    if let Some(block) = lessons(env, ctx, slot).await {
        shown.push_str("\n\n");
        shown.push_str(&block);
    }
    Ok(Some(shown))
}

/// What a call may do with the instruction file below a directory: see [`nested`].
enum Claim {
    /// Show the file; it is recorded as shown by this call.
    Show,
    /// The cap of shown files is reached: say so (this call is the one that says it).
    CapLine,
    /// Another call has it, or the cap line is another call's.
    Nothing,
}

/// The nested project-instructions block `path` touches and has not shown yet, if any: the read
/// tools (`adam_code_tools::find` and `files`, through the coder's `CodeWorkspace`) put it in
/// front of the page of a call that succeeded, and the page stays untouched and last, so its paging
/// line stays the final line of the result. `path` is what the call read or looked in (`None`: all
/// of the slot, which touches no directory below the root). A caller that shows several paths in
/// one result asks for each in turn: the first file of a directory claims its block, and the files
/// after it get `None`.
///
/// Only repository slots have instructions: a scratch project is the run's own.
///
/// # Errors
///
/// As [`at_prepare`].
pub(super) async fn nested(
    env: &ToolEnv,
    ctx: &ToolCtx,
    slot: &Slot,
    path: Option<&str>,
    target: Target,
) -> Result<Option<String>, ToolError> {
    let Some(path) = path.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    if slot.worktree().is_none() {
        return Ok(None);
    }
    let root = Arc::clone(slot.root());
    let wanted = path.to_owned();
    let dirs = tokio::task::spawn_blocking({
        let root = Arc::clone(&root);
        move || dirs_touched(&root, &wanted, target)
    })
    .await
    .map_err(|e| ToolError::Transient(format!("the read was interrupted: {e}")))?;
    if dirs.is_empty() {
        return Ok(None);
    }
    let run = ctx.run_id().to_string();
    let notes = env.notes.load(&run).await.map_err(|e| notes_error(&e))?;
    let call = ctx.call_id();
    let candidates: Vec<PathBuf> = dirs
        .into_iter()
        .filter(|dir| notes.may_show_instructions(&format!("{}/{}", slot.dir(), slash(dir)), call))
        .collect();
    if candidates.is_empty() {
        return Ok(None);
    }
    let hit = tokio::task::spawn_blocking(move || {
        candidates.into_iter().find_map(|dir| {
            let found = find_in(&root, &dir, &NESTED_NAMES);
            (!found.is_empty()).then_some((dir, found))
        })
    })
    .await
    .map_err(|e| ToolError::Transient(format!("the read was interrupted: {e}")))?;
    let Some((dir, found)) = hit else {
        return Ok(None);
    };
    let dir = slash(&dir);
    let key = format!("{}/{dir}", slot.dir());
    // A run is shown a few files below the roots, not every one a repository has: past the cap
    // one line says so, once, and the files stay readable.
    // Decided and recorded in one step, so that calls of one turn that read below the same directory
    // at the same time show its file once, and the cap holds.
    let claim = env
        .notes
        .update(&run, |notes| {
            if !notes.instructions_shown.contains_key(&key) && notes.nested_cap_reached() {
                match notes.instructions_cap_noted.as_deref() {
                    Some(c) if c != call => Claim::Nothing,
                    Some(_) => Claim::CapLine,
                    None => {
                        notes.instructions_cap_noted = Some(call.to_owned());
                        Claim::CapLine
                    }
                }
            } else if notes.may_show_instructions(&key, call) {
                notes.record_instructions_shown(&key, call);
                Claim::Show
            } else {
                Claim::Nothing
            }
        })
        .await
        .map_err(|e| notes_error(&e))?;
    match claim {
        Claim::Nothing => return Ok(None),
        Claim::CapLine => {
            return Ok(Some(format!(
                "Further project instruction files exist below the root and are not shown (a run is \
                 shown {MAX_NESTED_INSTRUCTIONS}): read them with read_file."
            )));
        }
        Claim::Show => {}
    }
    // A very long path would be written three times into the result: the file is left to be read.
    if paging::escape_name(format!("{dir}/{}", found.name).as_bytes()).len() > MAX_PATH_BYTES {
        return Ok(Some(
            "A project instruction file below a directory with a very long path is not shown: \
             read it with read_file."
                .to_owned(),
        ));
    }
    // The call reads that very file: it is the page, and is shown once.
    if target == Target::File
        && found.text.is_some()
        && slash(Path::new(path)) == format!("{dir}/{}", found.name)
    {
        return Ok(None);
    }
    let text = found.text.as_deref().map(|t| ctx.scrub(t));
    Ok(Some(render(
        &found,
        text.as_deref(),
        &dir,
        Shown::Slot(slot.dir()),
        NESTED_CAP,
    )))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// The audience is the repository scope's key, `repository:<host>/<owner>/<name>`: the three
    /// fields of `adam_memory::Repository` from the slot's repository URL, as the promotion pass
    /// (ADR 0081 M7/M8) records a repository's lessons under. A URL that names no repository serves
    /// no lessons.
    #[test]
    fn the_audience_of_a_repository_is_its_scope_key() {
        for (url, want) in [
            (
                "https://github.com/Acme/Widgets.git",
                "repository:github.com/acme/widgets",
            ),
            (
                "https://git.example.com:8443/acme/lib",
                "repository:git.example.com_8443/acme/lib",
            ),
        ] {
            assert_eq!(
                audience_of(url).unwrap().as_str(),
                want,
                "{url}: one audience whatever case the URL carries"
            );
        }
        // A local path is named too (local/<its hash>/<name>), and a text that is no repository
        // URL is not.
        let local = audience_of("/srv/remotes/remote.git").unwrap();
        assert!(
            local.as_str().starts_with("repository:local/") && local.as_str().ends_with("/remote"),
            "{:?}",
            local.as_str()
        );
        for none in ["", "owner/name", "ssh://git@github.com/acme/lib.git"] {
            assert!(audience_of(none).is_none(), "{none:?} names no repository");
        }
    }
}
