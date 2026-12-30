//! The local agent over a person's directory (ADR 0047 slice 7, part 2): the file and command
//! tools of [`adam-code-tools`](https://github.com/vymalo/another-adam-rs/blob/main/crates/adam-code-tools)
//! over a [`PersonDir`], with a host-side hook that asks before every
//! write or command.
//!
//! The builder option [`EngineBuilder::local_agent`](crate::EngineBuilder::local_agent) adds this
//! to the agent: the [`PersonDir`] it owns is shared with the tools through
//! [`State<T>`](adam_llm_agent::State), and the [`AsksBeforeWritingOrCommand`] hook is installed
//! with [`EngineBuilder::plugin`](crate::EngineBuilder::plugin). Reads pass without asking; writes
//! and commands park the run for the person's yes, decided with the existing
//! [`Engine::approve`](crate::Engine::approve).
//!
//! The schemas and doc comments are the coder's, the source of the tool contract the model sees:
//! [`read_file`], [`read_files`], [`write_file`], [`edit_file`] and [`apply_patch`] follow
//! `crates/adam-coder/src/tools/files.rs`, and [`run_command`] follows
//! `crates/adam-coder/src/tools/inspect.rs`. The `repo` (slot/repo) argument of every
//! coder tool is dropped here: [`PersonDir`] has one place, named `person` (or whatever name
//! [`PersonDir::named`] was given), and the model never picks one.

use std::sync::Arc;

use std::time::Duration;

use adam_code_tools::{CommandWorkspace, PersonDir, files, find, inspect};
use adam_llm_agent::{
    AnswerCheck, Decision, Declared, DynTool, HookResult, HookedCall, Plugin, SourceCtx, State,
    StateKey, StepStyle, Tool, ToolAccess, ToolCtx, ToolError, ToolOutput, ToolSource,
};
use adam_macros::tool;
use adam_model::ToolSpec;
use async_trait::async_trait;
use serde_json::Value;

/// What the local agent's hook asks: writes (file tools that change a file, `apply_patch` included)
/// and commands (`run_command`, `run`). Reads never ask.
///
/// The hook is fail-closed: every one of the five mutating tools returns `Decision::Ask` always — even
/// when its argument is missing or empty, so a script the model writes without a path cannot write
/// to whatever path the tool would pick on its own. The question names what it can and degrades
/// gracefully, so the person reads the surface and the run never bypasses the approval.
///
/// A yes runs the call once, with the existing [`Engine::approve`](crate::Engine::approve); a no
/// refuses it. The call's `tool` and the arguments the host reads are shown through
/// [`EngineBuilder::step_io`](crate::EngineBuilder::step_io), never the raw arguments.
pub struct AsksBeforeWritingOrCommand;

/// The longest list of patch paths the question names before saying "and N more".
const PATHS_IN_QUESTION: usize = 8;

impl Plugin for AsksBeforeWritingOrCommand {
    fn name(&self) -> &str {
        "asks-before-writing-or-command"
    }

    fn asks_about(&self, tool: &str) -> bool {
        matches!(
            tool,
            // `run`: a second command tool until 2026-12-29. A run that waits from before still asks.
            "write_file" | "edit_file" | "apply_patch" | "run_command" | "run"
        )
    }

    fn before_tool(&self, call: &mut HookedCall<'_>) -> HookResult {
        let question = match call.tool {
            // File writes — every path that changes, named, so the person reads what the run
            // would touch. A missing or empty path still asks: the tool would write somewhere, and
            // the person reads the question before approving a name the model did not name.
            "write_file" => match call
                .arguments
                .get("path")
                .and_then(serde_json::Value::as_str)
                .filter(|p| !p.is_empty())
            {
                Some(path) => format!("Write the file `{path}` in the person's directory?"),
                None => "Write a file in the person's directory? The model did not name a path."
                    .to_owned(),
            },
            "edit_file" => match call
                .arguments
                .get("path")
                .and_then(serde_json::Value::as_str)
                .filter(|p| !p.is_empty())
            {
                Some(path) => format!("Edit the file `{path}` in the person's directory?"),
                None => "Edit a file in the person's directory? The model did not name a path."
                    .to_owned(),
            },
            "apply_patch" => {
                // A patch may touch several paths; name the ones it names, the path after `+++`,
                // whatever the first component is. `git apply` defaults to `-p1`, so the first
                // component is dropped — keep it the same way.
                let patch = call
                    .arguments
                    .get("patch")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let names = patch_paths(patch);
                if let Some(named) = listed_paths(&names) {
                    named
                } else {
                    "Apply a patch in the person's directory? The model did not name a file in the patch.".to_owned()
                }
            }
            // Commands — the shell line, so the person reads what the run would run, and the cwd
            // when one is set.
            "run_command" | "run" => {
                let tool = call.tool;
                let command = call
                    .arguments
                    .get("command")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let cwd = call
                    .arguments
                    .get("cwd")
                    .and_then(serde_json::Value::as_str)
                    .filter(|c| !c.is_empty());
                let in_dir = match cwd {
                    Some(cwd) => format!("in `{cwd}` of the person's directory"),
                    None => "in the person's directory".to_owned(),
                };
                // A whitespace-only command is treated as missing: the model did not name one.
                // The raw command is shown verbatim when it is not empty, so the person reads
                // exactly what the model asked for.
                if command.trim().is_empty() {
                    format!(
                        "Run a command {in_dir} with `{}`? The model did not name a command.",
                        tool
                    )
                } else {
                    format!("Run a command {in_dir} with `{tool}`: `{command}`?")
                }
            }
            // Reads — `read_file`, `read_files`, `list_files`, `find_files`, `search_files`, and any
            // future read-only tool the host adds.
            _ => return Ok(Decision::Continue),
        };
        Ok(Decision::Ask(question))
    }
}

