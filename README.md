# simplePicker

A terminal picker for the sessions of Claude Code, Codex, agy, Kimi Code and GitHub Copilot CLI: find a chat in any project, see what it is doing, press `Enter` to go on with it. When you leave the agent, you are back in the list.

- Searches titles, projects and your own messages, even if you typed in the wrong keyboard layout.
- Shows which sessions are working, ready or waiting for you. Kimi Code tells it only while it is busy, agy never does.
- Keeps the list up to date by itself while chats go on in other windows.
- Only reads the logs of the agents and never changes their settings.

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
| `←` `→` | filter by status |
| `Tab` | all projects or only the current folder |
| `Shift+Tab` | filter by agent |
| `Ctrl+G` | group by project |
| `Esc` | cancel, clear the search, then quit |
| `Ctrl+C` | quit |

`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `KIMI_CODE_HOME` and `COPILOT_HOME` are respected.

## Development

```
cargo test
cargo bench --bench kernels
```

The hot loops over raw bytes are written in `asm!` and tested against plain Rust.
