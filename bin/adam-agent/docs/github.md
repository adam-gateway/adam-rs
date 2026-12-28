# GitHub for a chat agent

A `chat` agent can use the GitHub App of one person. It gets a server `github` with a short list of tools, for that person's messages and nobody else's.

| Setting | What it does |
|---|---|
| `GITHUB_APP_ID`, `GITHUB_APP_PRIVATE_KEY_PATH`, and `GITHUB_APP_OWNERS` or `GITHUB_APP_INSTALLATION_ID` | the App, as [the coder](../../../docs/reference/environment/06-the-coder.md) reads it. Unset: no GitHub |
| `GITHUB_ONLY_FOR` | whose messages may use it: the subject of the authenticated A2A caller, or `*` |
| `GITHUB_ACCESS` | `read` (default), `ask` or `write` |
| `GITHUB_MCP_URL` | where `github-mcp-server http` listens; by default beside the agent, on port 8082 |

| Access | Tools |
|---|---|
| `read` | search, files, commits, issues and pull requests, to read |
| `ask` | also open and edit issues and pull requests, comment, make a branch and commit files; each call [waits for a yes](approval-tools.md) |
| `write` | the same, without asking |

No access has a tool that merges, deletes, or changes a repository's settings.

**The key stays in this process.** The server holds no credential: each call carries an installation token that ends within the hour. The token is in no answer and no log line.

**Somebody else's message** gets an error the model reads, before a token is made. A subagent has no GitHub tools.

**With `write`, a text the agent reads can steer it**, such as an issue anybody may open. Choose `ask` or `read` where that matters, and install the App on few repositories.

The agent image carries the server. Run it as a sidecar on loopback, with `--read-only` when the access is `read`:

```sh
tini -- github-mcp-server http --toolsets context,repos,issues,pull_requests --listen-host 127.0.0.1 --port 8082
```

The image has no shell, so its startup probe is `adam-agent probe 127.0.0.1:8082`. It is 0 when something listens there and 1 when nothing does.

Back to [adam-agent](../README.md).