/// The paths a patch names, one per `+++ <path>` line, with `git apply`'s `-p1` already applied
/// (the first `/`-separated component dropped when there is one).
///
/// The lines are read as the model's bytes are read: a `+++ b/<path>` line is parsed the same way
/// `git apply` parses it, so the names in the question match the names git applies. A path
/// component the model wrote without a leading directory (an exact `+++ <path>`) is left alone.
/// A deletion's `+++ /dev/null` (the side git shows for a file being removed) is skipped: `-p1`
/// would turn it into `dev/null`, a path that is not the person's file.
fn patch_paths(patch: &str) -> Vec<String> {
    if let Some(paths) = adam_code_tools::envelope::paths(patch) {
        return paths;
    }
    let mut out = Vec::new();
    // The `--- ` path of the file the next `+++ ` line pairs with: a deletion names its file there.
    let mut old_side: Option<&str> = None;
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("--- ") {
            old_side = Some(rest.trim());
            continue;
        }
        let Some(rest) = line.strip_prefix("+++ ") else {
            continue;
        };
        let mut path = rest.trim();
        // A deletion: `+++ /dev/null`. `git apply` would strip the leading `/` and leave
        // `dev/null`, which is not a file in the person's directory: the file deleted is the one
        // its `--- ` line names, when that is not `/dev/null` too.
        if path == "/dev/null" || path == "dev/null" {
            match old_side.take() {
                Some(old) if old != "/dev/null" && old != "dev/null" => path = old,
                _ => continue,
            }
        }
        old_side = None;
        // `git diff` writes `+++ b/<path>`; a model may also write `+++ x/<path>`. The leading
        // `b/` (or whatever) is a label, not part of the path, and `git apply -p1` drops the first
        // component. Strip it when the rest has one, keep the rest otherwise.
        let stripped = match path.split_once('/') {
            Some((_label, rest)) => rest,
            None => path,
        };
        if stripped.is_empty() {
            continue;
        }
        if !out.iter().any(|p| p == stripped) {
            out.push(stripped.to_owned());
        }
    }
    out
}

/// The names of the paths the question names, with "and N more" past [`PATHS_IN_QUESTION`].
fn listed_paths(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let shown = names
        .iter()
        .take(PATHS_IN_QUESTION)
        .cloned()
        .collect::<Vec<_>>();
    let rest = names.len().saturating_sub(shown.len());
    let mut line = format!(
        "Apply a patch to {} file(s) in the person's directory ({})?",
        names.len(),
        shown.join(", ")
    );
    if rest > 0 {
        line.push_str(&format!(" and {rest} more"));
    }
    Some(line)
}

// The local agent's tools, over `State<PersonDir>`. The bodies are `adam-code-tools`', with the
// coder's `repo` argument dropped (`PersonDir` has one place).
//
// A tool that names `State<PersonDir>` declares the type in its generated `required_state`, so
// `EngineBuilder::local_agent` failing to register the directory is a build error, not a run error.

