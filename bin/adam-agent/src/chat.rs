//! `adam-agent chat [--url URL] [--files DIR] [MESSAGE...]`: talk to a running agent from a terminal, over the standard
//! A2A binding. In the container of a self-hosted agent it needs no argument: it finds the server on loopback and the
//! token in the environment the server reads.
//!
//! A task that asks something gets the next line as its answer. A finished task is continued by a new one that refers to
//! it (`referenceTaskIds`), so the agent keeps the conversation. What the agent says is data: control characters are
//! dropped before it reaches the terminal, and a file it sends is written under its bare name, never over another file.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use a2a::{
    A2AError, Artifact, CancelTaskRequest, GetTaskRequest, Message, Part, PartContent, Role,
    SendMessageRequest, StreamResponse, SubscribeToTaskRequest, Task, TaskState, TaskStatus,
};
use a2a_client::auth::AuthInterceptor;
use a2a_client::jsonrpc::JsonRpcTransport;
use a2a_client::{A2AClient, Transport};
use anyhow::{Context as _, Result, bail};
use futures::StreamExt as _;
use futures::stream::BoxStream;
use secrecy::{ExposeSecret as _, SecretString};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use url::{Host, Url};

const USAGE: &str = "\
Usage: adam-agent chat [--url URL] [--files DIR] [MESSAGE...]

Talks to a running agent. With a MESSAGE it prints one answer and exits.

  --url URL    The agent's address (default: ADAM_AGENT_URL, else http://127.0.0.1:8080).
  --files DIR  Where files the agent sends are kept (default: files).

The token is ADAM_AGENT_TOKEN, else the first of A2A_BEARER_TOKENS. The agent must serve
A2A_BINDINGS=standard. In the chat, /new starts another conversation, /quit leaves, and
Ctrl-C stops the task that runs.
";

/// `EX_USAGE`.
const EX_USAGE: u8 = 64;

/// The answer to `chat`, or `None` when `args` ask for something else. A wrong command line is 64, a failure 1.
pub async fn answer(args: &[OsString]) -> Option<ExitCode> {
    if args.first()?.to_str() != Some("chat") {
        return None;
    }
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let options = match Options::parse(args.get(1..).unwrap_or_default(), env) {
        Ok(Some(options)) => options,
        Ok(None) => {
            print!("{USAGE}");
            return Some(ExitCode::SUCCESS);
        }
        Err(e) => {
            eprintln!("adam-agent chat: {e:#}\n\n{USAGE}");
            return Some(ExitCode::from(EX_USAGE));
        }
    };
    Some(match run(options).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("adam-agent chat: {e:#}");
            ExitCode::FAILURE
        }
    })
}

struct Options {
    url: Url,
    token: SecretString,
    files: PathBuf,
    message: Option<String>,
}

impl Options {
    /// `None` is a call for help.
    fn parse(args: &[OsString], env: impl Fn(&str) -> Option<String>) -> Result<Option<Self>> {
        let mut url = env("ADAM_AGENT_URL").unwrap_or_else(|| "http://127.0.0.1:8080".into());
        let mut files = PathBuf::from("files");
        let mut words: Vec<String> = Vec::new();
        let mut args = args.iter().map(|a| a.to_string_lossy().into_owned());
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--help" | "-h" if words.is_empty() => return Ok(None),
                "--url" if words.is_empty() => url = args.next().context("--url needs a value")?,
                "--files" if words.is_empty() => {
                    files = args.next().context("--files needs a value")?.into();
                }
                option if words.is_empty() && option.starts_with("--") => {
                    bail!("no option {option}")
                }
                _ => words.push(arg),
            }
        }
        let url = Url::parse(&url).context("the agent's address is not a URL")?;
        // The token goes with every call.
        if url.scheme() != "https" && !(url.scheme() == "http" && is_loopback(&url)) {
            bail!("the agent's address must be https, or http on this machine");
        }
        let token = env("ADAM_AGENT_TOKEN")
            .or_else(|| {
                env("A2A_BEARER_TOKENS")?
                    .split(',')
                    .next()
                    .map(str::to_owned)
            })
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .context("no token: set ADAM_AGENT_TOKEN")?;
        Ok(Some(Self {
            url,
            token: token.into(),
            files,
            message: (!words.is_empty()).then(|| words.join(" ")),
        }))
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

