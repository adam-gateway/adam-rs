# The `compaction:` key

When a long history is summarised, and what the summary must keep (ADR 0119). It stands in the front matter of
`instructions.md`, or of a subagent's own file.

```yaml
compaction:
  when: early
  keep: Every invoice number and its amount.
```

`compaction: early` alone is the short form.

| `when` | The history is summarised |
|---|---|
| `early` | at half the usual history: cheaper calls, and exact words go sooner. At least 20,000 tokens |
| `normal` | at the usual budget: `limits.max_history_tokens` or the model's window, the smaller. The default |
| `late` | at twice `max_history_tokens`, within the model's known window. With no known window, as `normal` |

`keep` is plain text of at most 2,000 characters, asked before the summary prompt; that prompt, built in or
[your own](compaction.md), stays. Braces in it are no placeholders.

- Another word or an unknown option is an error: the agent does not start.
- `general` summarises as its root does. Another subagent needs its own key; a remote one ignores it.
- A message can say otherwise for its conversation: [`compaction/v1`](../extensions/person-and-model.md).
- The coder takes the key from a person's additions (`ADAM_AGENT_ADDITIONS_DIR`) too.
