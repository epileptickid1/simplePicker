# simplePicker

A terminal picker for the sessions of Claude Code, Codex, agy, Kimi Code, GitHub Copilot CLI, OpenCode, Cursor CLI, Qwen Code, Cline, Goose, Kilo Code, Crush, Kiro CLI, pi, Oh My Pi, Grok Build, Factory Droid, Mistral Vibe and Hermes: find a chat in any project, see what it is doing, press `Enter` to go on with it. Go back to the list or to another chat at any time, the agent goes on working.

- Searches titles, projects and your own messages, even if you typed in the wrong keyboard layout. In Mistral Vibe it finds only the first message, in Grok Build only the summaries and in the old text logs of Cursor only the titles.
- Shows live statuses for Claude Code, Codex, agy, Kimi Code, GitHub Copilot CLI and OpenCode (OpenCode and older versions of Kimi Code tell it only while they are busy). The other agents have no circles yet, so simplePicker does not know whether their chats are open in another window or still working.
- Keeps the list up to date by itself while chats go on in other windows.
- Keeps any number of chats open at once and switches between them with one key.
- Starts a new chat with any installed agent in any folder.
- Deletes chats you no longer need: their files go to the Recycle Bin, or to the Trash on Linux and macOS. A chat that is open is not deleted, and neither are those kept in a single shared database (OpenCode, Cline, Goose, Kilo, Crush, Kiro v2, Hermes).
- Has fifteen TrueColor themes, five of them with a quiet picture behind the list. Falls back cleanly to basic colors on `TERM=linux` and monochrome on `NO_COLOR=1` or `TERM=dumb`.
- [Updates itself](#updates).
- Never changes the settings of the agents, and their data only when you delete a chat.

## Install

Needs Windows 10 or 11 (x86-64), Linux (x86-64 or ARM64; uses AVX2 when available, with an SSE2 fallback on older x86-64 CPUs), or macOS (Apple Silicon or Intel), and the agents themselves in `PATH`. It is one file, and that file needs nothing else.

Windows, in PowerShell:

```powershell
irm https://github.com/epileptickid1/simplePicker/releases/latest/download/install.ps1 | iex
```

Linux and macOS:

```
curl -fsSL https://github.com/epileptickid1/simplePicker/releases/latest/download/install.sh | sh
```

The version for macOS and the agents without circles are new and have only passed automatic tests. If something is wrong there, please open an issue.

This needs no administrator rights. It downloads the program, compares its checksum and puts it into `~/.local/bin`, on Windows it also adds this folder to your `PATH`. Then run `spick` in any folder. You can also download `spick.exe` or `spick` from the [releases](https://github.com/epileptickid1/simplePicker/releases) and put it wherever you like.

With [Rust](https://rustup.rs) you can build it yourself: `cargo install --path . --locked`. On Windows close simplePicker before you do that again: a program that runs is not replaced there, and chats that are [finishing their work](#open-chats) use it too.

## Updates

simplePicker looks for a new version when it starts and while it is open, at most every 6 hours. It downloads the new one in the background, compares its checksum, starts it once to see that it runs here, and only then puts it in the place of the old file. Open windows and chats go on with the old version, and the list tells which one starts next time. If anything goes wrong, the old version stays.

Only GitHub is asked, for the list of files of the last release and for the file of your system. Nothing is told about you or your chats. The programs `curl` or, on Linux, `wget` do it.

- `spick update` updates at once, `spick --version` shows which version you have.
- `spick update off` ends the automatic updates, `spick update on` brings them back.

You have to be allowed to write into the folder of the program. A version that you have built yourself stays until there is a newer one.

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
| `Ctrl+T` | next theme: dark, nord, tokyo night, rose pine, amber, bordeaux, lime, cloud, forest, space. The last five come first without a picture and then with one |
| `Esc` | cancel, clear the search, then quit |
| `Ctrl+C` | quit |

The keys with `Alt` are found by their place on the keyboard, so they work in any layout. `` Alt+` `` is the key to the left of `1`.

On Linux the desktop and the terminal decide which keys reach simplePicker. KDE and niri use `` Alt+` `` themselves to switch between the windows of a program, so press `F12` there or take this shortcut away in their settings: in niri put your own `binds` without `Alt+grave` into `recent-windows`. niri leaves the key alone only in layouts where it types another ASCII character, like `'` in the Ukrainian one. Kitty and Alacritty send all of them. Konsole, GNOME Terminal and Ghostty keep `Alt` with digits for their own tabs as soon as there is more than one, you can change that in their settings. GNOME Terminal and `tmux` do not tell `Shift+Enter` from `Enter`, so there `Alt+Enter` starts a new chat, and they do not send `Ctrl` with digits.

## Open chats

A chat has the whole screen. In a chat all keys belong to the agent, except for those with `Alt` above and `F12`.

Each open chat gets the first free number and keeps it until its agent ends. The number is in front of its circle in the list. After the tenth chat there is a `+` instead, and only the list leads to it. Some terminals, like Windows Terminal, keep `Ctrl+0` for themselves, so to get the number `0` let the chat that has it change places with another one.

A chat that is hidden and idle for 30 minutes is closed and its number is free again, `Enter` on the session goes on with it. It stays open while its agent works or waits for you, while a command still runs in the background, while something is planned (`/loop` in Claude Code), and while there is a message in it that you have not sent.

When you close simplePicker, chats that are working finish that in the background and are closed then, the others are closed at once. A chat that waits for your answer is closed too. The agents without circles do not tell whether they are working: their chats are closed when nothing has changed on their screen for about 10 seconds, even if the agent is only thinking. Nothing that is saved is lost: you can resume all of them later.

Each open chat needs about 8 MB on top of the memory of its agent, on Linux 4 MB, and no processor time while it is silent.

## Files

`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `KIMI_CODE_HOME`, `COPILOT_HOME`, `XDG_DATA_HOME`, `OPENCODE_DB`, `QWEN_RUNTIME_DIR`, `QWEN_HOME`, `CLINE_DB_DATA_DIR`, `CLINE_DATA_DIR`, `CLINE_DIR`, `GOOSE_PATH_ROOT`, `KILO_DB`, `CRUSH_GLOBAL_DATA`, `KIRO_HOME`, `PI_CODING_AGENT_SESSION_DIR`, `PI_CODING_AGENT_DIR`, `GROK_HOME`, `FACTORY_HOME_OVERRIDE`, `VIBE_SESSION_LOGGING__SAVE_DIR`, `VIBE_HOME`, `HERMES_HOME`, `NO_COLOR` and `COLORTERM` are respected. simplePicker itself keeps a few files. Your settings are in `%APPDATA%\simplePicker`, on Linux and macOS in `~/.config/simplePicker`:

- `theme`, the name of the theme;
- `update`, only if you have turned off the automatic updates.

The others are in `%LOCALAPPDATA%\simplePicker`, on Linux in `~/.cache/simplePicker`, and can be deleted at any time:

- `claude`, for which version of Claude Code it can read the statuses from files. After an update it asks `claude agents` until both say the same while a session works;
- `update`, when GitHub was asked and what was the newest version then;
- `consoles`, only on Windows: a copy of `OpenConsole.exe` from your Windows Terminal, about 1 MB. Chats run in it, and Windows lets only Windows Terminal start the original.

## Development

```
cargo test
cargo bench --bench kernels
```

A new version: change its number in `Cargo.toml`, run `cargo build`, commit, and push a tag with the same number, for example `v2.1.0`. GitHub tests it on both systems, and only if everything is right it becomes a release, which everybody then gets.

The hot loops over raw bytes are written in `asm!` and tested against plain Rust.
