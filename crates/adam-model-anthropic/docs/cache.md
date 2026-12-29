# adam-model-anthropic: cache and binding

## Cache order

The prefix is tools, system, messages. With the cache on, `cache_control` marks three of the four allowed places. They are the last tool the run **started with** (never a deferred one), the system block and the last non-thinking block of the history. A tool added later does not move it.

## Binding

A turn is bound to **model alias, wire and endpoint** (`anthropic:` plus a fingerprint of the base URL, not the path). One URL on two wires is two bindings. Its blocks, kept in `ProviderTurn::items`, go back only to the same binding. Elsewhere the request is rebuilt from neutral fields, so a switch loses the thinking and nothing else. A modified thinking block is a `400`, so they are never rebuilt.

## Thinking and what precedes it

The newest Claude models sign a thinking block for the system prompt, the tools and the messages before it. They answer `400` when one of those changed.

- **A tool added without tool search** changes the tools, so the thinking from before it is not sent. Later thinking is. With tool search the tool is deferred and nothing is left out. With a thinking budget nothing is left out either, because those models don't bind their thinking.
- **Any other change**, such as a compaction, ends in the `400`. The client then sends the request once more without any earlier thinking.