async fn run(options: Options) -> Result<()> {
    let mut http = reqwest::Client::builder()
        // A redirect could carry the token somewhere nobody named.
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10));
    if is_loopback(&options.url) {
        http = http.no_proxy();
    }
    let http = http.build().context("cannot build an HTTP client")?;
    let name = agent_name(&http, &options.url).await?;
    let transport = JsonRpcTransport::new(http, options.url.to_string());
    let client = A2AClient::new(Box::new(transport) as Box<dyn Transport>).with_interceptors(vec![
        Arc::new(AuthInterceptor::bearer(
            options.token.expose_secret().to_owned(),
        )),
    ]);
    let mut chat = Chat {
        client,
        name,
        files: options.files,
        conversation: Conversation::default(),
    };
    if let Some(message) = options.message {
        return match chat.send(&message).await? {
            TaskState::Completed | TaskState::InputRequired => Ok(()),
            state => bail!("the task ended as {state:?}"),
        };
    }
    chat.talk().await
}

/// The name on the agent's card, which is public. It also says whether an agent answers at all.
async fn agent_name(http: &reqwest::Client, url: &Url) -> Result<String> {
    let card = url.join("/.well-known/agent-card.json")?;
    let answer = http
        .get(card)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .with_context(|| format!("no agent answers at {url}"))?;
    let card: serde_json::Value = answer.json().await.context("the agent's card is no JSON")?;
    let standard = card["supportedInterfaces"]
        .as_array()
        .is_some_and(|all| all.iter().any(|i| i["protocolBinding"] == "JSONRPC"));
    if !standard {
        bail!(
            "the agent at {url} does not serve the standard A2A binding: set A2A_BINDINGS=standard on it"
        );
    }
    Ok(clean(card["name"].as_str().unwrap_or("agent")))
}

/// Where the conversation stands.
#[derive(Default)]
struct Conversation {
    context: Option<String>,
    task: Option<String>,
    /// The task waits for an answer.
    asked: bool,
}

impl Conversation {
    /// The next message: the answer to a task that asked, or a new task that refers to the last one.
    fn message(&self, text: &str) -> Message {
        let mut message = Message::new(Role::User, vec![Part::text(text)]);
        message.context_id.clone_from(&self.context);
        match &self.task {
            Some(task) if self.asked => message.task_id = Some(task.clone()),
            Some(task) => message.reference_task_ids = Some(vec![task.clone()]),
            None => {}
        }
        message
    }
}

/// How often, and how far apart, a broken stream is looked for again: about a minute.
const RECONNECT_TRIES: u32 = 30;
const RECONNECT_PAUSE: Duration = Duration::from_secs(2);

/// A task found again after its stream broke.
enum Followed {
    /// It still runs.
    Stream(BoxStream<'static, Result<StreamResponse, A2AError>>),
    /// It stopped meanwhile.
    Over(Box<Task>),
}

struct Chat {
    client: A2AClient<Box<dyn Transport>>,
    name: String,
    files: PathBuf,
    conversation: Conversation,
}

impl Chat {
    async fn talk(&mut self) -> Result<()> {
        println!(
            "Chatting with {}. /new starts a new conversation, /quit leaves.",
            self.name
        );
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        loop {
            print!("\nyou: ");
            std::io::stdout().flush()?;
            let Some(line) = lines.next_line().await.context("read what you typed")? else {
                println!();
                return Ok(());
            };
            match line.trim() {
                "" => {}
                "/quit" => return Ok(()),
                "/new" => {
                    self.conversation = Conversation::default();
                    println!("(new conversation)");
                }
                text => {
                    // One that failed does not end the chat.
                    if let Err(e) = self.send(text).await {
                        println!("({e:#})");
                    }
                }
            }
        }
    }

