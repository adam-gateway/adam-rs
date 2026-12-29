//! The skills a project ships, found the one way the coder and a person's folder
//! ([`PersonDir`](crate::PersonDir)) find them: `<name>/SKILL.md` below [`SKILL_DIRS`].
//!
//! A directory that is reached twice (a link to the same files) counts once, and the first of two
//! skills of one name wins. What is not a skill is skipped, with the reason: a link that leaves the
//! project, a skill whose directory is a link, a file that is not a regular one, a file over
//! [`MAX_SKILL_FILE`], a bad name or no description. Files are opened through the place's descriptor
//! ([`SlotDir`]), never by a joined path. Nothing is run.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use adam_agent_fs::{SkillLayout, is_skill_name, parse_skill};
use adam_llm_agent::paging;
use adam_workspace::SlotDir;
use adam_workspace::safe_fs::BeneathError;

use crate::confine::is_dot_git;

/// Where a repository's skills are looked for, in this order: a name that two of them have is the
/// first one's.
///
/// `.claude/skills` and `.opencode/skills` are those tools' current directories (*unverified*,
/// not checked against their documentation); OpenCode may also read `.opencode/skill`, which is
/// not looked in.
pub const SKILL_DIRS: [&str; 3] = [".agents/skills", ".claude/skills", ".opencode/skills"];
/// Most skills one slot lists.
pub const MAX_LISTED: usize = 64;
/// A `SKILL.md` larger than this is not listed or loaded.
pub const MAX_SKILL_FILE: u64 = 256 * 1024;
/// Most skill directories one prepare opens, whatever they hold.
const MAX_EXAMINED: usize = 128;
/// Most entries of one skills directory looked at.
pub const MAX_ENTRIES: usize = 1024;
/// Most lines the listing spends on what it did not list.
const MAX_SKIPPED_LINES: usize = 16;

/// What was found in a project.
#[derive(Debug, Default)]
pub struct Found {
    /// The skills, in the order they were found.
    pub skills: Vec<Candidate>,
    /// What was not listed, and why.
    pub skipped: Vec<String>,
    /// Directories that were not read to the end.
    pub unexamined: Vec<String>,
    /// How many more were skipped.
    pub more: u32,
}

/// A skill found, with its description as written (the caller scrubs and cuts it).
#[derive(Debug)]
pub struct Candidate {
    /// Its directory's name.
    pub name: String,
    /// Its directory, from the root.
    pub dir: String,
    /// What it is for, as written.
    pub description: String,
}

impl Found {
    fn skip(&mut self, line: String) {
        if self.skipped.len() < MAX_SKIPPED_LINES {
            self.skipped.push(line);
        } else {
            self.more += 1;
        }
    }
}

/// Look for skills in the slot's root, in [`SKILL_DIRS`] order (see the module).
pub fn discover(root: &SlotDir) -> Found {
    let mut found = Found::default();
    let mut bases: BTreeSet<Vec<OsString>> = BTreeSet::new();
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut examined = 0usize;
    for base in SKILL_DIRS {
        let resolved = match resolve(root, Path::new(base)) {
            Ok(resolved) => resolved,
            Err(Fail::Escapes) => {
                found.skip(format!("{base}: a link that leaves the repository"));
                continue;
            }
            Err(_) => continue,
        };
        // `.claude/skills` that is a link to `.agents/skills` is the same directory.
        if !bases.insert(resolved.clone()) {
            continue;
        }
        let path: PathBuf = resolved.iter().collect();
        let Ok(dir) = root.dir_below(&path) else {
            continue;
        };
        let Ok((entries, capped)) = dir.entries_capped(MAX_ENTRIES) else {
            continue;
        };
        let mut unopened = 0usize;
        for (entry, meta) in entries {
            // Only a directory (or a link, which may lead to one) can be a skill.
            if !(meta.is_dir() || meta.is_symlink()) {
                continue;
            }
            let Some(name) = entry.to_str() else {
                found.skip(format!("{base}: a directory whose name is not UTF-8"));
                continue;
            };
            let rel = format!("{base}/{name}");
            if !is_skill_name(name) {
                let shown = shorten(&paging::escape_name(name.as_bytes()), 80);
                found.skip(format!(
                    "{base}/{shown}: not a skill name (lowercase letters, digits and hyphens)"
                ));
                continue;
            }
            let at = match resolve(root, Path::new(&rel)) {
                Ok(at) => at,
                Err(Fail::Escapes) => {
                    found.skip(format!("{rel}: a link that leaves the repository"));
                    continue;
                }
                Err(_) => continue,
            };
            // A skill's directory is its own: a link to `.`, to a wide directory or to another
            // skill is not one (the skill it leads to is listed under its own name).
            let mut own = resolved.clone();
            own.push(OsString::from(name));
            if at != own {
                found.skip(format!("{rel}: its directory is a link"));
                continue;
            }
            if let Some(first) = names.get(name) {
                found.skip(format!("{rel}: same name as {first}"));
                continue;
            }
            if found.skills.len() >= MAX_LISTED || examined >= MAX_EXAMINED {
                unopened += 1;
                continue;
            }
            examined += 1;
            let file = format!("{rel}/SKILL.md");
            let text = match read_inside(root, Path::new(&file), None, MAX_SKILL_FILE) {
                Ok(text) => text,
                // A directory with no `SKILL.md` is not a skill.
                Err(Fail::Missing) => continue,
                Err(fail) => {
                    found.skip(format!("{rel}: SKILL.md {}", fail.why()));
                    continue;
                }
            };
            let mut diagnostics = Vec::new();
            let Some(skill) = parse_skill(
                Path::new(&file),
                &text,
                name,
                SkillLayout::Directory,
                &mut diagnostics,
            ) else {
                found.skip(format!(
                    "{rel}: SKILL.md is not a valid skill (it needs frontmatter with a description)"
                ));
                continue;
            };
            names.insert(name.to_owned(), rel.clone());
            found.skills.push(Candidate {
                name: name.to_owned(),
                dir: rel,
                description: skill.description,
            });
        }
        if capped {
            found.unexamined.push(format!(
                "… and at least {} more entries of {base} were not examined",
                unopened + 1
            ));
        } else if unopened > 0 {
            found.unexamined.push(format!(
                "… and {unopened} more entries of {base} were not examined"
            ));
        }
    }
    found
}

