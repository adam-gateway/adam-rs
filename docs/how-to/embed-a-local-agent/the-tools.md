# Embed a local agent: the tools

Part of [embed a local agent](../embed-a-local-agent.md).

The ten tools are the coder's `adam-code-tools` bodies: `read_file`, `read_files`, `list_files`, `find_files`,
`search_files`, `write_file`, `edit_file`, `apply_patch`, `run_command`, `read_output`. Their descriptions
are short, because every model call carries them. The coder's `repo` argument and its second command tool, `run`, are left
out: a `PersonDir` is one place, and what a command changes there always stays.

Two switches of the engine make every request smaller, for a host that pays for each one:

* `lean_requests(true)`: groups load through `find_tools` alone (needs `tools_loading: searchable`), and no tool takes
  `after_previous`. The instructions then say that a command waits for the edits before it in the same reply.
* `brief_questions(true)`: `questions` offers choices and text only. A call may still use every kind.

A third one tells the agent more: `local_agent_overview(true)` shows it
[the project](../../reference/local-agent-host-limits/project-overview.md) before its first call.

`search_files` with `context` (at most 30) shows the lines around each match, so the model reads a function without its
whole file.

The three that look around (`list_files`, `find_files`, `search_files`) read at once, with no question, and stay in the directory. `..`, an absolute path, `.git` and a link that leads out are refused, and a link is never followed. In a git repository of at most 200 files, `list_files` also names the files of the directories below. A page is bounded: a listing 200 entries, a search 20,000 files and 256 MiB read, 30 seconds.

* In a git repository, `find_files` and `search_files` skip what git ignores.
* Otherwise the directory is walked, skipping only `.git`; a walk past 200,000 files or 50,000 directories is an error
  that says to narrow `path`.
* A walk reads no ignore rules, so a folder that is no repository shows the model every file. The person picks the
  folder, and the app says so.
