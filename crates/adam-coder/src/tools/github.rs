//! `list_repositories { query?, page? }`: the GitHub accounts the coder acts for, and the repositories it may use there.
//!
//! Offered when the coder is a GitHub App. An App is not a user, so nothing in a run pod can say whose GitHub it is: there is no
//! `gh` and no token there (ADR 0017, D4). This tool and the words of [`GitHubSource`] say it, whatever the folder's own prompt says:
//! a person's own agent has a prompt that never mentions GitHub.
//!
//! Reading the list grants nothing: a repository still has to be named by the person before it joins the workspace.

use std::fmt::Write as _;

use adam::prelude::*;
use adam_llm_agent::{Declared, SourceCtx, ToolSource};
use adam_model::ToolSpec;
use adam_workspace::{RepoRef, WorkspaceError};
use async_trait::async_trait;
use serde_json::Value;

use super::{Outcome, ToolEnv, non_empty, workspace_error};

/// The tool's name.
pub const LIST_REPOSITORIES: &str = "list_repositories";

/// How many pages of an account are read for a `query`: 1,000 repositories.
const QUERY_PAGES: u32 = 10;

/// List the GitHub accounts you act for and the repositories you may use there, private ones
/// included. Call it when the person speaks of their GitHub, of `gh`, or of a repository without
/// its owner, instead of asking which account they connected. A repository that is missing was not
/// chosen for you on GitHub: say so. Listing one gives you no right to change it: the person names
/// the repository they mean.
#[tool(label = "List the repositories", icon = "git")]
pub async fn list_repositories(
    env: State<ToolEnv>,
    /// Only repositories with this text in their name
    query: Option<String>,
    /// The page to read, from 1; the result says when there is a next one. Not used with `query`
    page: Option<u32>,
) -> Outcome {
    let accounts = env
        .workspaces
        .acts_for()
        .await
        .map_err(|e| workspace_error(&e))?
        .unwrap_or_default();
    if accounts.is_empty() {
        return Ok(ToolOutput::error(
            "The GitHub App is installed on no account, so there is no repository. Tell the person: \
             they install it on GitHub, for the repositories you may use.",
        ));
    }
    let query = query.and_then(|q| non_empty(&q).map(str::to_lowercase));
    let first = if query.is_some() {
        1
    } else {
        page.unwrap_or(1).max(1)
    };
    let last = if query.is_some() { QUERY_PAGES } else { first };
    let mut text = String::new();
    for account in &accounts {
        let _ = writeln!(text, "{account}:");
        let at = RepoRef::new(
            format!("https://{}/{account}/-", env.settings.default_repo_host),
            "main",
        );
        let mut shown = 0_usize;
        let mut more = false;
        for page in first..=last {
            let read = match env.code_host.list_repositories(&at, page).await {
                Ok(read) => read,
                // One account that cannot be read hides no other: "not installed" is an answer.
                Err(WorkspaceError::Auth(why) | WorkspaceError::Invalid(why)) => {
                    let _ = writeln!(text, "  {why}");
                    shown += 1;
                    break;
                }
                Err(e) => return Err(workspace_error(&e)),
            };
            more = read.more;
            for repo in &read.repositories {
                if query
                    .as_ref()
                    .is_some_and(|q| !repo.full_name.to_lowercase().contains(q))
                {
                    continue;
                }
                shown += 1;
                let _ = writeln!(
                    text,
                    "  {}{}{}",
                    repo.full_name,
                    if repo.private { ", private" } else { "" },
                    if repo.archived {
                        ", archived (read only)"
                    } else {
                        ""
                    },
                );
            }
            if !more {
                break;
            }
        }
        if shown == 0 {
            let _ = writeln!(text, "  none");
        }
        if more {
            let _ = match &query {
                Some(_) => writeln!(text, "  [more repositories than were searched]"),
                None => writeln!(text, "  [more: page {}]", first.saturating_add(1)),
            };
        }
    }
    Ok(ToolOutput::text(text.trim_end()))
}

/// What every prompt says about the person's GitHub, the folder's own prompt or not: the accounts, and that a command needs no login.
/// It offers no tool. The words are the deployment's, the same on every turn.
#[derive(Debug)]
pub struct GitHubSource {
    words: String,
}

impl GitHubSource {
    /// The words for `accounts`; an empty list (the App acts wherever it is installed) sends the model to [`LIST_REPOSITORIES`].
    pub fn new(accounts: &[String]) -> Self {
        let whose = if accounts.is_empty() {
            format!("`{LIST_REPOSITORIES}` says for which accounts.")
        } else {
            let names: Vec<_> = accounts.iter().map(|a| format!("`{a}`")).collect();
            format!("You act for {}.", names.join(", "))
        };
        Self {
            words: format!(
                "## GitHub\n\nGitHub is connected, through a GitHub App. {whose} Do not ask which account \
                 it is. `{LIST_REPOSITORIES}` lists the repositories you may use. Commands have no `gh`, \
                 no token and no login, on purpose: do not look for one, do not ask for one, and never \
                 run `git push` yourself. Your own tools carry the access: `prepare_workspace` checks a \
                 repository out, `commit_and_push` pushes, `publish_scratch` puts a scratch project into a \
                 repository, `open_pull_request` opens the pull request, and the `github__` tools read."
            ),
        }
    }
}

#[async_trait]
impl ToolSource for GitHubSource {
    async fn specs(&self, _ctx: &SourceCtx) -> Vec<ToolSpec> {
        Vec::new()
    }

    fn declared(&self) -> Declared {
        Declared::All(Vec::new())
    }

    async fn instructions(&self, _ctx: &SourceCtx) -> Option<String> {
        Some(self.words.clone())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_name_the_accounts_or_say_where_to_read_them() {
        let named = GitHubSource::new(&["octocat".to_owned()]).words;
        assert!(named.contains("You act for `octocat`."), "{named}");
        assert!(named.contains("Do not ask which account"), "{named}");
        let any = GitHubSource::new(&[]).words;
        assert!(!any.contains("You act for"), "{any}");
        assert!(
            any.contains("`list_repositories` says for which accounts."),
            "{any}"
        );
    }
}
