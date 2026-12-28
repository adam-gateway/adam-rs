# Self-host Adam with Docker Compose

The guide is [Run your own agent](../../docs/how-to/run-your-own-agent.md).

| File | What it is |
|---|---|
| `compose.yaml` | Adam alone: one container, one volume. It builds a thin layer over the slim image with the programs in `ADAM_PACKAGES` |
| `.env.example` | the settings you fill in |
| `compose.github.yaml` | on top: a GitHub account for Adam, so that it opens pull requests |
| `compose.folder.yaml` | on top: an agent of your own words in place of Adam |

A release moves the version in the two files that name an image.
