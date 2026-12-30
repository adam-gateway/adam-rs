# What the agent is told of its project

`EngineBuilder::local_agent_overview(true)` adds a picture of the folder to the system prompt, after the
[project's instructions](project-instructions.md). It is off by default. It says:

- the git branch, and what is not committed: at most 20 files by name;
- the languages, by their number of files: at most 6;
- the files a build starts from, such as `Cargo.toml`: at most 12. For `package.json`, `justfile` and `Makefile` it names the scripts
  or targets;
- the files: all of them up to 60, else the folders of the first two levels with their number of files.

The rules:

- **One picture for each conversation.** The start of a request then never moves, and the prompt cache holds. The words say that the
  project may have changed since. A restart of the host takes a new one.
- **Ignored files are not named.** The list is git's own. Where the commands are confined, this git is too.
- A folder that is no repository is walked, and every file counts. A folder with more than 200,000 files has no picture.
- git has 3 seconds to say what is not committed. Past them the picture leaves it out.
- A name is cut at 80 characters and cannot begin a line. The text grants nothing.

**The names reach the model before the person asked about a file.** Turn it on for a project's folder, not for a person's documents.

`adam_code_tools::overview` makes the text, `PersonDir::overview` scrubs it, and `local_agent::Overview` is the `ToolSource`.
