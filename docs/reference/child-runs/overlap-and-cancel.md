# Overlap and cancel

- **Starts of one turn overlap.** `subagent_start` with `wait: false` (and no `session.wait: true` in the subagent's file)
  declares that it reads the workspace (`files`, `commands`) and nothing else. So two in one turn run together. They count
  against `SESSION_MAX_WORKING` and `SESSION_MAX_OPEN` one at a time. Every other session tool runs alone, in
  the model's order.
- **A model is not offered `wait`.** A subagent works in the background and its report comes to the run by itself, before its
  next model call or, when it has nothing else to do, at the end of its turn. `session.wait: true` in a subagent's file
  still makes a start wait, and a call that names `wait` is still read.
- **Starts that wait overlap too.** Neighbouring starts that wait start together, at most
  `SESSION_MAX_WORKING` of them, and the run then waits for each in call order. Nothing else of the turn runs before all are
  answered, because a later call may read what a subagent wrote. `after_previous: true` keeps the order. A tool that wraps
  another forwards `Tool::waits_together`, or its starts run one after the other.
- **A cancel reaches a remote task a tool of your own started.** When a run parked on `AwaitRemote` is cancelled, the agent calls `Tool::cancel_remote(task)` of the tool that returned it. The call is made once, best effort, on its own task, with no retry and a 10-second limit. The default does nothing, so a tool that starts remote tasks implements it. A remote **session** is stopped by
  its own run, which sends `CancelTask`.
