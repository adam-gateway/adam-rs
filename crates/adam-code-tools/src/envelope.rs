//! Reads the patch format of other coding agents, the one that starts with `*** Begin Patch`.
//!
//! ```text
//! *** Begin Patch
//! *** Update File: src/a.rs
//! @@ fn one
//! -  go
//! +  stop
//! *** Add File: src/b.rs
//! +new
//! *** Delete File: src/c.rs
//! *** End Patch
//! ```
//!
//! Models write it even when they are asked for a unified diff, and git cannot read it. `unified`
//! writes it as a unified diff whose hunks have no numbers; `crate::hunks` then finds their places.
//! Every check on a patch comes after that, so this format can do nothing a unified diff cannot.
//!
//! A person is asked with the paths [`paths`] reads, so a file must have no other way in: a line of a
//! hunk that names a file in the way of a unified diff is refused.

use std::path::Path;

use adam_workspace::SlotDir;

use crate::hunks::file_lines;

/// What a section does to its file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Update,
    Add,
    Delete,
}

/// The change and the path that a section's first line names.
fn section(line: &str) -> Option<(Change, &str)> {
    let rest = line.strip_prefix("*** ")?;
    [
        ("Update File:", Change::Update),
        ("Add File:", Change::Add),
        ("Delete File:", Change::Delete),
    ]
    .into_iter()
    .find_map(|(name, change)| Some((change, rest.strip_prefix(name)?.trim())))
}

/// Whether `patch` is in this format: its first line that is not empty opens it or a file of it, and it
/// names a file in this format's way.
fn is_envelope(patch: &str) -> bool {
    patch
        .lines()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.trim_end() == "*** Begin Patch" || section(line).is_some())
        && patch.lines().any(|line| section(line).is_some())
}

/// The paths that `patch` names, as it writes them, each once; `None` when it is not in this format.
#[must_use]
pub fn paths(patch: &str) -> Option<Vec<String>> {
    if !is_envelope(patch) {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for (_, path) in patch.lines().filter_map(section) {
        if !path.is_empty() && !out.iter().any(|seen| seen == path) {
            out.push(path.to_owned());
        }
    }
    Some(out)
}

/// `path` as git takes it: relative to the root, without a leading `./`.
fn relative<'a>(root: &SlotDir, path: &'a str) -> &'a str {
    let path = Path::new(path)
        .strip_prefix(root.path())
        .ok()
        .and_then(Path::to_str)
        .unwrap_or(path);
    path.strip_prefix("./").unwrap_or(path)
}

/// `patch` as a unified diff, when it is in this format.
///
/// # Errors
///
/// Why it cannot be written as one, for the model.
pub(crate) fn unified(root: &SlotDir, patch: &str) -> Result<Option<String>, String> {
    if !is_envelope(patch) {
        return Ok(None);
    }
    let mut out = String::with_capacity(patch.len() + 64);
    let mut lines = patch.lines().peekable();
    while let Some(line) = lines.next() {
        let Some((change, path)) = section(line) else {
            // The opening line, the closing one, and empty lines between the files.
            if line.trim().is_empty()
                || line.starts_with("*** Begin")
                || line.starts_with("*** End")
            {
                continue;
            }
            return Err(format!(
                "a line of the patch belongs to no file: `{}`. Nothing was changed",
                shown(line)
            ));
        };
        let path = relative(root, path);
        if path.is_empty() {
            return Err("a file of the patch has no path. Nothing was changed".to_owned());
        }
        // The tab ends a name that holds a space.
        let end = if path.contains(' ') { "\t" } else { "" };
        let mut body: Vec<&str> = Vec::new();
        while let Some(line) = lines.next_if(|line| section(line).is_none()) {
            if line.starts_with("*** Move to:") {
                return Err(format!(
                    "a patch cannot move `{path}`: move it with a command. Nothing was changed"
                ));
            }
            if !line.starts_with("*** End") {
                body.push(line);
            }
        }
        while body.last().is_some_and(|line| line.trim().is_empty()) {
            body.pop();
        }
        match change {
            Change::Add => {
                if let Some(line) = body
                    .iter()
                    .find(|line| !line.is_empty() && !line.starts_with('+'))
                {
                    return Err(format!(
                        "every line of the new file `{path}` starts with `+`, and this one does not: `{}`. \
                         Nothing was changed",
                        shown(line)
                    ));
                }
                out.push_str(&format!("--- /dev/null\n+++ b/{path}{end}\n@@\n"));
                push(&mut out, &body);
            }
            Change::Delete => {
                let (text, open_end) = file_lines(root, path).ok_or_else(|| unread(path))?;
                if text.is_empty() {
                    return Err(format!(
                        "`{path}` is empty, and a patch cannot delete it: delete it with a command. \
                         Nothing was changed"
                    ));
                }
                out.push_str(&format!(
                    "--- a/{path}{end}\n+++ /dev/null\n@@ -1,{} +0,0 @@\n",
                    text.len()
                ));
                for line in &text {
                    out.push_str(&format!("-{line}\n"));
                }
                if open_end {
                    out.push_str("\\ No newline at end of file\n");
                }
            }
            Change::Update => {
                file_lines(root, path).ok_or_else(|| unread(path))?;
                out.push_str(&format!("--- a/{path}{end}\n+++ b/{path}{end}\n"));
                push(&mut out, &hunks(path, &body)?);
            }
        }
    }
    Ok(Some(out))
}

/// The hunks of a file that is there, each under one header.
fn hunks<'a>(path: &str, body: &[&'a str]) -> Result<Vec<&'a str>, String> {
    // Some models name the file a second time, as a unified diff does.
    let body = match body {
        [old, new, rest @ ..] if old.starts_with("--- ") && new.starts_with("+++ ") => rest,
        _ => body,
    };
    let mut out: Vec<&str> = Vec::with_capacity(body.len() + 1);
    if body.first().is_some_and(|line| !line.starts_with("@@")) {
        out.push("@@");
    }
    for (at, line) in body.iter().enumerate() {
        let names_a_file = line.starts_with("--- ")
            && body
                .get(at + 1)
                .is_some_and(|next| next.starts_with("+++ "));
        if names_a_file
            || !(line.is_empty()
                || line.starts_with("@@")
                || line.starts_with([' ', '+', '-', '\\']))
        {
            return Err(format!(
                "a line of a hunk of `{path}` cannot be told from the start of another file, or starts with none \
                 of a space, `-` and `+`: `{}`. Nothing was changed",
                shown(line)
            ));
        }
        // Headers under each other name the way to a place, and the last is the nearest.
        if line.starts_with("@@") && out.last().is_some_and(|last| last.starts_with("@@")) {
            out.pop();
        }
        out.push(line);
    }
    Ok(out)
}

fn push(out: &mut String, lines: &[&str]) {
    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
}

fn unread(path: &str) -> String {
    format!(
        "`{path}` is not a text file of the folder that a patch can change. Nothing was changed"
    )
}

fn shown(line: &str) -> String {
    line.chars().take(200).collect()
}
