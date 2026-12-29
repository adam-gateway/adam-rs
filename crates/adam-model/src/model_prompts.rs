//! The system prompt of each model (ADR 0120): what a model needs to read beside an agent's own
//! instructions, and how it needs those instructions laid out.
//!
//! A prompt is a Markdown file of `prompts/`, compiled into the library ([`ModelPrompts::built_in`]).
//! Its body is a template that holds [`INSTRUCTIONS`] exactly once: the agent's whole system prompt
//! goes there, so no file can drop an agent's rules. A model that no file names gets the agent's
//! prompt as it is, byte for byte.
//!
//! ```text
//! ---
//! models: kimi-k3*, another-id     ids, `*` at the end for a family; the longest match wins
//! sections: headings               or `tags`: each `#` or `##` section becomes an XML element
//! checked: 2026-12-29              when the sources were last read
//! source: https://...              one line for each source
//! ---
//! {{instructions}}
//!
//! ## Working with tools
//! ...
//! ```

use std::fmt;
use std::path::Path;
use std::sync::Arc;

/// Where a prompt puts the agent's own system prompt.
pub const INSTRUCTIONS: &str = "{{instructions}}";

/// The word of `MODEL_PROMPTS` for the library's own collection, the default.
pub const BUILT_IN: &str = "built-in";

/// The word of `MODEL_PROMPTS` for no collection: every model reads the agent's prompt as it is.
pub const OFF: &str = "off";

const FILES: [(&str, &str); 3] = [
    (
        "deepseek-v4.1.md",
        include_str!("../prompts/deepseek-v4.1.md"),
    ),
    ("kimi-k3.md", include_str!("../prompts/kimi-k3.md")),
    ("qwen3.5.md", include_str!("../prompts/qwen3.5.md")),
];

/// How the sections of the system prompt are marked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sections {
    /// Markdown headings, as the agent's file has them.
    #[default]
    Headings,
    /// XML elements: `## Your folder` and its text become `<your_folder>` ... `</your_folder>`.
    Tags,
}

/// The prompt of one model or one family of models.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelPrompt {
    file: String,
    models: Vec<String>,
    sections: Sections,
    before: String,
    after: String,
}

impl ModelPrompt {
    /// Read one file. `file` is its name, for the messages.
    ///
    /// # Errors
    ///
    /// One line that names the file and what is wrong with it.
    pub fn parse(file: &str, text: &str) -> Result<Self, String> {
        let wrong = |what: &str| format!("{file}: {what}");
        let text = text.replace("\r\n", "\n");
        let (head, body) = text
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .ok_or_else(|| wrong("must start with a head between two lines of `---`"))?;
        let mut models = Vec::new();
        let mut sections = Sections::default();
        for line in head.lines().filter(|line| !line.trim().is_empty()) {
            let (key, value) = line
                .split_once(':')
                .ok_or_else(|| wrong(&format!("{line:?} is not `key: value`")))?;
            let value = value.trim();
            match key.trim() {
                "models" => models.extend(
                    value
                        .split(',')
                        .map(|id| id.trim().to_ascii_lowercase())
                        .filter(|id| !id.is_empty()),
                ),
                "sections" => {
                    sections = match value {
                        "headings" => Sections::Headings,
                        "tags" => Sections::Tags,
                        _ => return Err(wrong("`sections` is `headings` or `tags`")),
                    }
                }
                "checked" | "source" => {}
                other => return Err(wrong(&format!("unknown key {other:?}"))),
            }
        }
        if models.is_empty() {
            return Err(wrong("`models` names no model"));
        }
        if let Some(id) = models
            .iter()
            .find(|id| id.trim_end_matches('*').is_empty() || id[..id.len() - 1].contains('*'))
        {
            return Err(wrong(&format!(
                "{id:?} is not a model's id, or its start and one `*`"
            )));
        }
        let mut halves = body.trim().split(INSTRUCTIONS);
        let (Some(before), Some(after), None) = (halves.next(), halves.next(), halves.next())
        else {
            return Err(wrong(&format!(
                "the body holds {INSTRUCTIONS} exactly once"
            )));
        };
        Ok(Self {
            file: file.to_owned(),
            models,
            sections,
            before: before.to_owned(),
            after: after.to_owned(),
        })
    }

