# Run your own agent

Run Adam on your own server, with your own model key. Adam answers questions, runs commands, writes files and works on code. Everything it keeps stays on one volume of your server. Only the calls to your model leave it.

You need:

- a Linux server with an Intel or AMD processor and 2 GB of free memory
- Docker with Compose 2.24 or later
- a model endpoint and its key

## 1. Get the files

```sh
mkdir adam && cd adam
base=https://raw.githubusercontent.com/vymalo/another-adam-rs/main/deploy/self-host
curl -fsSO "$base/compose.yaml" && curl -fsS "$base/.env.example" -o .env && chmod 600 .env
```

## 2. Fill in `.env`

Set `MODEL_BASE_URL`, `MODEL_API_KEY` and `MODEL`. For `ADAM_TOKEN`, paste what `openssl rand -hex 32` prints. A client shows this token to be let in.

## 3. Start it and talk to it

```sh
docker compose up -d --build --wait
docker compose exec adam adam-agent chat
```

Try: "How much disk space is free? Write it to a file and send it to me." The chat prints each step and keeps the files in `files` on the volume. Copy them out with `docker compose cp adam:/work/files .`.

If the server restarts in the middle of a task, Adam goes on with it.

## Go further

- [Change what it is or can do](run-your-own-agent/make-it-yours.md): programs, GitHub, tools, or an agent of your own words.
- [Reach it, update it, remove it](run-your-own-agent/look-after-it.md), and what keeps your server safe.
- For Kubernetes, see [Deploy the coder](deploy-the-coder.md).
