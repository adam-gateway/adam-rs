//! GitHub for a `chat` agent: a person's own GitHub App, used through the GitHub MCP server beside the process, by the
//! callers the deployment names and for nobody else.
//!
//! With `GITHUB_APP_ID` set, the agent gets a server `github` of its own. The server process holds no credential: each call
//! carries an installation token this process mints with the App's key ([`GitHubReadBearer`]). `GITHUB_ACCESS` says which
//! tools there are, and `GITHUB_ONLY_FOR` whose messages may use them: the authenticated A2A caller, never a name in a text.

use std::path::Path;
use std::sync::Arc;

use adam::AgentDef;
use adam::mcp::{CallBearer, McpPolicy};
use adam_a2a_runtime::conversation_subject;
use adam_coder::config::{parse_github_api_url, parse_github_mcp_url};
use adam_coder::github_mcp::SERVER_NAME;
use adam_coder::{GitHubAppConfig, GitHubReadBearer, app_tokens};
use adam_llm_agent::ToolError;
use async_trait::async_trait;
use secrecy::SecretString;
use serde_json::{Map, Value, json};
use url::Url;

use crate::error::AgentError;

/// The variable that says what the agent may do on GitHub.
pub const ACCESS_ENV: &str = "GITHUB_ACCESS";

/// The variable that names whose messages may use GitHub.
pub const ONLY_FOR_ENV: &str = "GITHUB_ONLY_FOR";

/// `GITHUB_ONLY_FOR=*`: every caller the A2A server lets in.
const EVERYBODY: &str = "*";

/// The host the App's tokens are for.
const HOST: &str = "github.com";

/// The tools of every access: few, because each one's schema takes room in the model's context.
const READS: [&str; 8] = [
    "search_repositories",
    "get_file_contents",
    "search_code",
    "list_commits",
    "list_issues",
    "issue_read",
    "list_pull_requests",
    "pull_request_read",
];

/// The tools `ask` and `write` add. None merges, deletes or changes a setting of a repository.
const WRITES: [&str; 7] = [
    "issue_write",
    "add_issue_comment",
    "create_branch",
    "create_or_update_file",
    "push_files",
    "create_pull_request",
    "update_pull_request",
];

/// What the agent may do on GitHub (`GITHUB_ACCESS`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GitHubAccess {
    /// `read`, the default: it changes nothing.
    #[default]
    Read,
    /// `ask`: each change waits for the person's yes, as a tool of `APPROVAL_TOOLS` does.
    Ask,
    /// `write`: it changes things without asking.
    Write,
}

impl GitHubAccess {
    fn tools(self) -> Vec<&'static str> {
        let writes: &[&str] = match self {
            Self::Read => &[],
            Self::Ask | Self::Write => &WRITES,
        };
        READS.iter().chain(writes).copied().collect()
    }

    /// The names, as the model calls them, of the tools that wait for the person's yes.
    pub fn asks_about(self) -> Vec<String> {
        match self {
            Self::Ask => WRITES
                .iter()
                .map(|tool| format!("{SERVER_NAME}__{tool}"))
                .collect(),
            Self::Read | Self::Write => Vec::new(),
        }
    }
}

/// GitHub as the environment gives it to a `chat` agent.
#[derive(Clone)]
pub struct GitHubTools {
    /// The App (`GITHUB_APP_*`).
    pub app: GitHubAppConfig,
    /// `GITHUB_API_URL`: where the App's tokens are minted.
    pub api_url: Url,
    /// `GITHUB_MCP_URL`: where the GitHub MCP server listens.
    pub mcp_url: Url,
    /// `GITHUB_ACCESS`.
    pub access: GitHubAccess,
    /// `GITHUB_ONLY_FOR`: the caller's subject, or `*`.
    pub only_for: String,
}

impl std::fmt::Debug for GitHubTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubTools")
            .field("app_id", &self.app.app_id)
            .field("installations", &self.app.installations)
            .field("access", &self.access)
            .field("everybody", &(self.only_for == EVERYBODY))
            .finish_non_exhaustive()
    }
}