/// Read a text file, or an image when you can see images. Each line starts with its number. A page is
/// at most 2000 lines; its last line says where the next one starts.
#[tool(
    label = "Read a file",
    icon = "read",
    paged,
    parallel = "read",
    path = "path",
    crate = ::adam_llm_agent
)]
pub async fn read_file(
    person: State<PersonDir>,
    ctx: &ToolCtx,
    /// Path in the folder
    path: String,
    /// First line, from 1; -50 = the last 50
    offset: Option<i64>,
    /// Most lines (at most 2000)
    limit: Option<i64>,
) -> Result<ToolOutput, ToolError> {
    files::read_file(&*person, ctx, path, offset, limit, None, None, None).await
}

/// Read up to 32 text files in one call: the first 400 lines or 8 KiB of each, 32 KiB in all.
#[tool(label = "Read files", icon = "read", parallel = "read", crate = ::adam_llm_agent)]
pub async fn read_files(
    person: State<PersonDir>,
    ctx: &ToolCtx,
    /// Paths in the folder
    paths: Vec<String>,
) -> Result<ToolOutput, ToolError> {
    files::read_files(&*person, ctx, paths, None).await
}

/// List a directory; a directory ends in /, a link in @. In a small git repository the files below it are
/// listed too.
#[tool(
    label = "List a directory",
    icon = "search",
    paged,
    parallel = "read",
    path = "path",
    crate = ::adam_llm_agent
)]
pub async fn list_files(
    person: State<PersonDir>,
    ctx: &ToolCtx,
    /// Directory; leave out for the folder itself
    path: Option<String>,
    /// First entry, from 1
    offset: Option<i64>,
    /// Most entries (at most 200)
    limit: Option<i64>,
) -> Result<ToolOutput, ToolError> {
    find::list_files(&*person, ctx, path, offset, limit, None).await
}

/// Find files by name with a glob: ** crosses directories, and a pattern with no / matches a name
/// anywhere. Files that git ignores are left out.
#[tool(
    label = "Find files",
    icon = "search",
    paged,
    parallel = "read",
    path = "path",
    crate = ::adam_llm_agent
)]
pub async fn find_files(
    person: State<PersonDir>,
    ctx: &ToolCtx,
    /// Glob, e.g. `*.md` or `notes/**/*.txt`
    pattern: String,
    /// Directory to look in; leave out for all
    path: Option<String>,
    /// First path, from 1
    offset: Option<i64>,
    /// Most paths (at most 100)
    limit: Option<i64>,
) -> Result<ToolOutput, ToolError> {
    find::find_files(&*person, ctx, pattern, path, offset, limit, None).await
}

/// Search the text of files. Gives path:line:text; `context` shows the lines around each match, so you can
/// read a function without its whole file. Files that git ignores are left out.
#[tool(
    label = "Search files",
    icon = "search",
    paged,
    parallel = "read",
    path = "path",
    crate = ::adam_llm_agent
)]
#[allow(clippy::too_many_arguments)] // the model's arguments, one each
pub async fn search_files(
    person: State<PersonDir>,
    ctx: &ToolCtx,
    /// Regular expression; (?i) ignores case
    pattern: String,
    /// Directory or file to search; leave out for all
    path: Option<String>,
    /// Glob the paths must match, e.g. `*.md`
    include: Option<String>,
    /// The pattern is plain text
    literal: Option<bool>,
    /// First match, from 1
    offset: Option<i64>,
    /// Most matches (at most 100)
    limit: Option<i64>,
    /// Lines to show around each match, on each side (at most 30)
    context: Option<i64>,
) -> Result<ToolOutput, ToolError> {
    find::search_files(
        &*person, ctx, pattern, path, include, literal, offset, limit, context, None,
    )
    .await
}

/// Create a file, or replace the whole of it. For a change to a part use `edit_file` or `apply_patch`.
#[tool(
    label = "Write a file",
    icon = "edit",
    parallel = "write",
    path = "path",
    crate = ::adam_llm_agent
)]
pub async fn write_file(
    person: State<PersonDir>,
    ctx: &ToolCtx,
    /// Path in the folder
    path: String,
    /// The whole new content
    content: String,
) -> Result<ToolOutput, ToolError> {
    files::write_file(&*person, ctx, path, content, None).await
}

/// Apply a unified diff (`--- a/path`, `+++ b/path`, `@@` hunks with context lines) to one or several files,
/// all or nothing. Best for several changes at once.
#[tool(label = "Apply a patch", icon = "edit", parallel = "write", crate = ::adam_llm_agent)]
pub async fn apply_patch(
    person: State<PersonDir>,
    ctx: &ToolCtx,
    /// The unified diff
    patch: String,
) -> Result<ToolOutput, ToolError> {
    files::apply_patch(&*person, ctx, patch, None).await
}

