//! Places the hunks of a patch that names no line numbers.
//!
//! A model often writes a hunk's header as a bare `@@`, or as `@@` and a line of the file (the form
//! other coding agents take), and git refuses both. The lines of the hunk say where it goes: the
//! context and the removed lines stand in the file. [`placed`] finds them and writes the headers git
//! reads. A patch whose every hunk has its numbers is left to git as it is.
//!
//! It guesses nothing: a hunk whose lines are in the file nowhere, or in several places with nothing
//! that tells them apart, is refused with the lines it could be at. The lines are compared exactly
//! first, then without the blanks at their ends; the header's own line, when it has one, is where
//! the search starts, and a hunk is looked for after the one before it, then in the whole file. A file
//! the patch creates has its added lines counted.

use std::io::Read as _;

use adam_workspace::SlotDir;

use crate::confine::open_for_read;

/// A file larger than this is not searched for a hunk's place.
const MAX_FILE: u64 = 4 * 1024 * 1024;
/// Most places a refusal lists.
const MAX_PLACES: usize = 8;

/// What a hunk's header says.
enum Header<'a> {
    /// `@@ -1,2 +1,3 @@`: git's.
    Numbered(usize),
    /// `@@`, or `@@ <a line of the file>`.
    Bare(&'a str),
}

fn header(line: &str) -> Option<Header<'_>> {
    let rest = line.strip_prefix("@@")?;
    let rest = rest.trim();
    if let Some(ranges) = rest.strip_prefix('-')
        && let Some((old, new)) = ranges.split_once(" +")
        && let Ok(start) = old.split(',').next().unwrap_or("").parse()
        && new.starts_with(|c: char| c.is_ascii_digit())
    {
        return Some(Header::Numbered(start));
    }
    Some(Header::Bare(rest.trim_end_matches("@@").trim()))
}

/// A mark that closes a file or a patch in the format of other coding agents. Models end a unified
/// diff with it. A line of a hunk's body starts with its sign, so it is never one.
fn closes(line: &str) -> bool {
    // `*** End Patch`, `*** End of File`, and what models make of the two (`*** End of Patch`).
    line.get(..7)
        .is_some_and(|start| start.eq_ignore_ascii_case("*** End"))
}

/// The path of a `--- ` or `+++ ` line as `git apply` takes it (`-p1`), or `None` for `/dev/null`.
fn path_of(rest: &str) -> Option<&str> {
    let path = rest.split('\t').next().unwrap_or("").trim();
    if path == "/dev/null" {
        return None;
    }
    path.split_once('/').map(|(_, path)| path)
}

/// One file's text, and how far its hunks went.
struct Target {
    shown: String,
    lines: Vec<String>,
    /// The file's last line has no line break.
    open_end: bool,
    /// The first line a next hunk is looked for at, from 0.
    from: usize,
    /// The hunks so far, in the patch's order.
    hunks: Vec<Hunk>,
}

/// A hunk that has its place.
struct Hunk {
    /// Its first line in the file, from 0.
    at: usize,
    old_len: usize,
    new_len: usize,
    text: String,
}

/// The lines of a text file of `root`, and whether its last one has no line break; `None` for a file
/// that is not there, is too large or is not text.
pub(crate) fn file_lines(root: &SlotDir, path: &str) -> Option<(Vec<String>, bool)> {
    let (file, meta) = open_for_read(root, path).ok()?;
    if !meta.is_file() || meta.size() > MAX_FILE {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_FILE).read_to_string(&mut text).ok()?;
    let open_end = !text.is_empty() && !text.ends_with('\n');
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    if !open_end {
        lines.pop();
    }
    Some((lines, open_end))
}

fn target(root: &SlotDir, path: &str) -> Option<Target> {
    let (lines, open_end) = file_lines(root, path)?;
    Some(Target {
        shown: path.to_owned(),
        lines,
        open_end,
        from: 0,
        hunks: Vec::new(),
    })
}

