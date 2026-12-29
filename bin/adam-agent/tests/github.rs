//! GitHub for a `chat` agent, against the **real** `github-mcp-server` (`ADAM_TEST_GITHUB_MCP_SERVER` = the path of that
//! binary; skipped without it) and a mock GitHub: whose messages reach GitHub, with which token, and what each
//! `GITHUB_ACCESS` lets through.
#![allow(clippy::unwrap_used, clippy::expect_used)] // integration tests assert by unwrapping

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use a2a::{Message, Part, Role, Task, TaskState};
use adam::mcp::McpPolicy;
use adam_a2a::{Caller, TaskBackend as _};
use adam_agent::{ApprovalTools, GitHubTools, WorkerParts, agents, folder};
use adam_code_host_github::testing::TestAppKey;
use adam_core::{DynStore, MemoryStore};
use adam_model::{MockModel, ToolCall};
use adam_runtime::Runtime;
use adam_service::{RuntimeOptions, Service};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The person whose GitHub it is, as the A2A server names them.
const OWNER: &str = "person-a";
/// The installation's token the mock GitHub gives.
const TOKEN: &str = "ghs_chatInstallationToken0123456789abcdef";
const COMMENTS: &str = "/api/v3/repos/acme/widgets/issues/7/comments";

/// The server as a deployment runs it beside the agent: on loopback, with no credential.
struct Sidecar {
    _child: tokio::process::Child,
}