    /// The name of the file it was read from.
    pub fn file(&self) -> &str {
        &self.file
    }

    /// The agent's system prompt `system`, as this model reads it.
    pub fn render(&self, system: &str) -> String {
        let whole = format!("{}{system}{}", self.before, self.after);
        match self.sections {
            Sections::Headings => whole,
            Sections::Tags => tagged(&whole),
        }
    }

    /// How well the file fits `model`: the length of the longest id or start that matches, an exact
    /// id before a start of the same length.
    fn fit(&self, model: &str) -> Option<(usize, bool)> {
        self.models
            .iter()
            .filter_map(|id| match id.strip_suffix('*') {
                Some(start) => model.starts_with(start).then_some((start.len(), false)),
                None => (model == id).then_some((id.len(), true)),
            })
            .max()
    }
}

/// A collection of [`ModelPrompt`]s. Cheap to clone.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ModelPrompts(Arc<[ModelPrompt]>);

/// The files' names only: a prompt is long and says nothing in a log.
impl fmt::Debug for ModelPrompts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(ModelPrompt::file))
            .finish()
    }
}

impl ModelPrompts {
    /// No prompt: every model reads the agent's own.
    pub fn off() -> Self {
        Self::default()
    }

    /// The library's collection.
    pub fn built_in() -> Self {
        // A test reads every file, so none is left out here.
        Self(
            FILES
                .iter()
                .filter_map(|(file, text)| ModelPrompt::parse(file, text).ok())
                .collect(),
        )
    }

    /// The collection with `prompts` before it: where two fit a model equally well, the new one wins.
    #[must_use]
    pub fn with(&self, prompts: Vec<ModelPrompt>) -> Self {
        Self(prompts.into_iter().chain(self.0.iter().cloned()).collect())
    }

    /// What `MODEL_PROMPTS` names: [`BUILT_IN`] (also unset), [`OFF`], or a folder whose `*.md` files
    /// come before the built-in ones, to try a prompt without a build.
    ///
    /// # Errors
    ///
    /// Every problem of the folder and its files, one a line.
    pub fn from_setting(value: Option<&str>) -> Result<Self, Vec<String>> {
        match value.map(str::trim) {
            None | Some("" | BUILT_IN) => Ok(Self::built_in()),
            Some(OFF) => Ok(Self::off()),
            Some(folder) => Self::read_folder(Path::new(folder)),
        }
    }

    fn read_folder(folder: &Path) -> Result<Self, Vec<String>> {
        let unread = |e: std::io::Error| {
            vec![format!(
                "{} is not `{BUILT_IN}`, `{OFF}` or a folder that can be read: {}",
                folder.display(),
                e.kind()
            )]
        };
        let mut paths = std::fs::read_dir(folder)
            .map_err(unread)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(unread)?;
        paths.retain(|path| path.extension().is_some_and(|e| e == "md"));
        paths.sort();
        let mut prompts = Vec::new();
        let mut problems = Vec::new();
        for path in paths {
            let name = path.display().to_string();
            match std::fs::read_to_string(&path) {
                Ok(text) => match ModelPrompt::parse(&name, &text) {
                    Ok(prompt) => prompts.push(prompt),
                    Err(problem) => problems.push(problem),
                },
                Err(e) => problems.push(format!("{name}: {}", e.kind())),
            }
        }
        if prompts.is_empty() && problems.is_empty() {
            problems.push(format!("{} holds no `*.md` file", folder.display()));
        }
        if problems.is_empty() {
            Ok(Self::built_in().with(prompts))
        } else {
            Err(problems)
        }
    }

