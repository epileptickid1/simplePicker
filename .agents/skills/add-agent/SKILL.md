---
name: add-agent
description: How to teach simplePicker another coding agent (CLI, harness), and how to check that the statuses of the known ones still tell the truth. It has a bench that leads a real agent through all its states with a made-up model, without accounts and real chats. Use it when another agent is to be supported, for example Cursor CLI, Qwen Code, Amp or Crush, when an agent got an update, when a circle, a reason, a title or a folder is wrong or missing for some agent, and before any change in src/status.rs or src/sources/.
---

# Agents in simplePicker

An agent is supported when its chats are in the list with the right title, folder and time, `Enter` goes on with them, and the circle tells the truth. All of it is read from what the agent writes anyway, and no program is started to ask.

The bench in `bench/` (Windows or Linux, Node 24 or newer) starts the real agent with a home folder of its own and a model on this computer that does what it is told. So everything in that folder is made up and may be read and printed, unlike the real chats.

## Check the known agents

After an update of an agent, or if a circle looks wrong:

```
cargo build --release
cd .claude/skills/add-agent/bench
npm ci --ignore-scripts
node bench.mjs kimi ../../../../target/release/spick.exe
```

On Linux the program is `target/release/spick`, and before the first run `npm rebuild node-pty` is needed too, with `make`, `g++` and `python3`.

It takes about a minute, and several agents can run at the same time. Each state is one line, and `hidden and back` is a chat in simplePicker itself: nothing may be missing on its screen after a visit to the list. `BAD` means that simplePicker is wrong there. The report named at the end shows for each state the screen, the agent's own list, and which files and fields have changed. If simplePicker misreads something, go on with step 3 below.

Some lines are `ok` with a reason: these are limits, noted in `known` in `bench.mjs`. An update may lift them, so look in the report for a new file or field that tells more. That is worth telling the owner.

## Add an agent

### 1. Is it possible?

Four questions: where are the sessions, how is one resumed by its ID, where are its title and folder, what tells what it is doing now. The documentation and `--help` answer a part of them. Without the first two stop and tell the owner.

### 2. Put it on the bench

Add it to `AGENTS` in `bench.mjs`. The fields are described there, the others are examples. Two things are needed: what moves its home folder, and what changes the address of its model. `model.mjs` speaks the APIs of Anthropic, OpenAI (chat completions and responses) and Gemini.

Run it without `spick.exe` first. If it stops, the end of the report shows the screen. Usually it is a question at the first start, so find the setting that answers it, or a tool with another name, see `RUN` and `ASK` in `model.mjs`. Then the report answers the questions of step 1: look at what changes from state to state.

Some agents get their model only from their own servers. Then ask the owner to lead a chat made for this through the same states, while `node bench.mjs watch <folder>` prints what changes, without texts.

### 3. Choose what tells the status

Take the first one that is enough:

1. A small file or a row in a database with the status in it: Claude Code, Copilot, agy.
2. A lock or a file with the number of a process says that it is open, the end of the log says what it is doing: Kimi Code. The log also has the reason why it needs you. If such a file is in the folder of each session, find something cheap that tells whether any window is open at all, like the pipes in `runs_kimi` on Windows. Linux reads so many files quickly enough.
3. A server that the agent runs anyway: Codex. Find out first what a connection changes there.
4. A command of the agent, and only to check the files. See `Claude` in `src/status.rs`: a new version is asked until the command and the files say the same, after that only the files are read.

A command that tells statuses is also the best judge of what the files mean. Put made-up files with every combination of their fields into the folder of the bench, run it once, and see what it lists.

What went wrong before:

- A killed window leaves its files as they were. A status counts only while its process runs, and numbers of processes are used again: `is_running(process, since)`.
- "Not known" is an answer. For a value never seen or a file that cannot be read there is no circle, never a guess.
- Right after the start a field may be missing. A file may be locked or half written for a moment.
- Subagents ask you too, and have logs or rows of their own.
- One session can be open in two windows: the more urgent one counts.
- An error or `Esc` ends the work too, and may be written in another way than an answer.
- SQLite leaves `-wal` and `-shm` next to a database, even if it only reads. `sources::database` does not.
- Logs get long. Only the end is read: `sources::end`.
- Next to the sessions there may be files with keys. Never read or print them.
- Subagents, archived and empty sessions, and one-time runs like `-p` do not belong in the list.

### 4. Write it

Begin with a file in `src/sources/` and `Agent` in `src/session.rs`. The compiler then finds the name, the arguments of `resume`, `load`, `files` and `answer`. It does not find these:

- `Roots` with the variable that moves the folder, and `roots` for tests, in `src/sources/mod.rs`
- `is_waiting` there: the agent goes on by itself later, although it says that it is ready
- `Memory` in `src/sources/memory.rs`
- `AGENTS` in `src/status.rs` and in `src/tui.rs`
- `agents` in `src/theme.rs`: a color in each theme, otherwise the list crashes
- `matches!` in `src/hold.rs`, if it only tells about sessions it is busy with (`Report::partial`)

What the systems do in different ways, for example processes, locks and local connections, is in `src/windows/` and `src/linux/` under the same names.

### 5. Check it

- Take files from the bench for `tests/fixtures/home/`: short, with other IDs and paths. The common tests in `src/sources/mod.rs` then try power cuts, wiped files, broken records and deleting on it. Add a message of the agent to those that need one.
- A test in `src/status.rs` for each state, also for a process that does not run any more.
- The bench with `spick.exe`: every line is `ok`, or its limit is in `known` with a reason. The same on Linux: agents keep some files elsewhere there, and lock them in another way.
- The real chats: compare only the number of sessions with the number of files.
- `node cost.mjs <old spick.exe> <new spick.exe>`, only on Windows, prints the start time, the idle load, the memory and the size of both builds. Tell the numbers.

### 6. Write it down

In `README.md`: the names at the top, the limits, the variables. In `PLAN.md`, if it is there: what is read, which version was checked and when, what is not possible.

At the end delete `node_modules` in `bench/` and `%TEMP%\spick-bench`. Whatever the bench has started ends together with it.