impl Sidecar {
    async fn start(binary: &PathBuf, port: u16, github: &str) -> Self {
        let child = tokio::process::Command::new(binary)
            .args(["http", "--toolsets", "context,repos,issues,pull_requests"])
            .args(["--listen-host", "127.0.0.1", "--port", &port.to_string()])
            .args(["--gh-host", github])
            .env_clear()
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        for _ in 0..200 {
            if tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok()
            {
                return Self { _child: child };
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the GitHub MCP server did not listen");
    }
}

async fn github() -> MockServer {
    let github = MockServer::start().await;
    for (verb, at, status, body) in [
        (
            "GET",
            "/orgs/acme/installation",
            200,
            json!({"id": 111, "account": {"login": "acme"}, "suspended_at": null}),
        ),
        (
            "POST",
            "/app/installations/111/access_tokens",
            201,
            json!({"token": TOKEN, "expires_at": "2099-01-01T00:00:00Z"}),
        ),
        (
            "POST",
            COMMENTS,
            201,
            json!({"id": 1, "html_url": "https://github.example/c/1"}),
        ),
    ] {
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&github)
            .await;
    }
    github
}

/// The `Authorization` of every comment GitHub received.
async fn comments(github: &MockServer) -> Vec<String> {
    let requests = github.received_requests().await.unwrap();
    requests
        .iter()
        .filter(|r| r.url.path() == COMMENTS)
        .map(|r| r.headers["authorization"].to_str().unwrap().to_owned())
        .collect()
}

/// What came of one message that makes the model comment on an issue.
struct Outcome {
    task: Task,
    comments: Vec<String>,
    /// The `github` tools the model was offered.
    offered: Vec<String>,
    /// Everything the model read, as text.
    read: String,
}

async fn comment_as(binary: &PathBuf, caller: &str, access: &str) -> Outcome {
    let github = github().await;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .unwrap()
        .port();
    let _sidecar = Sidecar::start(binary, port, &github.uri()).await;
    let vars = HashMap::from([
        ("GITHUB_APP_ID", "12345".to_owned()),
        ("GITHUB_APP_OWNERS", "acme".to_owned()),
        ("GITHUB_APP_PRIVATE_KEY", TestAppKey::generate().pkcs8_pem),
        ("GITHUB_API_URL", github.uri()),
        ("GITHUB_MCP_URL", format!("http://127.0.0.1:{port}")),
        ("GITHUB_ACCESS", access.to_owned()),
        ("GITHUB_ONLY_FOR", OWNER.to_owned()),
    ]);
    let mut problems = Vec::new();
    let tools = GitHubTools::parse(&|name: &str| vars.get(name).cloned(), &mut problems)
        .unwrap_or_else(|| panic!("{problems:?}"));

    let model = Arc::new(MockModel::new());
    model
        .push_tool_calls(vec![ToolCall {
            id: "c1".into(),
            name: "github__add_issue_comment".into(),
            arguments: json!({"owner": "acme", "repo": "widgets", "issue_number": 7, "body": "hello"}),
            ..Default::default()
        }])
        .push_text("done");
    let files = common::chat();
    let def = tools
        .add_to(folder::load(files.path()).unwrap().def)
        .unwrap();
    let options = || RuntimeOptions {
        poll_interval: Duration::from_millis(10),
        ..RuntimeOptions::default()
    };
    let parts = WorkerParts {
        hooks: adam_llm_agent::HookSet::new(),
        approval_tools: ApprovalTools::default().and(tools.access.asks_about()),
        model: model.clone(),
        alias: "test-model",
        profiles: adam_model::ModelProfiles::default(),
        mcp: tools.bind(McpPolicy::default()).unwrap(),
        options: options(),
        step_io: adam_llm_agent::StepIo::default(),
        max_parallel: 10,
        parking: adam_llm_agent::ModelParking::default(),
        switch_confirm: adam_model::SwitchConfirm::default(),
        model_prompts: adam_model::ModelPrompts::built_in(),
        urgency: adam_model::UrgencyPolicy::default(),
        inline_upload_threshold: adam_a2a::DEFAULT_UPLOADS_INLINE_MAX_BYTES,
        max_access_tier: adam_a2a::AccessTier::Auto,
        admission: None,
    };
    let built = agents(def, None, Some(parts)).await.expect("it assembles");
    let store: DynStore = Arc::new(MemoryStore::new());
    let service = Service::new(
        (built.register)(Runtime::builder(store)),
        built.name,
        &built.options,
    )
    .with_inbound(built.inbound);
    let runtime = service.runtime.clone();
    let worker =
        tokio::spawn(async move { runtime.run_worker(std::future::pending::<()>()).await });

    let caller = Caller::new(caller);
    let message = Message::new(Role::User, vec![Part::text("comment on issue 7")]);
    let mut task = service
        .backend
        .submit(caller.clone(), message, None, None)
        .await
        .unwrap();
    for _ in 0..1000 {
        if task.status.state.is_terminal() || task.status.state == TaskState::InputRequired {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        task = service
            .backend
            .get(&caller, &task.id)
            .await
            .unwrap()
            .unwrap();
    }
    worker.abort();
    let requests = model.requests();
    Outcome {
        task,
        comments: comments(&github).await,
        offered: requests[0]
            .tools
            .iter()
            .filter(|t| t.name.starts_with("github__"))
            .map(|t| t.name.clone())
            .collect(),
        read: format!("{requests:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chat_agent_uses_its_makers_github_and_nobody_elses_message_does() {
    let Some(binary) = std::env::var_os("ADAM_TEST_GITHUB_MCP_SERVER")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    else {
        eprintln!("skipping: ADAM_TEST_GITHUB_MCP_SERVER is not the path of a github-mcp-server");
        return;
    };

    // The maker's message, `write`: the comment is made at once, with the installation's token, which the model never reads.
    let made = comment_as(&binary, OWNER, "write").await;
    assert_eq!(made.task.status.state, TaskState::Completed);
    assert_eq!(made.comments, [format!("Bearer {TOKEN}")]);
    assert!(!made.read.contains(TOKEN));
    assert_eq!(made.offered.len(), 15, "{:?}", made.offered);

    // Somebody else's message: nothing is sent, and the model is told why.
    let other = comment_as(&binary, "person-b", "write").await;
    assert_eq!(other.task.status.state, TaskState::Completed);
    assert!(other.comments.is_empty());
    assert!(
        other.read.contains("this message is not theirs"),
        "{}",
        other.read
    );

    // `ask`: the call waits for a yes.
    let asked = comment_as(&binary, OWNER, "ask").await;
    assert_eq!(asked.task.status.state, TaskState::InputRequired);
    assert!(asked.comments.is_empty());

    // `read`: the tool is neither offered nor callable.
    let read = comment_as(&binary, OWNER, "read").await;
    assert!(read.comments.is_empty());
    assert_eq!(read.offered.len(), 8, "{:?}", read.offered);
    assert!(!read.offered.iter().any(|t| t.contains("comment")));
}
