# The coder (4)

| Variable | Meaning | Default |
|---|---|---|
| `MIRROR_IDLE_TTL` | days a mirror may go unused before the janitor removes it (never one with a worktree on it, a lock held or an unpushed `agent/*` commit); `0` is off ([mirrors](https://github.com/vymalo/another-adam-rs/blob/main/.agents/docs/reference/person-mirrors.md#the-sweep-of-idle-mirrors)) | `0` |
| `WORKSPACE_IDLE_DAYS` | days after a conversation's last task that its files stay for the next one ([kept files](../coder-agent/kept-files.md)); `0`: a checkout goes once its work is pushed; `never`: only erasing the conversation removes them | `0` |
| `WORKSPACE_IDLE_REMOVES` | what goes after those days: `pushed`, only a workspace whose work is all on a remote; `all`, also work that was never pushed | `pushed` |
| `WORKSPACE_MIN_FREE_PERCENT` | while less of the disk is free, kept files go early, the longest quiet conversation first, never unpushed work, and not with `never`; 0 to 90, `0` is off | `10` |
| `SCRATCH_IDLE_DAYS` | the idle time of a conversation: days after its last task before the janitor removes its images. A scratch project is never removed, it holds unpushed work (thread-long scratch) | `7` |
| `MAX_CHECK_CYCLES` | failed `run_checks` in a repository before the agent must stop | `3` |
| `SCRATCH_CHECK_CYCLES` | the same for a scratch project, counted apart | `5` |
