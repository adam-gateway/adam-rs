# Look after your agent

Part of [Run your own agent](../run-your-own-agent.md).

## What keeps your server safe

Adam runs commands without asking you first. The container is the fence:

- Its commands run without root and see only the container and its volume, not your server's files.
- They can reach the network, so also other services your server can reach.
- They run beside Adam, so treat the model key and a GitHub token as readable by them. Use a key with a spending limit.
- Never mount the Docker socket or your home folder into it.

## Reach it from another machine

The port answers only on the server itself. The simplest way in is SSH:

```sh
ssh -t you@your-server 'cd adam && docker compose exec adam adam-agent chat'
```

To let programs in, put a reverse proxy with TLS in front of port 8080, and set `PUBLIC_URL` in `.env` to its address. Adam speaks [A2A 1.0](../../reference/a2a-server/bindings.md), and each call needs `Authorization: Bearer` with your `ADAM_TOKEN`. From another machine with `adam-agent` installed:

```sh
ADAM_AGENT_TOKEN=... adam-agent chat --url https://adam.example.com
```

## Update, stop and remove

| To | Run |
|---|---|
| update | download `compose.yaml` again, then `docker compose up -d --build --wait` |
| read the log | `docker compose logs -f adam` |
| stop, and keep everything | `docker compose down` |
| back up | `docker compose stop`, copy the volume `adam_work`, `docker compose start` |
| delete it with all its conversations and files | `docker compose down -v` |

Adam deletes a finished run after 90 days, and a conversation's files after 30 quiet days if their work is on a remote.