/// Replace exact text in a file: copy `old` from the file, without the line numbers, with enough around it
/// that it is there once. If it is not found, nothing changes and you see the closest lines.
#[tool(
    label = "Edit a file",
    icon = "edit",
    parallel = "write",
    path = "path",
    crate = ::adam_llm_agent
)]
pub async fn edit_file(
    person: State<PersonDir>,
    ctx: &ToolCtx,
    /// Path in the folder
    path: String,
    /// The text to replace
    old: String,
    /// What it becomes; empty deletes it
    new: String,
    /// Replace every place that has it
    replace_all: Option<bool>,
) -> Result<ToolOutput, ToolError> {
    files::edit_file(&*person, ctx, path, old, new, replace_all, None).await
}

/// Run a shell command in the folder: look around, build, test, format, generate. You get the exit code and
/// the output. A long output is cut for you, and `read_output` reads the rest: do not pipe tests or a build
/// into `head`, `tail` or `grep`, which hides a failure and makes you run them again; set `output` to
/// `on_error` for them.
#[tool(label = "Run a command", icon = "execute", crate = ::adam_llm_agent)]
pub async fn run_command(
    person: State<PersonDir>,
    ctx: &ToolCtx,
    /// Shell command, for `bash -lc`
    command: String,
    /// Directory to run in; leave out for the folder
    cwd: Option<String>,
    /// Seconds before it is stopped
    timeout: Option<i64>,
    /// `on_error`: only the exit code when it is 0, else the output; default `full`
    output: Option<String>,
) -> Result<ToolOutput, ToolError> {
    inspect::run_command(&*person, ctx, command, cwd, None, timeout, output).await
}

/// The tool set the local agent registers on top of the engine's screen tools: every file and
/// command tool over `PersonDir`, ready to share the same [`State<PersonDir>`](adam_llm_agent::State)
/// with the hook.
pub fn tool_set() -> adam_llm_agent::ToolSet {
    // `read_output` pages the output `run_command` cuts and keeps: the description of the command
    // tool sends the model to it, so it has it.
    adam_llm_agent::tools![
        ReadFile,
        ReadFiles,
        ListFiles,
        FindFiles,
        SearchFiles,
        WriteFile,
        EditFile,
        ApplyPatch,
        RunCommand,
    ]
    .tool(adam_llm_agent::ReadOutput)
}

/// Says how long a command may run in the description of `run_command`, so the model
/// reads the limit and does not guess it: the time a command gets when its call asks for none,
/// and the most a call's `timeout` may ask for. It offers no tool and refines that description.
#[derive(Debug, Clone, Copy)]
pub struct CommandTime {
    default: Duration,
    most: Duration,
}

impl CommandTime {
    /// The times of `person`'s commands.
    pub fn of(person: &PersonDir) -> Self {
        Self {
            default: person.limits().timeout,
            most: person.most_timeout(),
        }
    }

    /// The sentence the descriptions end with.
    fn sentence(&self) -> String {
        let (default, most) = (self.default.as_secs(), self.most.as_secs());
        if most > default {
            format!(
                " It is stopped after {default} s unless `timeout` asks for more, at most {most} s: ask for what a \
                 build or an install needs."
            )
        } else {
            format!(" It is stopped after {default} s, and `timeout` cannot ask for more.")
        }
    }
}

#[async_trait]
impl ToolSource for CommandTime {
    async fn specs(&self, _ctx: &SourceCtx) -> Vec<ToolSpec> {
        Vec::new()
    }

    /// It offers no tool: an `All` of nothing.
    fn declared(&self) -> Declared {
        Declared::All(Vec::new())
    }

    async fn refine(&self, _ctx: &SourceCtx, specs: &mut [ToolSpec]) {
        let sentence = self.sentence();
        for spec in specs.iter_mut().filter(|spec| spec.name == "run_command") {
            spec.description.push_str(&sentence);
        }
    }

    async fn call(
        &self,
        _ctx: &ToolCtx,
        _name: &str,
        _args: Value,
    ) -> Option<Result<ToolOutput, ToolError>> {
        None
    }
}

/// Tells the agent what it works in ([`PersonDir::briefing`]): the system, whether the folder is a git
/// repository, and the project's own instructions (`AGENTS.md`). It offers no tool.
///
/// The words go after the agent's instructions, in the system prompt of the run's first model call;
/// a file that changes during the run is told as a record of the history, so the request before stays
/// a prefix of the one after.
pub struct Briefing(pub Arc<PersonDir>);

#[async_trait]
impl ToolSource for Briefing {
    async fn specs(&self, _ctx: &SourceCtx) -> Vec<ToolSpec> {
        Vec::new()
    }

