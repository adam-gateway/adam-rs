# Environment variables: the coder

One part of the [environment variables](../environment.md) reference.

## The coder (`ADAM_PROFILE=coder`)

The settings below belong to the `coder` profile of `adam-agent`. Set under the default profile, `chat`, any of them is exit 78, naming the variable (`GIT_AUTHOR_NAME` and `GIT_AUTHOR_EMAIL` apart, which other programs read too). The `GITHUB_APP_*` variables, `GITHUB_API_URL` and `GITHUB_MCP_URL` belong to both: under `chat` they give the agent [GitHub tools](../../../bin/adam-agent/docs/github.md).

| Variable | Meaning | Default |
|---|---|---|
| `GITHUB_AUTH` | `none`: no GitHub account. The coder works in scratch projects, opens no repository as its own and has no `github` tools; a command can still clone a public repository. With a token or an App set: exit 78 | unset: an account is required |
| `GITHUB_TOKEN` | push and pull request token, sent only to `ALLOWED_REPO_HOSTS`. Unset in App mode | one of this or the App's |
| `GITHUB_APP_ID` | App mode: the App's id (the JWT's `iss`) | required in App mode |
| `GITHUB_APP_INSTALLATION_ID` | **pins** the App to one installation | this or `GITHUB_APP_OWNERS`, exactly one |
| `GITHUB_APP_OWNERS` | no pin: the accounts the App may act for (comma or space list, or `*`); the installation of each owner is found with the JWT. The prompt names these accounts, and `list_repositories` lists what may be used there. Public repositories of anybody else are read with the first account's token | as above |
| `GITHUB_APP_PRIVATE_KEY_PATH`, `GITHUB_APP_PRIVATE_KEY` | the App's PEM key, a file or inline; exactly one; parsed at startup | one required in App mode |
