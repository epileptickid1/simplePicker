# simplePicker

A terminal picker for the sessions of Claude Code, Codex, agy, Kimi Code, GitHub Copilot CLI and OpenCode: find a chat in any project, see what it is doing, press `Enter` to go on with it. When you leave the agent, you are back in the list.

- Searches titles, projects and your own messages, even if you typed in the wrong keyboard layout.
- Shows which sessions are working, ready or waiting for you. Kimi Code and OpenCode tell it only while they are busy.
- Keeps the list up to date by itself while chats go on in other windows.
- Starts a new chat with any installed agent in any folder.
- Deletes chats you no longer need: their files go to the Recycle Bin. A chat that is open is not deleted, and neither are those of OpenCode, which keeps all of them in one database.
- Has nine color themes.
- Never changes the settings of the agents, and their data only when you delete a chat.

## Install

Needs Windows 10 or 11, a x86-64 processor with AVX2, [Rust](https://rustup.rs) and the agents themselves in `PATH`.

```
cargo install --path . --locked
```

Close simplePicker before updating it this way. Then run `sPick` in any folder.

## Keys

| Key | Action |
| --- | --- |
| type | search |
| `↑` `↓`, `Ctrl+P` `Ctrl+N`, `PgUp` `PgDn` | move |
| `Enter` | resume the session |
| `Shift+Enter` | new chat: type a folder, choose the agent with `↑` `↓`, `Ctrl+Backspace` goes to the parent folder |
| `Delete` | delete the session, after a question |
| `←` `→` | filter by status |
| `Tab` | all projects or only the current folder |
| `Shift+Tab` | filter by agent |
| `Ctrl+G` | group by project |
| `Ctrl+T` | next theme: dark, gruvbox, nord, tokyo night, dracula, rose pine, everforest, matrix, amber |
| `Esc` | cancel, clear the search, then quit |
| `Ctrl+C` | quit |

`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `KIMI_CODE_HOME`, `COPILOT_HOME`, `XDG_DATA_HOME` and `OPENCODE_DB` are respected. The name of the theme is kept in `%APPDATA%\simplePicker\theme`.

## Development

```
cargo test
cargo bench --bench kernels
```

The hot loops over raw bytes are written in `asm!` and tested against plain Rust.