    /// The prompt for `model`, when a file names it. Letter case and a maker's name before the last
    /// `/` do not count: `moonshotai/Kimi-K3.1-Pro` is `kimi-k3.1-pro`.
    pub fn for_model(&self, model: &str) -> Option<&ModelPrompt> {
        let model = model
            .rsplit('/')
            .next()
            .unwrap_or(model)
            .to_ascii_lowercase();
        let mut best: Option<((usize, bool), &ModelPrompt)> = None;
        for prompt in self.0.iter() {
            if let Some(fit) = prompt.fit(&model)
                && best.is_none_or(|(so_far, _)| fit > so_far)
            {
                best = Some((fit, prompt));
            }
        }
        best.map(|(_, prompt)| prompt)
    }

    /// `system` as `model` reads it: unchanged when no file names the model.
    pub fn render(&self, model: &str, system: String) -> String {
        match self.for_model(model) {
            Some(prompt) => prompt.render(&system),
            None => system,
        }
    }
}

/// `text` with each `#` and `##` section as an XML element. Lines in a code fence are no headings,
/// and a heading with no ASCII letter or digit stays a heading.
fn tagged(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    let mut open: Option<String> = None;
    let mut fence: Option<&str> = None;
    let close = |out: &mut String, open: Option<String>| {
        if let Some(tag) = open {
            let end = out.trim_end().len();
            out.truncate(end);
            out.push_str(&format!("\n</{tag}>\n\n"));
        }
    };
    for line in text.lines() {
        let bare = line.trim_start();
        let mark = ["```", "~~~"].into_iter().find(|m| bare.starts_with(m));
        match (fence, mark) {
            (None, Some(_)) => fence = mark,
            (Some(at), Some(m)) if at == m => fence = None,
            _ => {}
        }
        let title = (fence.is_none() && mark.is_none())
            .then(|| line.strip_prefix("## ").or_else(|| line.strip_prefix("# ")))
            .flatten()
            .and_then(tag_of);
        if let Some(tag) = title {
            close(&mut out, open.take());
            out.push_str(&format!("<{tag}>\n"));
            open = Some(tag);
        } else if !(line.is_empty() && out.ends_with(">\n")) {
            out.push_str(line);
            out.push('\n');
        }
    }
    close(&mut out, open);
    out.truncate(out.trim_end().len());
    out
}

