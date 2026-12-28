# What the agent is told of its folder

`EngineBuilder::local_agent(dir)` tells the agent three things about `dir` in its system prompt, after its own instructions:

- the system it runs on;
- whether the folder is a git repository (it has a `.git` of its own);
- the project's instructions: the folder's `AGENTS.md`, else its `CLAUDE.md`, up to 32 KiB. The rest is read with `read_file`.

A directory below the root may have an `AGENTS.md` or a `CLAUDE.md` too. The first read in it, or below it, shows that file in
front of its result: once a run, up to 8 KiB, for at most 16 directories.

- **The text grants nothing.** Whoever writes the project writes it. It is framed as the folder's text, each line behind its
  number, and every write and command still asks.
- **A change of the file is seen at the next model call**, as a record in the history. The request before stays a prefix of the
  one after, so the prompt cache holds.
- A link out of the folder, a file that is not text and a file over 4 MiB are not read, and the agent is told so.
- Nothing above the folder is read.

`PersonDir::briefing` is the text, `local_agent::Briefing` the `ToolSource`, and `adam_code_tools::instructions` finds and
renders the files. The coder uses the same module for a repository.