    fn declared(&self) -> Declared {
        Declared::All(Vec::new())
    }

    async fn appended_instructions(&self, _ctx: &SourceCtx) -> Option<String> {
        Some(self.0.briefing().await)
    }

    async fn call(
        &self,
        _ctx: &ToolCtx,
        _name: &str,
        _args: Value,
    ) -> Option<Result<ToolOutput, ToolError>> {
        None
    }
}

/// The conversations whose picture is remembered: past it the oldest is forgotten, and one that comes back is given a new picture.
const PICTURES: usize = 64;

/// Tells the agent what its project looks like ([`PersonDir::overview`]), once for each conversation. It offers no tool.
///
/// The same words stand in every request of a conversation: a picture taken again after each edit would be told as a change each
/// time, and one taken again for each message would move the start of the request, which the provider then reads anew at the full
/// price. The words say that the project may have changed since.
pub struct Overview {
    person: Arc<PersonDir>,
    taken: tokio::sync::Mutex<Vec<(String, Option<String>)>>,
}

impl Overview {
    /// The source over the directory `person`.
    pub fn new(person: Arc<PersonDir>) -> Self {
        Self {
            person,
            taken: tokio::sync::Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl ToolSource for Overview {
    async fn specs(&self, _ctx: &SourceCtx) -> Vec<ToolSpec> {
        Vec::new()
    }

    fn declared(&self) -> Declared {
        Declared::All(Vec::new())
    }

    async fn appended_instructions(&self, ctx: &SourceCtx) -> Option<String> {
        let of = match ctx.conversation_id() {
            Some(id) => id.to_owned(),
            None => ctx.root_run_id().to_string(),
        };
        // Held while the picture is taken: two calls of one conversation get the same one.
        let mut taken = self.taken.lock().await;
        if let Some((_, said)) = taken.iter().find(|(id, _)| *id == of) {
            return said.clone();
        }
        let said = self.person.overview().await;
        if taken.len() >= PICTURES {
            taken.remove(0);
        }
        taken.push((of, said.clone()));
        said
    }

    async fn call(
        &self,
        _ctx: &ToolCtx,
        _name: &str,
        _args: Value,
    ) -> Option<Result<ToolOutput, ToolError>> {
        None
    }
}

/// A command tool that may run longer than the agent's default for a tool call (300 s): the tool
/// declares `limit`, so the loop does not drop a command the person's own limit
/// ([`EngineBuilder::local_agent_command_time`](crate::EngineBuilder::local_agent_command_time)) allows. The command's
/// own timeout, which says what happened, fires first: the loop's limit is that plus half a minute.
struct Timed {
    inner: DynTool,
    limit: Duration,
}

impl Timed {
    /// The wrapper for [`ToolSet::wrap`](adam_llm_agent::ToolSet::wrap): only `run_command` is given a limit.
    fn layer(most: Duration) -> impl FnMut(DynTool) -> DynTool {
        move |inner| {
            let name = inner.spec().name;
            if name == "run_command" {
                Arc::new(Self {
                    inner,
                    limit: most + Duration::from_secs(30),
                })
            } else {
                inner
            }
        }
    }
}

#[async_trait]
impl Tool for Timed {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn required_state(&self) -> Vec<StateKey> {
        self.inner.required_state()
    }

    fn events(&self) -> Vec<adam_llm_agent::EventSpec> {
        self.inner.events()
    }

    fn asks_user(&self) -> bool {
        self.inner.asks_user()
    }

    fn paged(&self) -> bool {
        self.inner.paged()
    }

    fn time_limit(&self) -> Option<Duration> {
        Some(self.limit)
    }

    fn time_limit_for(&self, _args: &Value) -> Option<Duration> {
        Some(self.limit)
    }

    fn retry_policy(&self) -> Option<adam_runtime::RetryPolicy> {
        self.inner.retry_policy()
    }

    fn step_style(&self) -> StepStyle {
        self.inner.step_style()
    }

    fn access(&self, args: &Value) -> ToolAccess {
        self.inner.access(args)
    }

    fn waits_together(&self, args: &Value) -> Option<usize> {
        self.inner.waits_together(args)
    }

    fn schema_is_foreign(&self) -> bool {
        self.inner.schema_is_foreign()
    }

    fn read_answer(
        &self,
        call_id: &str,
        args: &Value,
        ui: Option<&Value>,
        payload: &Value,
    ) -> AnswerCheck {
        self.inner.read_answer(call_id, args, ui, payload)
    }

    fn preview(
        &self,
        call_id: &str,
        context: &serde_json::Map<String, Value>,
    ) -> Option<adam_llm_agent::Preview> {
        self.inner.preview(call_id, context)
    }

    async fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutput, ToolError> {
        self.inner.call(ctx, args).await
    }
}

/// [`tool_set`], with `run_command` allowed to run for up to `most` (and half a minute more
/// for the loop's own bound), so a command the person's limit allows is never dropped by the agent's
/// default time limit for a tool call.
pub(crate) fn tool_set_within(most: Option<Duration>) -> adam_llm_agent::ToolSet {
    match most {
        Some(most) => tool_set().wrap(Timed::layer(most)),
        None => tool_set(),
    }
}

/// The hook the local agent installs: asks before every write or command, lets reads through.
pub fn plugin() -> Arc<dyn Plugin> {
    Arc::new(AsksBeforeWritingOrCommand)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    /// The agent drops a tool call at 300 s unless the tool says it may run longer: a command the person's
    /// limit allows (10 minutes) must not be cut at 5, and only the command tool is given the time.
    #[test]
    fn a_command_the_limit_allows_is_not_dropped_by_the_default_time_limit_of_a_tool_call() {
        let long = tool_set_within(Some(Duration::from_secs(600)));
        let command = long.get("run_command").unwrap();
        assert_eq!(command.time_limit(), Some(Duration::from_secs(630)));
        assert_eq!(
            command.time_limit_for(&serde_json::json!({"timeout": 600})),
            Some(Duration::from_secs(630))
        );
        assert_eq!(long.get("read_file").unwrap().time_limit(), None);
        assert_eq!(command.spec().name, "run_command");
        let plain = tool_set_within(None);
        assert_eq!(plain.get("run_command").unwrap().time_limit(), None);
    }

    use serde_json::json;

    use super::*;

    /// The hook says which tools it may ask about, and asks exactly about them: a reply of several
    /// writes is asked one call after another (the loop runs a call a hook may ask about by itself).
    #[test]
    fn the_hook_asks_about_exactly_the_tools_it_declares() {
        let plugin = AsksBeforeWritingOrCommand;
        for tool in [
            "write_file",
            "edit_file",
            "apply_patch",
            "run_command",
            "run",
            "read_file",
            "read_files",
            "list_files",
            "find_files",
            "search_files",
        ] {
            let mut arguments = json!({});
            let asks = matches!(
                plugin.before_tool(&mut build_call(tool, &mut arguments)),
                Ok(Decision::Ask(_))
            );
            assert_eq!(plugin.asks_about(tool), asks, "{tool}");
        }
    }

    /// Build a `HookedCall` with `tool` and `arguments` JSON for the hook to inspect.
    fn build_call<'a>(tool: &'a str, arguments: &'a mut serde_json::Value) -> HookedCall<'a> {
        HookedCall { tool, arguments }
    }

    /// Drive the hook with `tool` and `arguments` and unwrap the `Decision::Ask(question)`.
    fn ask(tool: &str, arguments: &mut serde_json::Value) -> String {
        let plugin = AsksBeforeWritingOrCommand;
        let mut call = build_call(tool, arguments);
        let verdict = plugin.before_tool(&mut call).expect("the hook returns Ok");
        match verdict {
            Decision::Ask(q) => q,
            other => panic!("expected Ask, got {other:?}"),
        }
    }

    /// `write_file` parks with the path when one is given; still parks (with a graceful
    /// question) when the path is missing or empty.
    #[test]
    fn write_file_asks_when_path_is_present_missing_or_empty() {
        let mut args = json!({ "path": "notes.txt", "content": "hi\n" });
        let q = ask("write_file", &mut args);
        assert!(
            q.contains("`notes.txt`") && q.contains("Write"),
            "the question names the path: {q}"
        );

        let mut args = json!({ "content": "hi\n" });
        let q = ask("write_file", &mut args);
        assert!(
            q.contains("Write") && q.contains("did not name a path"),
            "a missing path still asks, gracefully: {q}"
        );

        let mut args = json!({ "path": "", "content": "hi\n" });
        let q = ask("write_file", &mut args);
        assert!(
            q.contains("Write") && q.contains("did not name a path"),
            "an empty path still asks, gracefully: {q}"
        );
    }

    /// `edit_file` parks with the path when one is given; still parks when the path is missing or
    /// empty.
    #[test]
    fn edit_file_asks_when_path_is_present_missing_or_empty() {
        let mut args = json!({ "path": "notes.txt", "old": "a", "new": "b" });
        let q = ask("edit_file", &mut args);
        assert!(
            q.contains("`notes.txt`") && q.contains("Edit"),
            "the question names the path: {q}"
        );

        let mut args = json!({ "old": "a", "new": "b" });
        let q = ask("edit_file", &mut args);
        assert!(
            q.contains("Edit") && q.contains("did not name a path"),
            "a missing path still asks: {q}"
        );

        let mut args = json!({ "path": "", "old": "a", "new": "b" });
        let q = ask("edit_file", &mut args);
        assert!(
            q.contains("Edit") && q.contains("did not name a path"),
            "an empty path still asks: {q}"
        );
    }

    /// `apply_patch` parks with the patch's paths; the first component is stripped (the way
    /// `git apply -p1` strips it). Still parks when no path parses or the patch is missing.
    #[test]
    fn apply_patch_asks_with_paths_stripped_like_git_apply_p1() {
        let patch = "--- a/notes.txt\n\
                     +++ a/notes.txt\n\
                     @@ -1 +1 @@\n\
                     -old\n\
                     +new\n";
        let mut args = json!({ "patch": patch });
        let q = ask("apply_patch", &mut args);
        assert!(
            q.contains("notes.txt"),
            "the question names the path with the first component stripped: {q}"
        );

        // An arbitrary first component (the bug the test for BLOCKING 1.1 catches).
        let patch = "--- x/notes.txt\n\
                     +++ x/notes.txt\n\
                     @@ -1 +1 @@\n\
                     -old\n\
                     +new\n";
        let mut args = json!({ "patch": patch });
        let q = ask("apply_patch", &mut args);
        assert!(
            q.contains("notes.txt") && !q.contains("x/notes.txt"),
            "the arbitrary `x/` is stripped: {q}"
        );

        // A patch without `+++ ` lines.
        let patch = "@@ -1 +1 @@\n-old\n+new\n";
        let mut args = json!({ "patch": patch });
        let q = ask("apply_patch", &mut args);
        assert!(
            q.contains("patch") && q.contains("did not name"),
            "a patch without `+++ ` still asks, gracefully: {q}"
        );

        // A patch the model did not send.
        let mut args = json!({});
        let q = ask("apply_patch", &mut args);
        assert!(
            q.contains("patch") && q.contains("did not name"),
            "a missing patch still asks: {q}"
        );
    }

    /// The patch format of other coding agents names its files in its own way.
    #[test]
    fn a_begin_patch_envelope_names_its_files_in_the_question() {
        let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-old\n+++ b/x\n*** Add File: b.rs\n+new\n\
                     *** Delete File: c.rs\n*** End Patch";
        let mut args = json!({ "patch": patch });
        let q = ask("apply_patch", &mut args);
        for name in ["src/a.rs", "b.rs", "c.rs"] {
            assert!(q.contains(name), "{name} is named: {q}");
        }
        assert!(!q.contains("b/x"), "a line of the change is no file: {q}");
    }

    /// A deletion's `+++ /dev/null` does not become `dev/null` in the question: `-p1` would strip
    /// the leading `/`, leaving a path that is not the person's file. The path is skipped, the
    /// question still asks (other paths on the patch may be real), and it does not contain
    /// `dev/null`.
    #[test]
    fn apply_patch_skips_dev_null_so_the_question_does_not_name_it() {
        let patch = "--- a/notes.txt\n\
                     +++ /dev/null\n\
                     @@ -1 +1 @@\n\
                     -old\n\
                     +new\n";
        let mut args = json!({ "patch": patch });
        let q = ask("apply_patch", &mut args);
        assert!(q.contains("notes.txt"), "the real path is named: {q}");
        assert!(
            !q.contains("dev/null"),
            "the deletion side is not named: {q}"
        );
    }

    /// `run_command` parks with the command and (when set) the cwd; still parks when the command
    /// is missing or empty.
    #[test]
    fn run_command_asks_with_command_and_optional_cwd() {
        let mut args = json!({ "command": "ls -la" });
        let q = ask("run_command", &mut args);
        assert!(
            q.contains("`ls -la`") && q.contains("run_command"),
            "the question names the command: {q}"
        );

        let mut args = json!({ "command": "ls -la", "cwd": "sub" });
        let q = ask("run_command", &mut args);
        assert!(
            q.contains("`sub`") && q.contains("`ls -la`"),
            "the cwd and command are both named: {q}"
        );

        let mut args = json!({ "cwd": "sub" });
        let q = ask("run_command", &mut args);
        assert!(
            q.contains("`sub`") && q.contains("did not name a command"),
            "a missing command still asks: {q}"
        );

        let mut args = json!({ "command": "" });
        let q = ask("run_command", &mut args);
        assert!(
            q.contains("did not name a command"),
            "an empty command still asks: {q}"
        );
    }

    /// A whitespace-only command is treated as missing (`trim().is_empty()`): the model did not
    /// name one. The raw command is shown verbatim when it is not empty.
    #[test]
    fn run_command_treats_a_whitespace_only_command_as_missing() {
        let mut args = json!({ "command": "   \t  " });
        let q = ask("run_command", &mut args);
        assert!(
            q.contains("did not name a command"),
            "whitespace is not a command: {q}"
        );

        // Non-empty raw command: shown verbatim.
        let mut args = json!({ "command": " echo hello " });
        let q = ask("run_command", &mut args);
        assert!(
            q.contains("` echo hello `"),
            "the raw command is shown verbatim: {q}"
        );
    }

    /// `run` parks with the command and the tool's own name; still parks when the command is
    /// missing or empty.
    #[test]
    fn run_asks_with_command_and_optional_cwd() {
        let mut args = json!({ "command": "npm install" });
        let q = ask("run", &mut args);
        assert!(
            q.contains("`npm install`") && q.contains("`run`"),
            "the question names the command and the tool: {q}"
        );

        let mut args = json!({ "command": "npm install", "cwd": "ui" });
        let q = ask("run", &mut args);
        assert!(
            q.contains("`ui`") && q.contains("`npm install`"),
            "the cwd and command are both named: {q}"
        );

        let mut args = json!({ "cwd": "ui" });
        let q = ask("run", &mut args);
        assert!(
            q.contains("`ui`") && q.contains("did not name a command"),
            "a missing command still asks: {q}"
        );
    }

    /// `run` treats a whitespace-only command as missing, like `run_command`.
    #[test]
    fn run_treats_a_whitespace_only_command_as_missing() {
        let mut args = json!({ "command": "   " });
        let q = ask("run", &mut args);
        assert!(
            q.contains("did not name a command"),
            "whitespace is not a command: {q}"
        );
    }

    /// `read_file` and `read_files` never park: a read passes without asking.
    #[test]
    fn reads_never_ask() {
        let plugin = AsksBeforeWritingOrCommand;

        let mut args = json!({ "path": "notes.txt" });
        let mut call = build_call("read_file", &mut args);
        let verdict = plugin.before_tool(&mut call).expect("the hook returns Ok");
        assert!(
            matches!(verdict, Decision::Continue),
            "read_file is Continue: got {verdict:?}"
        );

        let mut args = json!({ "paths": ["a.txt", "b.txt"] });
        let mut call = build_call("read_files", &mut args);
        let verdict = plugin.before_tool(&mut call).expect("the hook returns Ok");
        assert!(
            matches!(verdict, Decision::Continue),
            "read_files is Continue: got {verdict:?}"
        );

        for (tool, mut args) in [
            ("list_files", json!({ "path": "notes" })),
            ("find_files", json!({ "pattern": "*.md" })),
            ("search_files", json!({ "pattern": "todo" })),
        ] {
            let mut call = build_call(tool, &mut args);
            let verdict = plugin.before_tool(&mut call).expect("the hook returns Ok");
            assert!(
                matches!(verdict, Decision::Continue),
                "{tool} is Continue: got {verdict:?}"
            );
        }
    }

    /// A patch with more than `PATHS_IN_QUESTION` paths names the first eight and says "and N more".
    #[test]
    fn apply_patch_truncates_the_paths_list_with_an_and_n_more() {
        let mut patch = String::new();
        for i in 0..(PATHS_IN_QUESTION + 3) {
            patch.push_str(&format!("--- a/file_{i}.txt\n+++ a/file_{i}.txt\n"));
        }
        let mut args = json!({ "patch": patch });
        let q = ask("apply_patch", &mut args);
        let expected_total = PATHS_IN_QUESTION + 3;
        assert!(
            q.contains(&format!("{expected_total} file(s)")),
            "the question names the total: {q}"
        );
        assert!(q.contains("and 3 more"), "the question names the rest: {q}");
        // The first eight are listed in order, not the rest.
        assert!(
            q.contains("file_0.txt") && q.contains("file_7.txt"),
            "the first eight are listed: {q}"
        );
        assert!(
            !q.contains("file_8.txt"),
            "the rest are summarised, not listed: {q}"
        );
    }

    /// The hook's `name` is the plugin's own identifier.
    #[test]
    fn the_hook_has_a_name() {
        assert_eq!(
            AsksBeforeWritingOrCommand.name(),
            "asks-before-writing-or-command"
        );
    }
}
