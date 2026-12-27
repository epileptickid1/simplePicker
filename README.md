# simplePicker

A terminal picker for the sessions of Claude Code, Codex, agy, Kimi Code, GitHub Copilot CLI and OpenCode: find a chat in any project, see what it is doing, press `Enter` to go on with it. Go back to the list or to another chat at any time, the agent goes on working.

- Searches titles, projects and your own messages, even if you typed in the wrong keyboard layout.
- Shows which sessions are working, ready or waiting for you. OpenCode and older versions of Kimi Code tell it only while they are busy.
- Keeps the list up to date by itself while chats go on in other windows.
- Keeps any number of chats open at once and switches between them with one key.
- Starts a new chat with any installed agent in any folder.
- Deletes chats you no longer need: their files go to the Recycle Bin. A chat that is open is not deleted, and neither are those of OpenCode, which keeps all of them in one database.
- Has nine color themes.
- Never changes the settings of the agents, and their data only when you delete a chat.

## Install

Needs Windows 10 or 11, a x86-64 processor with AVX2, [Rust](https://rustup.rs) and the agents themselves in `PATH`.

```
cargo install --path . --locked
```

Close simplePicker before updating it this way: Windows does not replace a program that runs, and chats that are [finishing their work](#open-chats) use it too. Then run `sPick` in any folder.

## Keys

| Key | Action |
| --- | --- |
| type | search |
| `↑` `↓`, `Ctrl+P` `Ctrl+N`, `PgUp` `PgDn` | move |
| `Enter` | resume the session, or return to its chat if it is open here |
| `Alt+1` … `Alt+9`, `Alt+0` | go to the open chat with this number, from the list or from another chat |
| `` Alt+` `` or `F12` | from a chat to the list, from the list to the last chat |
| `Ctrl+W` | close the selected chat, its session stays |
| `Ctrl+1` … `Ctrl+9`, `Ctrl+0` | give the selected chat this number, the chat that has it gets the other one |
| `Shift+Enter` | new chat: type a folder, choose the agent with `↑` `↓`, `Ctrl+Backspace` goes to the parent folder |
| `Delete` | delete the session, after a question |
| `←` `→` | filter by status |
| `Tab` | all projects or only the current folder |
| `Shift+Tab` | filter by agent |
| `Ctrl+G` | group by project |
| `Ctrl+T` | next theme: dark, gruvbox, nord, tokyo night, dracula, rose pine, everforest, matrix, amber |
| `Esc` | cancel, clear the search, then quit |
| `Ctrl+C` | quit |

The keys with `Alt` are found by their place on the keyboard, so they work in any layout. `` Alt+` `` is the key to the left of `1`.

## Open chats

A chat has the whole screen. In a chat all keys belong to the agent, except for those with `Alt` above and `F12`.

Each open chat gets the first free number and keeps it until its agent ends. The number is in front of its circle in the list. After the tenth chat there is a `+` instead, and only the list leads to it. Windows Terminal keeps `Ctrl+0` for itself, so to get the number `0` let the chat that has it change places with another one.

A chat that is hidden and idle for 30 minutes is closed and its number is free again, `Enter` on the session goes on with it. It stays open while its agent works or waits for you, while a command still runs in the background, while something is planned (`/loop` in Claude Code), and while there is a message in it that you have not sent.

When you close simplePicker, chats that are working finish that in the background and are closed then, the others are closed at once. A chat that waits for your answer is closed too. Nothing is lost: you can resume all of them later.

Each open chat needs about 8 MB on top of the memory of its agent, and no processor time while it is silent.

## Files

`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `KIMI_CODE_HOME`, `COPILOT_HOME`, `XDG_DATA_HOME` and `OPENCODE_DB` are respected. simplePicker itself keeps three things:

- the name of the theme in `%APPDATA%\simplePicker\theme`;
- a copy of `OpenConsole.exe` from your Windows Terminal in `%LOCALAPPDATA%\simplePicker\consoles`, about 1 MB. Chats run in it, and Windows lets only Windows Terminal start the original;
- in `%LOCALAPPDATA%\simplePicker\claude`, for which version of Claude Code it can read the statuses from files. After an update it asks `claude agents` until both say the same while a session works.

## Development

```
cargo test
cargo bench --bench kernels
```

The hot loops over raw bytes are written in `asm!` and tested against plain Rust.
