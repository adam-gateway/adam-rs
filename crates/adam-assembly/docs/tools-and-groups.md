# Urgency and host tool groups

## Urgency (ADR 0098)

`BoundDef::urgency_policy` gives every agent the deployment's `MODEL_URGENCY_*` (ceiling, fallback,
retention); without it, the policy that asks nothing. An agent file's `urgency:` (`interactive`, `deferred`,
`bulk`; a subagent without one takes its parent's) applies to a run nobody waits on, such as a schedule
firing, **never to a person's turn**. A bad word is `Error::InvalidUrgency`. Tests: `tests/urgency.rs`.

## Groups the host defines

`AgentDef::tool_group(name, note, members)` groups the host's own tools like the built-in `screen`, `plan`
and `web` groups: a `searchable` root gets `load__group__<name>`, and `find_tools` finds the group by its
note. Only members the agent has count; a group with none is not made. A name another group has is
`Error::GroupName`, a tool in two groups `Error::GroupOverlap`, both at `bind`. A `lazy` or `eager` agent
offers the members in every request. Tests: `tests/host_groups.rs`.

## A group that reads when it loads

`Group::opening_with(member)` makes a load of the group call `member` once, with no arguments, and put its answer in
the load's result. A session that may not use `member` gets the load without the answer. When the call fails, the group
loads and the result says so.

The memory group uses it: `load__group__memory`, or `find_tools`, answers with the saved lessons that `si_recall` reads.
A small model took the load for the reading, and told the person that its memory was empty. Tests:
`tests/memory_group.rs`.