/// The element's name for a heading: lower case, one `_` for each run of other characters.
fn tag_of(title: &str) -> Option<String> {
    let words: Vec<String> = title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let tag = words.join("_");
    match tag.chars().next() {
        None => None,
        // An element's name starts with a letter.
        Some(first) if first.is_ascii_digit() => Some(format!("section_{tag}")),
        Some(_) => Some(tag),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests assert by unwrapping
mod tests {
    use super::*;

    fn prompt(head: &str, body: &str) -> Result<ModelPrompt, String> {
        ModelPrompt::parse("p.md", &format!("---\n{head}\n---\n{body}\n"))
    }

    #[test]
    fn every_built_in_file_is_read_and_says_when_its_sources_were() {
        for (file, text) in FILES {
            ModelPrompt::parse(file, text).unwrap();
            assert!(text.contains("\nchecked: 20"), "{file}");
            assert!(text.contains("\nsource: https://"), "{file}");
        }
        assert_eq!(ModelPrompts::built_in().0.len(), FILES.len());
    }

    #[test]
    fn every_file_of_the_folder_is_built_in() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("prompts");
        let mut on_disk: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        on_disk.sort();
        assert_eq!(on_disk, FILES.map(|(file, _)| file.to_owned()));
    }

    #[test]
    fn each_supported_model_has_its_own_and_another_keeps_the_agents() {
        let all = ModelPrompts::built_in();
        let of = |model: &str| all.for_model(model).map(ModelPrompt::file);
        assert_eq!(of("deepseek-v4.1-flash"), Some("deepseek-v4.1.md"));
        assert_eq!(of("moonshotai/Kimi-K3.1-Pro"), Some("kimi-k3.md"));
        assert_eq!(of("qwen3.5-9b"), Some("qwen3.5.md"));
        assert_eq!(of("some-other-model"), None);
        assert_eq!(
            all.render("some-other-model", "You are a.".into()),
            "You are a."
        );
        for model in ["deepseek-v4.1-flash", "kimi-k3.1-pro", "qwen3.5-9b"] {
            let out = all.render(model, "You are a.".into());
            assert!(out.contains("You are a.") && out.len() > 40, "{out}");
        }
        assert_eq!(
            ModelPrompts::off().render("kimi-k3.1-pro", "You are a.".into()),
            "You are a."
        );
    }

    #[test]
    fn the_longest_match_wins_and_a_new_file_beats_an_old_one() {
        let family = prompt("models: big*", "family {{instructions}}").unwrap();
        let one = prompt("models: big-2", "one {{instructions}}").unwrap();
        let new = prompt("models: big*", "new {{instructions}}").unwrap();
        let all = ModelPrompts::off().with(vec![family, one]);
        assert_eq!(all.render("big-1", "x".into()), "family x");
        assert_eq!(all.render("big-2", "x".into()), "one x");
        assert_eq!(all.with(vec![new]).render("big-1", "x".into()), "new x");
    }

    #[test]
    fn a_file_that_would_drop_the_agents_instructions_is_refused() {
        for (head, body, says) in [
            ("models: a", "nothing", "exactly once"),
            (
                "models: a",
                "{{instructions}} {{instructions}}",
                "exactly once",
            ),
            ("models:", "{{instructions}}", "names no model"),
            ("models: *", "{{instructions}}", "not a model's id"),
            ("models: a*b", "{{instructions}}", "not a model's id"),
            ("models: a\nsections: xml", "{{instructions}}", "`sections`"),
            ("models: a\ntone: warm", "{{instructions}}", "unknown key"),
        ] {
            let problem = prompt(head, body).unwrap_err();
            assert!(problem.contains(says), "{problem}");
            assert!(problem.starts_with("p.md: "), "{problem}");
        }
        assert!(ModelPrompt::parse("p.md", "{{instructions}}").is_err());
    }

    #[test]
    fn tags_mark_the_sections_and_leave_code_and_smaller_headings_alone() {
        let tags = prompt(
            "models: a\nsections: tags",
            "{{instructions}}\n\n## Last words\n\nStop.",
        );
        let out = tags.unwrap().render(
            "You are a.\n\n## Your folder, now\n\nRead it.\n\n### Small\n\n```sh\n# a comment\n```\n\n## 名前\n\ntext\n\n## 2 steps\n\ngo",
        );
        assert_eq!(
            out,
            "You are a.\n\n<your_folder_now>\nRead it.\n\n### Small\n\n```sh\n# a comment\n```\n\n## 名前\n\ntext\n</your_folder_now>\n\n<section_2_steps>\ngo\n</section_2_steps>\n\n<last_words>\nStop.\n</last_words>"
        );
    }

    #[test]
    fn a_folder_of_ones_own_comes_first_and_a_bad_one_is_named() {
        let folder =
            std::env::temp_dir().join(format!("adam-model-prompts-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let setting = folder.to_str().unwrap().to_owned();
        assert!(
            ModelPrompts::from_setting(Some(&setting)).is_err(),
            "an empty folder"
        );
        std::fs::write(
            folder.join("mine.md"),
            "---\nmodels: qwen3.5*\n---\nmine {{instructions}}\n",
        )
        .unwrap();
        let all = ModelPrompts::from_setting(Some(&setting)).unwrap();
        assert_eq!(all.render("qwen3.5-9b", "x".into()), "mine x");
        assert!(all.for_model("kimi-k3.1-pro").is_some(), "the others stay");
        std::fs::write(folder.join("bad.md"), "no head").unwrap();
        let problems = ModelPrompts::from_setting(Some(&setting)).unwrap_err();
        assert!(problems[0].contains("bad.md"), "{problems:?}");
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(
            ModelPrompts::from_setting(Some(&setting)).is_err(),
            "no folder"
        );
        assert!(
            ModelPrompts::from_setting(None)
                .unwrap()
                .for_model("qwen3.5-9b")
                .is_some()
        );
        assert!(
            ModelPrompts::from_setting(Some("off"))
                .unwrap()
                .for_model("qwen3.5-9b")
                .is_none()
        );
    }
}
