# Make your agent yours

Part of [Run your own agent](../run-your-own-agent.md). Run each command in the folder with your `compose.yaml`.

## Add programs

Adam's commands can use what is in the container. List Debian packages in `.env`, then run `docker compose up -d --build --wait`:

```sh
ADAM_PACKAGES="ca-certificates curl jq python3 ripgrep unzip postgresql-client"
```

The list replaces the default one.

## Give it a GitHub account

With a GitHub token Adam pushes branches and opens pull requests. Make a fine-grained token for only the repositories Adam may change, and set it as `GITHUB_TOKEN` in `.env`. Then:

```sh
curl -fsSO https://raw.githubusercontent.com/vymalo/another-adam-rs/main/deploy/self-host/compose.github.yaml
echo COMPOSE_FILE=compose.yaml:compose.github.yaml >> .env
docker compose up -d --build --wait
```

## Serve an agent of your own words

An agent can be a folder with one file. This one replaces Adam, and runs no commands:

```sh
mkdir -p agent && cat > agent/instructions.md <<'END'
---
name: cook
description: A cook who plans simple dinners.
---
You are Marta, a friendly cook. Suggest a simple dinner in one or two sentences.
END
curl -fsSO https://raw.githubusercontent.com/vymalo/another-adam-rs/main/deploy/self-host/compose.folder.yaml
echo COMPOSE_FILE=compose.yaml:compose.folder.yaml >> .env
docker compose up -d --build --wait
```

After you edit the folder, run `docker compose restart`. [Write an agent](../write-an-agent.md) shows how to add tools, skills and helpers.