    /// Sends one message, prints what comes back, and says how the task stopped.
    async fn send(&mut self, text: &str) -> Result<TaskState> {
        let request = SendMessageRequest {
            message: self.conversation.message(text),
            configuration: None,
            metadata: None,
            tenant: None,
        };
        let mut stream = self.client.send_streaming_message(&request).await?;
        let mut last: Option<TaskStatus> = None;
        loop {
            let event = tokio::select! {
                event = stream.next() => event,
                _ = tokio::signal::ctrl_c() => {
                    self.stop().await?;
                    continue;
                }
            };
            let event = match event {
                Some(Ok(event)) => event,
                None => break,
                // The agent keeps the task: a restart of it, or a cut line, only ends the stream.
                Some(Err(e)) => match self.follow_again().await {
                    Some(Followed::Stream(again)) => {
                        stream = again;
                        continue;
                    }
                    Some(Followed::Over(task)) => StreamResponse::Task(*task),
                    None => return Err(e).context("the connection broke"),
                },
            };
            match event {
                StreamResponse::Task(task) => {
                    self.conversation.context = Some(task.context_id);
                    self.conversation.task = Some(task.id);
                    last = Some(task.status);
                }
                StreamResponse::StatusUpdate(update) => {
                    self.conversation.context = Some(update.context_id);
                    self.conversation.task = Some(update.task_id);
                    if update.status.state == TaskState::Working
                        && let Some(step) = words(&update.status).lines().next()
                    {
                        println!("  · {step}");
                    }
                    last = Some(update.status);
                }
                StreamResponse::ArtifactUpdate(update) => {
                    let append = update.append == Some(true);
                    match save(&self.files, &update.artifact, append) {
                        Ok(paths) => paths
                            .iter()
                            .for_each(|p| println!("  · file: {}", p.display())),
                        Err(e) => println!("  · a file could not be kept: {e:#}"),
                    }
                }
                StreamResponse::Message(message) => {
                    println!("\n{}: {}", self.name, text_of(&message));
                    return Ok(TaskState::Completed);
                }
            }
        }
        let status = last.context("the agent ended the answer without a state")?;
        self.conversation.asked = status.state == TaskState::InputRequired;
        println!("\n{}: {}", self.name, words(&status));
        match &status.state {
            TaskState::Completed | TaskState::InputRequired => {}
            other => println!("({other:?})"),
        }
        Ok(status.state)
    }

    /// Finds the task again after its stream broke, for as long as a restart of the agent takes.
    async fn follow_again(&self) -> Option<Followed> {
        let task = self.conversation.task.clone()?;
        println!("  · the connection broke, looking for the agent");
        for _ in 0..RECONNECT_TRIES {
            tokio::time::sleep(RECONNECT_PAUSE).await;
            let get = GetTaskRequest {
                id: task.clone(),
                history_length: Some(0),
                tenant: None,
            };
            let Ok(found) = self.client.get_task(&get).await else {
                continue;
            };
            if found.status.state.is_terminal() || found.status.state == TaskState::InputRequired {
                return Some(Followed::Over(Box::new(found)));
            }
            let subscribe = SubscribeToTaskRequest {
                id: task.clone(),
                tenant: None,
            };
            if let Ok(stream) = self.client.subscribe_to_task(&subscribe).await {
                println!("  · the agent is back and goes on");
                return Some(Followed::Stream(stream));
            }
        }
        None
    }

    /// Cancels the task that runs. Its stream then ends by itself.
    async fn stop(&self) -> Result<()> {
        let Some(task) = &self.conversation.task else {
            bail!("stopped before the agent took the message");
        };
        println!("\n(stopping)");
        let request = CancelTaskRequest {
            id: task.clone(),
            metadata: None,
            tenant: None,
        };
        self.client.cancel_task(&request).await?;
        Ok(())
    }
}

/// The words of a status, or nothing.
fn words(status: &TaskStatus) -> String {
    status.message.as_ref().map(text_of).unwrap_or_default()
}

fn text_of(message: &Message) -> String {
    let texts = message.parts.iter().filter_map(|part| match &part.content {
        PartContent::Text(text) => Some(text.as_str()),
        _ => None,
    });
    clean(&texts.collect::<Vec<_>>().join("\n"))
}

/// `text` without what a terminal would obey.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// Writes the files of an artifact into `dir`, and says where. An artifact without file bytes writes nothing.
fn save(dir: &Path, artifact: &Artifact, append: bool) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for part in &artifact.parts {
        let PartContent::Raw(bytes) = &part.content else {
            continue;
        };
        if append {
            bail!("it came in pieces, which this chat does not join");
        }
        let given = part.filename.as_deref().or(artifact.name.as_deref());
        std::fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
        paths.push(write_new(dir, &bare_name(given.unwrap_or("file")), bytes)?);
    }
    Ok(paths)
}