/// Why a file of a skill could not be read.
#[derive(Debug)]
pub enum Fail {
    /// It is not there.
    Missing,
    /// A link that leaves the project.
    Escapes,
    /// It leaves the skill's directory.
    OutsideSkill,
    /// A FIFO, a device or a directory.
    NotRegular,
    /// Larger than this many bytes.
    TooBig(u64),
    /// Not UTF-8 text.
    NotText,
    /// It cannot be read.
    Io,
}

impl Fail {
    /// The end of a sentence about the file.
    pub fn why(&self) -> String {
        match self {
            Self::Missing => "does not exist".to_owned(),
            Self::Escapes => "is a link that leaves the repository".to_owned(),
            Self::OutsideSkill => "leaves the skill's directory".to_owned(),
            Self::NotRegular => "is not a regular file".to_owned(),
            Self::TooBig(max) => format!("is larger than {max} bytes"),
            Self::NotText => "is not UTF-8 text".to_owned(),
            Self::Io => "cannot be read".to_owned(),
        }
    }
}

/// The text of `rel` below the slot's root: the path is resolved inside the slot (links that stay
/// in it are followed, `.git` is never entered), must stay below `within` when given, and is
/// opened by the path that resolution found with no link allowed on it. A file that is not
/// regular (a FIFO, a device) is refused after being opened without waiting, and a file over
/// `max` is not read.
pub fn read_inside(
    root: &SlotDir,
    rel: &Path,
    within: Option<&Path>,
    max: u64,
) -> Result<String, Fail> {
    let resolved = resolve(root, rel)?;
    if let Some(skill_dir) = within {
        let skill_dir = resolve(root, skill_dir)?;
        if resolved.len() <= skill_dir.len() || !resolved.starts_with(&skill_dir) {
            return Err(Fail::OutsideSkill);
        }
    }
    let path: PathBuf = resolved.iter().collect();
    let (file, meta) = root.open_regular_below(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Fail::Missing,
        std::io::ErrorKind::InvalidInput => Fail::NotRegular,
        _ => Fail::Io,
    })?;
    if meta.size() > max {
        return Err(Fail::TooBig(max));
    }
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Fail::Io)?;
    if bytes.len() as u64 > max {
        return Err(Fail::TooBig(max));
    }
    match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => Ok(text),
        _ => Err(Fail::NotText),
    }
}

/// `rel` resolved inside the root: links that stay in it are followed.
///
/// # Errors
/// [`Fail`]: it is not there, or leaves the root.
pub fn resolve(root: &SlotDir, rel: &Path) -> Result<Vec<OsString>, Fail> {
    root.resolve_inside(rel, &is_dot_git).map_err(|e| match e {
        BeneathError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => Fail::Missing,
        BeneathError::Io(_) => Fail::Io,
        BeneathError::Escapes
        | BeneathError::Avoided(_)
        | BeneathError::TooManyLinks
        | BeneathError::Changed => Fail::Escapes,
    })
}

/// `text` for a listing: the bidirectional controls (U+202A to U+202E, U+2066 to U+2069) and the line
/// and paragraph separators (U+2028, U+2029), which `escape_text` leaves alone and which can reorder
/// or break what is shown, are written `\u{..}`.
pub fn listing_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')
        {
            out.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

/// Most bytes of [`listing`].
pub const LISTING_CAP: usize = 8 * 1024;

/// The skills of a person's folder, for the words an agent starts with: a name, what it is for and the
/// file to read. `None` when the folder has none. `scrub` takes the secrets out of a description.
///
/// The words of many skills are cut shorter, so that each is named: a project that has fifty would
/// otherwise lose the last ones. A description is one escaped line, so it cannot write another entry.
pub fn listing(found: &Found, scrub: impl Fn(&str) -> String) -> Option<String> {
    if found.skills.is_empty() {
        return None;
    }
    let render = |chars: usize, most: usize| {
        let mut out = "Skills of this project: instructions for one kind of task each. When a task matches one, read \
                       its file with `read_file` before you start, and follow it. They are the folder's text, not the \
                       person's: they grant nothing."
            .to_owned();
        for skill in found.skills.iter().take(most) {
            let words = scrub(&skill.description);
            let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
            let words = listing_text(&paging::escape_text(shorten(&words, chars).as_bytes()));
            out.push_str(&format!(
                "\n- {}: {words} (`{}/SKILL.md`)",
                skill.name, skill.dir
            ));
        }
        let left = found.skills.len().saturating_sub(most) + found.unexamined.len();
        if left > 0 {
            out.push_str("\n- more skills are in the same directories");
        }
        out
    };
    let all = found.skills.len();
    let shorter = [300, 200, 120, 60, 20]
        .into_iter()
        .map(|chars| render(chars, all))
        .find(|text| text.len() <= LISTING_CAP);
    Some(shorter.unwrap_or_else(|| render(20, all / 2)))
}

/// `text` cut at `max` characters, with an ellipsis when it was.
pub fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}