impl Target {
    /// Where `old` stands from the line `from` on.
    fn places(&self, old: &[&str], from: usize, blanks: bool) -> Vec<usize> {
        let same = |file: &str, line: &str| {
            if blanks {
                file.trim_end() == line.trim_end()
            } else {
                file.strip_suffix('\r').unwrap_or(file) == line.strip_suffix('\r').unwrap_or(line)
            }
        };
        if old.is_empty() || old.len() > self.lines.len() {
            return Vec::new();
        }
        (from..=self.lines.len() - old.len())
            .filter(|at| {
                old.iter()
                    .zip(&self.lines[*at..])
                    .all(|(line, file)| same(file, line))
            })
            // A line belongs to one hunk.
            .filter(|at| {
                self.hunks
                    .iter()
                    .all(|hunk| at + old.len() <= hunk.at || hunk.at + hunk.old_len <= *at)
            })
            .collect()
    }

    /// The line `old` starts at, from 0.
    fn find(&self, head: &Header<'_>, old: &[&str]) -> Result<usize, String> {
        let shown = &self.shown;
        if old.is_empty() {
            return Err(format!(
                "a hunk of `{shown}` has only added lines and no line number, so its place is not \
                 known: nothing was changed. Put the lines around it in the hunk"
            ));
        }
        // The line the header names is where to look from.
        let from = match head {
            Header::Bare(near) if !near.is_empty() => self.lines[self.from.min(self.lines.len())..]
                .iter()
                .position(|line| line.contains(near))
                .map(|at| self.from + at),
            _ => None,
        };
        let start = from.unwrap_or(self.from);
        let look = |start: usize| {
            [false, true]
                .into_iter()
                .map(|blanks| self.places(old, start, blanks))
                .find(|places| !places.is_empty())
                .unwrap_or_default()
        };
        let mut places = look(start);
        // The hunks of a file need not be in its order: one that is not further down is looked for in
        // the whole file, and then its lines must tell its place alone.
        let above = places.is_empty() && start > 0;
        if above {
            places = look(0);
        }
        match (places.as_slice(), head) {
            ([], _) => Err(format!(
                "a hunk of `{shown}` is not in the file, and nothing was changed: \
                 its first line is `{}`. Read the file again with read_file and make the lines match \
                 it exactly",
                old[0].trim_end().chars().take(200).collect::<String>()
            )),
            ([only], _) => Ok(*only),
            (many, Header::Numbered(line)) => Ok(*many
                .iter()
                .min_by_key(|at| (*at + 1).abs_diff(*line))
                .unwrap_or(&many[0])),
            (many, Header::Bare(_)) if from.is_some() && !above => Ok(many[0]),
            (many, Header::Bare(_)) => Err(format!(
                "a hunk of `{shown}` fits {} places (lines {}), and nothing was changed: add more of \
                 the lines around it, or write its line number in the header",
                many.len(),
                many.iter()
                    .take(MAX_PLACES)
                    .map(|at| (at + 1).to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    /// The hunk with its numbers, its context and removed lines as the file has them.
    fn place(&mut self, head: &Header<'_>, body: &[&str]) -> Result<(), String> {
        // (sign, text); an empty line is an empty line of context whose blank was dropped.
        let mut rows: Vec<(char, String)> = Vec::with_capacity(body.len());
        for line in body {
            match line.chars().next() {
                None => rows.push((' ', String::new())),
                Some(sign @ (' ' | '-' | '+')) => rows.push((sign, line[1..].to_owned())),
                // "\ No newline at end of file": the file itself says so.
                Some('\\') => {}
                Some(_) => {
                    return Err(format!(
                        "a line of a hunk of `{}` starts with none of a space, `-` and `+`: `{}`. \
                         Nothing was changed",
                        self.shown,
                        line.chars().take(200).collect::<String>()
                    ));
                }
            }
        }
        let old: Vec<&str> = rows
            .iter()
            .filter(|(sign, _)| *sign != '+')
            .map(|(_, text)| text.as_str())
            .collect();
        // A hunk of context alone changes nothing, and git calls it corrupt: it only says where the
        // next one is looked for.
        if rows.iter().all(|(sign, _)| *sign == ' ') {
            if let Ok(at) = self.find(head, &old) {
                self.from = at + old.len();
            }
            return Ok(());
        }
        let at = self.find(head, &old)?;
        let (old_len, end) = (old.len(), at + old.len());
        let crlf = self.lines[at..end].iter().all(|line| line.ends_with('\r'));
        let mut line = at;
        for (sign, text) in &mut rows {
            if *sign == '+' {
                if crlf && !text.ends_with('\r') {
                    text.push('\r');
                }
            } else {
                text.clone_from(&self.lines[line]);
                line += 1;
            }
        }
        // The last line of a file that ends without a line break is marked, and a line added after
        // it gives it one: it goes out and comes back.
        let open = self.open_end && end == self.lines.len();
        let last_old = rows.iter().rposition(|(sign, _)| *sign != '+');
        let mut text = String::new();
        for (n, (sign, row)) in rows.iter().enumerate() {
            let is_last = open && Some(n) == last_old;
            if is_last && *sign == ' ' && n + 1 < rows.len() {
                text.push_str(&format!("-{row}\n\\ No newline at end of file\n+{row}\n"));
                continue;
            }
            text.push_str(&format!("{sign}{row}\n"));
            if is_last {
                text.push_str("\\ No newline at end of file\n");
            }
        }
        let new_len = rows.iter().filter(|(sign, _)| *sign != '-').count();
        self.hunks.push(Hunk {
            at,
            old_len,
            new_len,
            text,
        });
        self.from = end;
        Ok(())
    }

    /// The hunks in the file's order, which is how git takes them, each with its numbers.
    fn write(mut self, out: &mut String) {
        self.hunks.sort_by_key(|hunk| hunk.at);
        // New lines less old lines, of the hunks so far.
        let mut shift = 0isize;
        for Hunk {
            at,
            old_len,
            new_len,
            text,
        } in &self.hunks
        {
            let new_start = (at + usize::from(*new_len > 0)).saturating_add_signed(shift);
            out.push_str(&format!(
                "@@ -{},{old_len} +{new_start},{new_len} @@\n{text}",
                at + 1
            ));
            shift += new_len.cast_signed() - old_len.cast_signed();
        }
    }
}

/// The one hunk of a file the patch creates, with its lines counted; `None` when a line of it is not
/// an added one.
fn created(body: &[&str]) -> Option<String> {
    let mut text = String::new();
    let mut count = 0usize;
    for line in body {
        match line.chars().next() {
            // An empty line whose sign was dropped.
            None => text.push('+'),
            Some('+') => text.push_str(line),
            Some('\\') => {
                text.push_str(line);
                text.push('\n');
                continue;
            }
            Some(_) => return None,
        }
        text.push('\n');
        count += 1;
    }
    Some(format!("@@ -0,0 +1,{count} @@\n{text}"))
}

/// `patch` with the numbers of every hunk written from the files of `root`, when a hunk has none, or
/// `always`; `None` when git can be given the patch as it is (every hunk is numbered, or a file is one
/// this cannot read: git says what is wrong with it).
///
/// # Errors
///
/// Why a hunk has no place, for the model.
pub(crate) fn placed(root: &SlotDir, patch: &str, always: bool) -> Result<Option<String>, String> {
    let lines: Vec<&str> = patch.lines().collect();
    // Only a header before which a file was named is one: a line of a body starts with its sign.
    if !always
        && !lines
            .iter()
            .any(|line| matches!(header(line), Some(Header::Bare(_))))
    {
        return Ok(None);
    }
    let starts_file = |at: usize| {
        lines[at].starts_with("diff --git ")
            || (lines[at].starts_with("--- ")
                && lines
                    .get(at + 1)
                    .is_some_and(|next| next.starts_with("+++ ")))
    };
    let mut out = String::with_capacity(patch.len() + 64);
    let mut file: Option<Target> = None;
    let mut creates = false;
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        let Some(head) = header(line) else {
            if let Some(done) = file.take() {
                done.write(&mut out);
            }
            if let Some(rest) = line.strip_prefix("+++ ") {
                let named = path_of(rest).or_else(|| {
                    let old = lines[at.checked_sub(1)?].strip_prefix("--- ")?;
                    path_of(old)
                });
                creates = at > 0
                    && lines[at - 1]
                        .strip_prefix("--- ")
                        .is_some_and(|old| path_of(old).is_none() && path_of(rest).is_some());
                file = named
                    .filter(|_| !creates)
                    .and_then(|path| target(root, path));
            }
            out.push_str(line);
            out.push('\n');
            at += 1;
            continue;
        };
        if file.is_none() && !creates {
            return Ok(None);
        }
        let start = at + 1;
        at = start;
        while at < lines.len() && !lines[at].starts_with("@@") && !starts_file(at) {
            at += 1;
        }
        // Empty lines at the end part the hunk from the next: they are no context.
        let mut end = at;
        while end > start && (lines[end - 1].is_empty() || closes(lines[end - 1])) {
            end -= 1;
        }
        // A header with nothing under it is no hunk: git says so.
        if start == end {
            return Ok(None);
        }
        let body = &lines[start..end];
        match file.as_mut() {
            Some(file) => file.place(&head, body)?,
            // A new file has one hunk.
            None => match created(body) {
                Some(text) => {
                    out.push_str(&text);
                    creates = false;
                }
                None => return Ok(None),
            },
        }
    }
    if let Some(done) = file.take() {
        done.write(&mut out);
    }
    Ok(Some(out))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn dir(files: &[(&str, &str)]) -> (tempfile::TempDir, SlotDir) {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let root = SlotDir::open(dir.path()).unwrap();
        (dir, root)
    }

    #[test]
    fn a_numbered_patch_is_gits() {
        let (_dir, root) = dir(&[("a", "1\n2\n")]);
        let patch = "--- a/a\n+++ b/a\n@@ -1,2 +1,2 @@\n 1\n-2\n+3\n";
        assert_eq!(placed(&root, patch, false).unwrap(), None);
    }

    #[test]
    fn wrong_numbers_are_written_again_when_asked() {
        let (_dir, root) = dir(&[("a", "1\n2\n")]);
        let patch = "--- a/a\n+++ b/a\n@@ -9,7 +9,7 @@\n-2\n+3\n";
        assert_eq!(
            placed(&root, patch, true).unwrap().unwrap(),
            "--- a/a\n+++ b/a\n@@ -2,1 +2,1 @@\n-2\n+3\n"
        );
    }

    #[test]
    fn a_miscounted_patch_that_also_creates_a_file_is_counted_again() {
        let (_dir, root) = dir(&[("a", "1\n2\n")]);
        let patch = "--- a/a\n+++ b/a\n@@ -1,3 +1,3 @@\n 1\n-2\n+3\n--- /dev/null\n+++ b/n\n@@ -0,0 +1,9 @@\n+x\n\n+y\n";
        assert_eq!(
            placed(&root, patch, true).unwrap().unwrap(),
            "--- a/a\n+++ b/a\n@@ -1,2 +1,2 @@\n 1\n-2\n+3\n--- /dev/null\n+++ b/n\n@@ -0,0 +1,3 @@\n+x\n+\n+y\n"
        );
    }

    #[test]
    fn a_hunk_that_changes_nothing_is_left_out() {
        let (_dir, root) = dir(&[("a", "1\n2\n3\n4\n")]);
        let patch =
            "--- a/a\n+++ b/a\n@@\n-1\n+one\n@@\n 3\n 4\n@@\n not there\n*** End of Patch\n";
        assert_eq!(
            placed(&root, patch, false).unwrap().unwrap(),
            "--- a/a\n+++ b/a\n@@ -1,1 +1,1 @@\n-1\n+one\n"
        );
    }

    #[test]
    fn hunks_out_of_the_files_order_are_put_in_it() {
        let (_dir, root) = dir(&[("a", "1\n2\n3\n4\n5\n6\n")]);
        let patch = "--- a/a\n+++ b/a\n@@\n-5\n+five\n+more\n@@\n-2\n+two\n@@\n-6\n+six\n";
        assert_eq!(
            placed(&root, patch, false).unwrap().unwrap(),
            "--- a/a\n+++ b/a\n@@ -2,1 +2,1 @@\n-2\n+two\n@@ -5,1 +5,2 @@\n-5\n+five\n+more\n@@ -6,1 +7,1 @@\n-6\n+six\n"
        );
    }

    #[test]
    fn a_hunk_above_the_last_one_that_fits_two_places_is_refused() {
        let (_dir, root) = dir(&[("a", "x\n1\nx\n2\n")]);
        let patch = "--- a/a\n+++ b/a\n@@\n-2\n+two\n@@\n-x\n+y\n";
        let refused = placed(&root, patch, false).unwrap_err();
        assert!(refused.contains("fits 2 places (lines 1, 3)"), "{refused}");
    }

    #[test]
    fn a_bare_hunk_gets_the_numbers_of_its_lines() {
        let (_dir, root) = dir(&[("a", "1\n2\n3\n4\n5\n6\n"), ("b", "x\n")]);
        let patch = "--- a/a\n+++ b/a\n@@\n 2\n+two and a half\n 3\n@@\n-5\n\n--- a/b\n+++ b/b\n@@\n-x\n+y\n";
        assert_eq!(
            placed(&root, patch, false).unwrap().unwrap(),
            "--- a/a\n+++ b/a\n@@ -2,2 +2,3 @@\n 2\n+two and a half\n 3\n@@ -5,1 +5,0 @@\n-5\n\
             --- a/b\n+++ b/b\n@@ -1,1 +1,1 @@\n-x\n+y\n"
        );
    }

    #[test]
    fn a_hunk_that_fits_twice_is_refused_and_the_line_of_its_header_settles_it() {
        let (_dir, root) = dir(&[("a", "fn one\n  go\nfn two\n  go\n")]);
        let refused = placed(&root, "--- a/a\n+++ b/a\n@@\n-  go\n+  stop\n", false).unwrap_err();
        assert!(refused.contains("lines 2, 4"), "{refused}");
        let settled = placed(
            &root,
            "--- a/a\n+++ b/a\n@@ fn two\n-  go\n+  stop\n",
            false,
        )
        .unwrap();
        assert!(settled.unwrap().contains("@@ -4,1 +4,1 @@"));
        let nowhere = placed(&root, "--- a/a\n+++ b/a\n@@\n-  come\n", false).unwrap_err();
        assert!(nowhere.contains("nothing was changed"), "{nowhere}");
        let bare = placed(&root, "--- a/a\n+++ b/a\n@@\n+new\n", false).unwrap_err();
        assert!(bare.contains("only added lines"), "{bare}");
    }

    #[test]
    fn the_file_keeps_its_line_endings_and_its_open_end() {
        let (_dir, root) = dir(&[("a", "1  \r\n2\r\n"), ("b", "x\ny")]);
        assert_eq!(
            placed(&root, "--- a/a\n+++ b/a\n@@\n 1\n-2\n+3\n", false)
                .unwrap()
                .unwrap(),
            "--- a/a\n+++ b/a\n@@ -1,2 +1,2 @@\n 1  \r\n-2\r\n+3\r\n"
        );
        assert_eq!(
            placed(&root, "--- a/b\n+++ b/b\n@@\n y\n+z\n", false)
                .unwrap()
                .unwrap(),
            "--- a/b\n+++ b/b\n@@ -2,1 +2,2 @@\n-y\n\\ No newline at end of file\n+y\n+z\n"
        );
    }
}