/// The last part of a name, which cannot leave the folder or hide in it.
fn bare_name(given: &str) -> String {
    let last = given.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = clean(last).replace(['\n', '\t'], " ");
    let name = name.trim().trim_start_matches('.');
    if name.is_empty() {
        "file".into()
    } else {
        name.into()
    }
}

/// Writes `name`, or `name` with a number when it is taken.
fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) => (stem, format!(".{extension}")),
        None => (name, String::new()),
    };
    for n in 1..1000 {
        let path = dir.join(match n {
            1 => name.to_owned(),
            n => format!("{stem}-{n}{extension}"),
        });
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                file.write_all(bytes)
                    .with_context(|| format!("write {}", path.display()))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("write {}", path.display())),
        }
    }
    bail!("{name} is there a thousand times")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str], env: &[(&str, &str)]) -> Result<Option<Options>> {
        let args: Vec<OsString> = args.iter().map(Into::into).collect();
        Options::parse(&args, |name| {
            let found = env.iter().find(|(k, _)| *k == name);
            found.map(|(_, v)| (*v).to_owned())
        })
    }

    #[test]
    fn beside_the_server_it_needs_no_argument() {
        let options = parse(&[], &[("A2A_BEARER_TOKENS", "one, two")]);
        let options = options.unwrap().unwrap();
        assert_eq!(options.url.as_str(), "http://127.0.0.1:8080/");
        assert_eq!(options.token.expose_secret(), "one");
        assert!(options.message.is_none());
    }

    #[test]
    fn the_words_after_the_options_are_the_message() {
        let token = [("ADAM_AGENT_TOKEN", "t")];
        let options = parse(&["--files", "out", "what", "is", "--url"], &token);
        let options = options.unwrap().unwrap();
        assert_eq!(options.files, PathBuf::from("out"));
        assert_eq!(options.message.as_deref(), Some("what is --url"));
        assert!(parse(&["--nope"], &token).is_err());
        assert!(parse(&["--help"], &[]).unwrap().is_none());
    }

    #[test]
    fn a_token_never_leaves_the_machine_in_clear() {
        let token = [("ADAM_AGENT_TOKEN", "t")];
        for refused in [
            "http://example.com",
            "http://10.0.0.4:8080",
            "ftp://localhost",
        ] {
            assert!(parse(&["--url", refused], &token).is_err(), "{refused}");
        }
        for taken in [
            "https://example.com",
            "http://localhost:9",
            "http://[::1]:9",
        ] {
            assert!(parse(&["--url", taken], &token).is_ok(), "{taken}");
        }
        assert!(parse(&[], &[]).is_err(), "no token");
    }

    #[test]
    fn an_answer_goes_to_the_task_that_asked_and_a_new_task_refers_to_the_last() {
        let mut conversation = Conversation::default();
        let first = conversation.message("hi");
        assert!(first.context_id.is_none() && first.task_id.is_none());
        conversation.context = Some("c".into());
        conversation.task = Some("t".into());
        conversation.asked = true;
        assert_eq!(conversation.message("yes").task_id.as_deref(), Some("t"));
        conversation.asked = false;
        let next = conversation.message("more");
        assert!(next.task_id.is_none());
        assert_eq!(next.reference_task_ids, Some(vec!["t".to_owned()]));
        assert_eq!(next.context_id.as_deref(), Some("c"));
    }

    #[test]
    fn what_the_agent_says_cannot_drive_the_terminal() {
        assert_eq!(clean("a\u{1b}[2Jb\r\nc\u{9b}d"), "a[2Jb\ncd");
    }

    #[test]
    fn a_file_stays_in_its_folder_and_never_replaces_another() {
        for (given, bare) in [
            ("../../etc/passwd", "passwd"),
            ("..\\x.md", "x.md"),
            (".bashrc", "bashrc"),
            ("..", "file"),
            ("", "file"),
        ] {
            assert_eq!(bare_name(given), bare, "{given}");
        }
        let dir = tempfile::tempdir().unwrap();
        let first = write_new(dir.path(), "a.md", b"1").unwrap();
        let second = write_new(dir.path(), "a.md", b"2").unwrap();
        assert_eq!(second, dir.path().join("a-2.md"));
        assert_eq!(std::fs::read(first).unwrap(), b"1");
    }
}
