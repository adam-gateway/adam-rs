# Tune a model's prompt

Use this page to change what one model is told, or to add a model. [Model prompts](../reference/model-prompts.md) describes the files.

1. Read the model maker's current guide and its own coding agent's prompt. Don't write from memory.
2. Copy the file of the model into an empty folder, and change it there. For a new model, copy the nearest one and set `models`.
3. Set `source` and `checked`.
4. Start the agent with `MODEL_PROMPTS=/path/to/the/folder`. No build is needed, and the other built-in prompts stay.
5. Run the same tasks with `MODEL_PROMPTS=off`, with the built-in prompt and with yours. Run each task at least three times, because one run says little.
6. Compare finished tasks first, then model calls, then cost.
7. Keep your words only when they win. Move the file to `crates/adam-model/prompts/`. For a new file, add it to `FILES` in `crates/adam-model/src/model_prompts.rs`.
8. Write the numbers into the pull request.

## What works

- **Short.** Every word is sent with every call.
- **What the model gets wrong,** not what every agent should do. A rule for all models belongs in the agent's `instructions.md`.
- **No tool names.** The same prompt serves a chat agent and a coder.
