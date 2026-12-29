# The output a command keeps

A local agent's command that prints more than 16 KiB shows its head and its tail, and names an output id. `read_output` reads
the whole by that id.

- `PersonDir` holds the outputs in memory, scrubbed. The engine gives its store to the agent as the state `WorkspaceKept`.
- `read_output` looks in a `KeptStore` when the agent has one. Without one it looks in the run's own state, where other long
  results are, then in `WorkspaceKept`.
- `PersonDir` holds at most 64 MiB over all runs (`MAX_HELD_OUTPUT_BYTES`). The oldest output goes first.
- The outputs end with the process. After a restart `read_output` answers that the id is not kept, and the agent runs the
  command again.
