# Model prompts

Models differ in what they need to be told. adam puts an agent's system prompt into a prompt written for the model of the call.

The prompts are Markdown files in [`crates/adam-model/prompts/`](../../crates/adam-model/prompts/deepseek-v4.1.md). They are compiled into every binary and library that runs agents.

| File | Models |
|---|---|
| `deepseek-v4.1.md` | `deepseek-v4.1*`, `deepseek-flash` |
| `kimi-k3.md` | `kimi-k3*` |
| `qwen3.5.md` | `qwen3.5*` |

A model that no file names reads the agent's own prompt, unchanged.

## The file

```markdown
---
models: kimi-k3*
sections: headings
checked: 2026-12-29
source: https://platform.kimi.ai/docs/guide/prompt-best-practice
---
{{instructions}}

## Working with tools

- Do it with your tools.
```

| Key | Meaning |
|---|---|
| `models` | model ids, separated by commas. A `*` at the end names a family. The longest match wins. Letter case and a maker's name before `/` don't count. |
| `sections` | `headings` (the default) keeps Markdown headings. `tags` turns each `#` and `##` section into an XML element: `## Your folder` becomes `<your_folder>`. |
| `checked` | the day somebody last read the sources |
| `source` | a page the words come from, one line each |

The body holds `{{instructions}}` exactly once. The agent's whole prompt goes there: its folder, its skills and the session's instructions. So a model prompt adds words and never removes an agent's rules.

## When it applies

- For every model call of an agent and its subagents, and for the call that summarises a history.
- By the model of the call. A run that continues on another model reads that model's prompt.
- The text for one model never changes during a run, so the provider's cache keeps working.

## Settings

| Where | How |
|---|---|
| `adam-agent`, `adam-coder` | [`MODEL_PROMPTS`](environment.md): `built-in`, `off`, or a folder |
| A Rust host | `BoundDef::model_prompts`; the built-in ones without it |
| An agent built by hand | `LlmAgentBuilder::model_prompts`; none without it |

To write or change one, see [Tune a model's prompt](../how-to/tune-a-model-prompt.md).