impl GitHubTools {
    /// Read the variables. `None` with no problem added: no App is set, so the agent has no GitHub. `GITHUB_ONLY_FOR`
    /// without an App is a problem, because it would look as if it did something (`GITHUB_ACCESS` has a default, so it is always set).
    pub fn parse(
        get: &impl Fn(&str) -> Option<String>,
        problems: &mut Vec<String>,
    ) -> Option<Self> {
        let before = problems.len();
        let app = GitHubAppConfig::parse(get, problems);
        if app.is_none() && problems.len() == before {
            if get(ONLY_FOR_ENV).is_some() {
                problems.push(format!(
                    "{ONLY_FOR_ENV} is for a GitHub App: set GITHUB_APP_ID"
                ));
            }
            return None;
        }
        let access = match get(ACCESS_ENV).as_deref().map(str::trim) {
            None | Some("read") => GitHubAccess::Read,
            Some("ask") => GitHubAccess::Ask,
            Some("write") => GitHubAccess::Write,
            Some(other) => {
                problems.push(format!(
                    "{ACCESS_ENV} must be `read`, `ask` or `write`, got {other:?}"
                ));
                GitHubAccess::Read
            }
        };
        let only_for = get(ONLY_FOR_ENV).map(|raw| raw.trim().to_owned());
        if only_for.is_none() {
            problems.push(format!(
                "{ONLY_FOR_ENV} is required with a GitHub App: the subject of the caller whose messages may use it, or \
                 `{EVERYBODY}` for every caller"
            ));
        }
        let api_url = parse_github_api_url(get, problems);
        let mcp_url = parse_github_mcp_url(get, problems);
        Some(Self {
            app: app?,
            api_url: api_url?,
            mcp_url: mcp_url?,
            access,
            only_for: only_for?,
        })
    }

    /// `def` with the server `github` added to its own.
    ///
    /// # Errors
    ///
    /// [`AgentError::GitHub`]: the folder, or `ADAM_EXTRA_MCP_FILE`, has a server of that name.
    pub fn add_to(&self, def: AgentDef) -> Result<AgentDef, AgentError> {
        let text = json!({"mcpServers": {SERVER_NAME: {
            "type": "http",
            "url": self.mcp_url.as_str(),
            "instructions": false,
            "prompts": false,
            "tools": self.access.tools(),
        }}})
        .to_string();
        let file = Path::new("GITHUB_APP_ID");
        let mut diagnostics = Vec::new();
        let config = adam::agent_fs::parse_mcp(file, &text, &mut diagnostics).unwrap_or_default();
        def.with_extra_mcp(config, file)
            .map_err(|e| AgentError::GitHub(Box::new(e)))
    }

    /// `policy` with the App's tokens bound to that server.
    ///
    /// # Errors
    ///
    /// [`AgentError::GitHubApp`] when the client that mints the tokens cannot be built.
    pub fn bind(&self, policy: McpPolicy) -> Result<McpPolicy, AgentError> {
        let tokens = app_tokens(&self.app, self.api_url.as_str()).map_err(AgentError::GitHubApp)?;
        let auth = adam_coder::GitHubAuth::App(self.app.clone());
        let bearer = OnlyFor {
            bearer: GitHubReadBearer::new(Arc::new(tokens), HOST, auth.finds_installations()),
            subject: self.only_for.clone(),
        };
        Ok(policy.bearer_per_call(SERVER_NAME, self.mcp_url.as_str(), Arc::new(bearer)))
    }

    /// The App's key, for the redactor.
    pub(crate) fn secrets(&self) -> Vec<String> {
        adam_coder::GitHubAuth::App(self.app.clone()).secrets()
    }
}

/// A bearer for the messages of one caller. Everybody else's call is answered before a token is made.
struct OnlyFor<B> {
    bearer: B,
    subject: String,
}

#[async_trait]
impl<B: CallBearer> CallBearer for OnlyFor<B> {
    async fn for_listing(&self) -> Result<SecretString, ToolError> {
        self.bearer.for_listing().await
    }

    /// A call that names no conversation is nobody's, so only `*` serves it.
    async fn for_call(
        &self,
        tool: &str,
        arguments: &Map<String, Value>,
    ) -> Result<SecretString, ToolError> {
        self.for_call_in(None, tool, arguments).await
    }

    async fn for_call_in(
        &self,
        conversation: Option<&str>,
        tool: &str,
        arguments: &Map<String, Value>,
    ) -> Result<SecretString, ToolError> {
        let allowed = self.subject == EVERYBODY
            || conversation.and_then(conversation_subject).as_deref() == Some(&self.subject);
        if !allowed {
            return Err(ToolError::Permanent(
                "GitHub belongs to the person who made this agent, and this message is not theirs. Say so, and go on \
                 without GitHub"
                    .to_owned(),
            ));
        }
        self.bearer.for_call(tool, arguments).await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use adam_code_host_github::testing::TestAppKey;
    use secrecy::ExposeSecret as _;

    use super::*;

    fn vars() -> HashMap<&'static str, String> {
        HashMap::from([
            ("GITHUB_APP_ID", "42".to_owned()),
            ("GITHUB_APP_OWNERS", "acme".to_owned()),
            ("GITHUB_APP_PRIVATE_KEY", TestAppKey::generate().pkcs8_pem),
            (ONLY_FOR_ENV, "person-a".to_owned()),
        ])
    }

