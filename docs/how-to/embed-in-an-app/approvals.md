# Embed: approvals

Part of [embed adam in an application](../embed-in-an-app.md). A tool call can wait for the person's yes (ADR 0047
slice 5).

1. **Install the hook.** A `Plugin` whose `before_tool` answers `Decision::Ask(question)`, given with
   `EngineBuilder::plugin`. It runs in every agent. `Plugin::asks_about` names the tools it may ask about: several such
   calls in one reply are asked one after another, in the model's order. Without it, a call that asks beside others is
   refused and the model is told to call it alone.
2. **Render it.** The run is `RunState::AwaitingApproval` (not `Waiting`) and the stream says
   `EngineEvent::ApprovalAsked`. Both carry an `ApprovalRequest`: call id, tool, the hook's question and the call's
   arguments. A redactor (`EngineBuilder::step_io`) hides what it hides there too.
3. **Answer it.** `approve(run, call_id, Decision::Approve)` runs the call once; `Decision::Refuse(reason)` does not,
   and the model reads the words. An answer for another call, or a run that awaits none, is `Rejected`. Typed text reaches an approval
   too, but only a clear yes runs it: use buttons.

```rust
let engine = Engine::builder(store, agent, model, alias).plugin(AsksBeforeWriting).start().await?;
// on `EngineEvent::ApprovalAsked(request)`:
engine.approve(run, &request.call_id, Decision::Approve).await?;
```

![An approval, from the hook's ask to the answer](approval.svg)

The ask is recorded in the call's step: a restart or replay does not ask again, and an approved call never runs
twice. The wait has no limit here (`LlmAgentBuilder::approval_limit` sets one). A run nobody can answer (a firing, a child run) reads the ask as a refusal, except [a helper's call](#a-helpers-call) the host approves. An A2A client
answers with [`approvals/v1`](../../reference/extensions/approvals.md).

## A helper's call

A person who chose a mode that does not ask has answered already. `Plugin::approves_for_helper(&HelperAsk)` lets the host
say so for a helper, where nothing can wait for them. It gets the id of the main run, the tool and the arguments, at each
such call, so read the mode then and keep no copy. Answer `true` only for tools that mode names. The default is `false`.
The call waits for your answer, so do first what must come before a change, such as a copy to undo it with.
It never passes over a hook's `Deny`, and it is not asked for a firing of a schedule or a run another agent asked for.
