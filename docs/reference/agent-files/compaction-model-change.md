# A conversation that changes its model

A conversation goes on with the model that the newest message picks. This page lists what happens to its history.

| The next model | What happens |
|---|---|
| holds the whole history | it reads everything again, with nothing summed up |
| is too small for the history | the previous model sums up the older turns first, and the next one goes on from that summary |
| is too small, and the previous model fails, is locked, is not served any more or is on another gateway | the next model sums up the turns itself, in up to 12 parts that each fit |
| is too small for the newest message alone | the run fails before any call, and the error says how much the model reads |

The size of a model is its `contextWindow`, from the [model profiles](../environment.md). With no known size, the
provider's refusal starts the summary.

* **The person decides first.** With `MODEL_SWITCH_CONFIRM=on` nothing is summed up before the yes, and the question says
  that it will be. After a no, the history is as it was.
* **Long tool results** of earlier turns are shortened when the newest turn alone is over what the next model holds.
* **A person's own model** never makes a model of the platform write the summary, nor the reverse.
* **Going back** to a larger model does not bring the summed up turns back to the model.

A summary is a model call, counted under the model that wrote it. The `compaction:` [key](compaction-key.md) and the
[prompt](compaction.md) apply to it. The setting is in [the model gateway](../environment/02-the-model-gateway-02.md).