    fn read(vars: &HashMap<&'static str, String>) -> (Option<GitHubTools>, Vec<String>) {
        let mut problems = Vec::new();
        let tools = GitHubTools::parse(&|name: &str| vars.get(name).cloned(), &mut problems);
        (tools, problems)
    }

    #[test]
    fn no_app_is_no_github_and_naming_a_person_without_one_is_a_problem() {
        // The default of `GITHUB_ACCESS` is always there.
        for set in [
            HashMap::new(),
            HashMap::from([(ACCESS_ENV, "read".to_owned())]),
        ] {
            let (tools, problems) = read(&set);
            assert!(tools.is_none() && problems.is_empty(), "{problems:?}");
        }
        let (tools, problems) = read(&HashMap::from([(ONLY_FOR_ENV, "a".to_owned())]));
        assert!(tools.is_none());
        assert!(problems[0].starts_with(ONLY_FOR_ENV), "{problems:?}");
    }

    #[test]
    fn an_app_reads_unless_the_deployment_says_more_and_names_whose_it_is() {
        let mut set = vars();
        let (tools, problems) = read(&set);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(tools.unwrap().access, GitHubAccess::Read);
        for (word, access) in [("ask", GitHubAccess::Ask), ("write", GitHubAccess::Write)] {
            set.insert(ACCESS_ENV, word.to_owned());
            assert_eq!(read(&set).0.unwrap().access, access);
        }
        set.insert(ACCESS_ENV, "all".to_owned());
        assert!(read(&set).1[0].starts_with(ACCESS_ENV));
        let mut set = vars();
        set.remove(ONLY_FOR_ENV);
        let (tools, problems) = read(&set);
        assert!(tools.is_none() && problems[0].starts_with(ONLY_FOR_ENV));
    }

    #[test]
    fn read_has_no_changing_tool_and_ask_holds_every_one_back() {
        assert_eq!(GitHubAccess::Read.tools(), READS);
        for tool in READS {
            assert!(adam_coder::github_mcp::READ_TOOLS.contains(&tool), "{tool}");
        }
        for tool in WRITES {
            assert!(
                !adam_coder::github_mcp::READ_TOOLS.contains(&tool),
                "{tool}"
            );
        }
        assert_eq!(GitHubAccess::Ask.tools(), GitHubAccess::Write.tools());
        assert_eq!(GitHubAccess::Ask.asks_about().len(), WRITES.len());
        assert!(GitHubAccess::Write.asks_about().is_empty());
    }

    struct Token;

    #[async_trait]
    impl CallBearer for Token {
        async fn for_listing(&self) -> Result<SecretString, ToolError> {
            Ok("listing".to_owned().into())
        }

        async fn for_call(
            &self,
            _: &str,
            _: &Map<String, Value>,
        ) -> Result<SecretString, ToolError> {
            Ok("token".to_owned().into())
        }
    }

    #[tokio::test]
    async fn only_the_named_callers_conversations_get_a_token() {
        let ask = |subject: &str, conversation: Option<&'static str>| {
            let bearer = OnlyFor {
                bearer: Token,
                subject: subject.to_owned(),
            };
            async move {
                bearer
                    .for_call_in(conversation, "issue_read", &Map::new())
                    .await
                    .ok()
                    .map(|t| t.expose_secret().to_owned())
            }
        };
        let token = Some("token".to_owned());
        assert_eq!(ask("person-a", Some("person-a:chat")).await, token);
        // A subject with the separator in it is compared as the caller's, not as the text before it.
        assert_eq!(ask("a:b", Some("a%3Ab:chat")).await, token);
        assert_eq!(ask("a", Some("a%3Ab:chat")).await, None);
        // Somebody else, their chat named like the person, and a call of no conversation.
        assert_eq!(ask("person-a", Some("person-b:chat")).await, None);
        assert_eq!(ask("person-a", Some("person-b:person-a:chat")).await, None);
        assert_eq!(ask("person-a", None).await, None);
        assert_eq!(ask(EVERYBODY, None).await, token);
    }
}
