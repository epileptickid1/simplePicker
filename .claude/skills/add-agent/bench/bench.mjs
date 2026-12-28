// Leads one agent through all its states, with a home folder of its own and a made-up model.
//   node bench.mjs <agent> [path of spick.exe]
// Prints a line for each state: what simplePicker says and whether that is right. The report in the
// file has more: the screen, the agent's own list, what has changed in its files and databases.
// Real chats and accounts are not touched, and nothing is let out to the Internet.
//   node bench.mjs watch <folder>
// For an agent whose model cannot be replaced: somebody leads it by hand, and this prints what changes
// in its real folder, without any texts.
import { execFile, spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import pty from "node-pty";
import xterm from "@xterm/headless";
import { start } from "./model.mjs";

const isWindows = process.platform === "win32";
// A console of Windows tells keys in its own way.
const F12 = isWindows ? "\x1b[123;88;0;1;0;1_\x1b[123;88;0;0;0;1_" : "\x1b[24~";
const [name, spick] = process.argv.slice(2);
const isReal = name === "watch";
// A short path: Codex listens on a socket whose path has at most 107 bytes.
const HOME = path.join(os.tmpdir(), "spick-bench", name ?? "");
const WORK = path.join(HOME, "work");
const UUID = "([0-9a-f]{8}-[0-9a-f-]{27})";

const nap = (ms) => new Promise((done) => setTimeout(done, ms));
async function until(isTrue, limit) {
  const end = Date.now() + limit;
  while (!isTrue() && Date.now() < end) await nap(50);
  return isTrue();
}
function put(file, content) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, typeof content === "string" ? content : JSON.stringify(content));
}

/** What simplePicker should say in each state. */
const STATES = {
  "started": "not listed",
  "answered": "ready",
  "works": "working",
  "ready again": "ready",
  "had an error": "ready",
  "asks for permission": "needs you",
  "asks a question": "needs you",
  "closed": "inactive",
  "opened again": "ready",
  "killed at work": "inactive",
};

/** How to start each agent here. The names are those of the programs.
 *    data       the folder to look at
 *    env, args  what leads it to this home folder and to the made-up model
 *    session    where the ID of a session stands in the path of a file or in its list
 *    resume     the arguments that open a session again
 *    quit       what closes the window
 *    list       its own list of sessions, if there is one
 *    known      states where simplePicker says something else, and why that is all right */
const AGENTS = {
  claude(url) {
    const data = path.join(HOME, ".claude"), key = "sk-ant-api03-made-up-key-for-a-local-test-only-0000";
    const project = { hasTrustDialogAccepted: true, hasCompletedProjectOnboarding: true };
    put(path.join(data, ".claude.json"), { hasCompletedOnboarding: true, theme: "dark", numStartups: 20, customApiKeyResponses: { approved: [key.slice(-20)], rejected: [] }, projects: { [WORK.replaceAll("\\", "/")]: project } });
    return {
      data,
      args: ["--permission-mode", "default"],
      env: { CLAUDE_CONFIG_DIR: data, ANTHROPIC_API_KEY: key, ANTHROPIC_BASE_URL: url, DISABLE_AUTOUPDATER: "1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" },
      session: `projects.*${UUID}\\.jsonl$`,
      resume: (id) => ["--resume", id],
      quit: "/exit",
      list: ["agents", "--json"],
    };
  },
  codex(url) {
    const data = path.join(HOME, "c");
    const trust = [...new Set([WORK, WORK.toLowerCase()])].map((dir) => `[projects.'${dir}']\ntrust_level = "trusted"\n`).join("");
    put(path.join(data, "config.toml"), `model = "made-up"\nmodel_provider = "fake"\ncheck_for_update_on_startup = false\napproval_policy = "on-request"\nsandbox_mode = "read-only"\n[model_providers.fake]\nname = "fake"\nbase_url = "${url}/v1"\nwire_api = "responses"\nrequires_openai_auth = false\nenv_key = "FAKE_KEY"\n[analytics]\nenabled = false\n[tui]\nscreen_reader_detection_done = true\n${trust}`);
    return {
      data,
      env: { CODEX_HOME: data, FAKE_KEY: "made-up" },
      session: `rollout-.*?${UUID}\\.jsonl$`,
      resume: (id) => ["resume", id],
      quit: "/quit",
      known: {
        "asks a question": ["ready", "it has such a tool in plan mode only"],
        "closed": ["ready", "its server keeps a session for a minute"],
        "killed at work": ["working", "its server goes on without the window"],
      },
    };
  },
  agy(url) {
    const data = path.join(HOME, ".gemini", "antigravity-cli"), first = path.join("cache", "onboarding.json");
    put(path.join(data, "settings.json"), { modelProvider: "gemini", trustedWorkspaces: [WORK] });
    // It says that you have seen the terms of agy. Without it the first start stops there.
    const yours = path.join(os.homedir(), ".gemini", "antigravity-cli", first);
    if (fs.existsSync(yours)) put(path.join(data, first), fs.readFileSync(yours, "utf8"));
    return {
      data,
      args: ["--no-server"],
      env: { GEMINI_API_KEY: "made-up", GOOGLE_GEMINI_BASE_URL: url },
      session: `brain.${UUID}`,
      resume: (id) => ["--conversation", id],
      quit: "\x03\x03",
    };
  },
  kimi(url) {
    const data = path.join(HOME, "kimi");
    put(path.join(data, "config.toml"), `default_model = "fake/m"\ntelemetry = false\n[providers.fake]\ntype = "openai"\nbase_url = "${url}/v1"\napi_key = "x"\n[models."fake/m"]\nprovider = "fake"\nmodel = "m"\nmax_context_size = 100000\ncapabilities = ["tool_use"]\n`);
    return {
      data,
      env: { KIMI_CODE_HOME: data, KIMI_DISABLE_TELEMETRY: "1", KIMI_CODE_NO_AUTO_UPDATE: "1" },
      session: `(session_${UUID.slice(1)}`,
      resume: (id) => ["--session", id],
      quit: "/exit",
      list: ["session", "list", "--all", "--json"],
    };
  },
  copilot(url) {
    const data = path.join(HOME, "copilot");
    return {
      data,
      args: ["--no-auto-update"],
      env: { COPILOT_HOME: data, COPILOT_OFFLINE: "true", COPILOT_AUTO_UPDATE: "false", COPILOT_PROVIDER_BASE_URL: `${url}/v1`, COPILOT_PROVIDER_API_KEY: "x", COPILOT_MODEL: "m" },
      session: `session-state.${UUID}.*events\\.jsonl$`,
      resume: (id) => [`--resume=${id}`],
      quit: "/exit",
      list: ["sessions", "list", "--json"],
    };
  },
  opencode(url) {
    const model = { name: "Fake", tool_call: true, limit: { context: 100000, output: 8000 } };
    put(path.join(HOME, ".config", "opencode", "opencode.json"), { model: "fake/fake", small_model: "fake/fake", autoupdate: false, share: "disabled", permission: { bash: "ask" }, provider: { fake: { npm: "@ai-sdk/openai-compatible", name: "Fake", options: { baseURL: `${url}/v1`, apiKey: "none" }, models: { fake: model } } } });
    const idle = ["no status", "it does not note a window that is only open"];
    return {
      data: path.join(HOME, ".local", "share", "opencode"),
      env: { XDG_DATA_HOME: path.join(HOME, ".local", "share"), XDG_CONFIG_HOME: path.join(HOME, ".config"), XDG_CACHE_HOME: path.join(HOME, ".cache"), XDG_STATE_HOME: path.join(HOME, ".state") },
      session: "(ses_[0-9A-Za-z]+)",
      resume: (id) => ["--session", id],
      quit: "/exit",
      list: ["session", "list", "--format", "json"],
      known: { "answered": idle, "ready again": idle, "had an error": idle, "closed": idle, "opened again": idle, "killed at work": idle },
    };
  },
};

/** The environment without anything that leads to the real accounts, and with no way out. */
function environment(url) {
  const own = /^(claude|codex|anthropic|openai|xdg_|gemini|google|kimi|moonshot|copilot|opencode|gh_|github|ai_agent|node_|wt_|term_program|vscode)/i;
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !own.test(key)));
  // Some agents set up the terminals and editors that they find.
  for (const [key, dir] of [["USERPROFILE", ""], ["HOME", ""], ["APPDATA", "AppData/Roaming"], ["LOCALAPPDATA", "AppData/Local"], ["TEMP", "Temp"], ["TMP", "Temp"]]) {
    env[key] = path.join(HOME, dir);
    fs.mkdirSync(env[key], { recursive: true });
  }
  return { ...env, HOMEDRIVE: HOME.slice(0, 2), HOMEPATH: HOME.slice(2), HTTP_PROXY: url, HTTPS_PROXY: url, ALL_PROXY: url, NO_PROXY: "127.0.0.1,localhost" };
}

/** A program is a file or, on Windows, a script for `cmd`. */
function command(program, args) {
  const file = !isWindows && process.env.PATH.split(":").map((dir) => path.join(dir, program)).find((file) => fs.existsSync(file));
  if (file) return [file, args];
  const found = spawnSync("where.exe", [program], { encoding: "utf8" }).stdout.split(/\r?\n/).find((file) => /\.(exe|cmd|bat)$/i.test(file));
  if (!found) throw new Error(`${program} is not installed`);
  return /\.exe$/i.test(found) ? [found, args] : ["C:\\Windows\\System32\\cmd.exe", ["/d", "/c", found, ...args]];
}

/** A program in a console that nobody sees, and what is on its screen. */
class Window {
  constructor([file, args], env, model) {
    this.model = model;
    this.screen = new xterm.Terminal({ cols: 116, rows: 32, allowProposedApi: true });
    this.program = pty.spawn(file, args, { cols: 116, rows: 32, cwd: WORK, env });
    this.program.onData((data) => { this.changed = Date.now(); this.screen.write(data); });
    this.screen.onData((data) => this.key(data));
    this.program.onExit(({ exitCode }) => (this.ended = exitCode));
  }
  lines() {
    const { active } = this.screen.buffer;
    const lines = Array.from({ length: 32 }, (_, y) => active.getLine(active.viewportY + y)?.translateToString(true).trim() ?? "");
    return lines.filter((line) => /[\p{L}\d]/u.test(line));
  }
  key(keys) { if (this.ended === undefined) this.program.write(keys); }
  /** Until the model has answered and nothing has been drawn for a while. */
  async rest(quiet = 800, limit = 20000) {
    const begin = Date.now();
    await until(() => !this.model.busy && this.lines().length && Date.now() - Math.max(this.changed, begin) > quiet, limit);
  }
  /** Until it can be typed in. Each question at the start gets its first answer. */
  async open() {
    await this.rest(1500);
    for (let i = 0; i < 4 && /do you trust|trust (this|the) |press enter/i.test(this.lines().join("\n")); i++) { this.key("\r"); await this.rest(1500); }
  }
  /** Types a message and waits until the model has it. While an agent starts, it may miss the Enter. */
  async say(text) {
    const { turns } = this.model;
    for (const letter of text) { this.key(letter); await nap(8); }
    await nap(350);
    for (let i = 0; i < 10 && this.model.turns === turns; i++) { this.key("\r"); await until(() => this.model.turns > turns, 2500); }
    if (this.model.turns === turns) throw new Error(`the model has not got "${text}"`);
  }
  /** Esc and a letter right after it would be Alt and this letter. */
  async cancel() { this.key("\x1b"); await this.rest(900, 5000); }
  async close(quit) {
    for (const letter of quit) { this.key(letter); await nap(30); }
    await nap(350);
    this.key("\r");
    await until(() => this.ended !== undefined, 8000);
  }
}

const SKIPPED = /(^|[\\/])(node_modules|packages|pkg|plugins|builtin|skills|\.git|\.?tmp|\.sandbox|bin)[\\/]|-(wal|shm|journal)$/i;
const SECRET = /token|secret|passw|csrf|credential|api_?key|auth/i;
const PRIVATE = /title|name|prompt|text|message|content|summary|preview|input|output|display|path|cwd|dir|folder|url|root|branch/i;

/** The first rows of each table as JSON. A copy is read: SQLite leaves files next to what it opens. */
function rows(file) {
  const copy = path.join(os.tmpdir(), `spick-bench-${process.pid}.db`);
  let db;
  try {
    for (const end of ["", "-wal"]) if (fs.existsSync(file + end)) fs.copyFileSync(file + end, copy + end);
    db = new DatabaseSync(copy);
    const names = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND sql NOT LIKE '%VIRTUAL%'").all().map((table) => table.name);
    const read = (table) => { const all = db.prepare(`SELECT * FROM "${table}" LIMIT 40`); all.setReadBigInts(true); return [table, all.all()]; };
    const tables = Object.fromEntries(names.filter((table) => !/^sqlite_|log|migration/i.test(table)).map(read));
    return JSON.stringify(tables, (_, value) => (typeof value === "bigint" ? Number(value) : value instanceof Uint8Array ? `${value.length} bytes` : value));
  } catch { return ""; } finally {
    db?.close();
    for (const end of ["", "-wal", "-shm"]) fs.rmSync(copy + end, { force: true });
  }
}

/** Everything in a folder. If a part of it has gone meanwhile, it is read again. */
function entries(folder) {
  try { return fs.readdirSync(folder, { recursive: true, withFileTypes: true }); } catch (error) {
    if (error.code !== "ENOENT" || !fs.existsSync(folder)) throw error;
    return entries(folder);
  }
}
/** All files with what is in them, as far as that says something. */
function look(folder, before) {
  const files = new Map();
  for (const entry of entries(folder)) {
    const file = path.join(entry.parentPath, entry.name), short = path.relative(folder, file);
    if (!entry.isFile() || SKIPPED.test(short)) continue;
    const about = { text: "" };
    try {
      const { size, mtimeMs } = fs.statSync(file), wal = fs.statSync(`${file}-wal`, { throwIfNoEntry: false });
      about.size = size;
      about.version = `${size} ${mtimeMs} ${wal?.size} ${wal?.mtimeMs}`;
      if (before?.get(short)?.version === about.version) about.text = before.get(short).text;
      else if (/\.key$/i.test(file) || SECRET.test(entry.name)) about.text = "hidden";
      else if (size < 3e5 || (wal && size < 2e7)) { const bytes = fs.readFileSync(file); about.text = bytes.subarray(0, 15).toString() === "SQLite format 3" ? rows(file) : bytes.toString(); }
    } catch (error) {
      if (error.code === "ENOENT") continue;
      about.version = "locked";
    }
    files.set(short, about);
  }
  return files;
}

const parse = (text) => { try { return JSON.parse(text); } catch { return undefined; } };
/** `a.b.c` and the value for everything in JSON. */
function leaves(value, at = "") {
  if (value && typeof value === "object") return Object.entries(value).flatMap(([key, inner]) => leaves(inner, at ? `${at}.${key}` : key));
  // In a real folder only words that may be a state are shown.
  const isHidden = SECRET.test(at) || (isReal && typeof value === "string" && (PRIVATE.test(at) || !/^[\w-]{1,40}$/.test(value)));
  return [[at, isHidden ? "hidden" : (JSON.stringify(value) ?? "").slice(0, 60)]];
}
const told = (all) => all.map(([key, value]) => `${key}=${value}`).join(", ");
/** IDs are cut, and long random texts too: they may be secrets. */
const cut = (line) => line.replace(/([0-9a-f]{8})-[0-9a-f]{4}-[0-9a-f-]{22}/g, "$1…").replace(/[A-Za-z0-9+=_-]{36,}/g, (long) => `${long.slice(0, 8)}…`);

/** The differences, a line for each file. */
function changes(before, after) {
  const lines = [];
  for (const [file, { size, version, text }] of after) {
    const old = before.get(file);
    if (old?.version === version) continue;
    let what = size < 200 && !isReal ? JSON.stringify(text) : `${size} bytes`;
    if (version === "locked") what = "LOCKED";
    else if (/\.jsonl$/.test(file)) {
      const added = text.slice(old && text.startsWith(old.text) ? old.text.length : 0).split("\n").map(parse).filter(Boolean);
      what = `rows: ${added.map((row) => row.type ?? row.kind ?? Object.keys(row).join("+")).slice(-12).join(" > ")}`;
    } else if (typeof parse(text) === "object") {
      const now = leaves(parse(text)), known = new Map(leaves(parse(old?.text ?? "null"))), keys = new Set(now.map(([key]) => key));
      const gone = [...known.keys()].filter((key) => key && !keys.has(key));
      what = told(now.filter(([key, value]) => known.get(key) !== value).slice(0, 30)) + (gone.length ? ` | gone: ${gone.slice(0, 6).join(", ")}` : "");
    }
    lines.push(`${old ? "~" : "+"} ${file}  ${what}`);
  }
  for (const file of before.keys()) if (!after.has(file)) lines.push(`- ${file}`);
  return lines.map((line) => cut(line).slice(0, 700));
}

/** What simplePicker says. There is one session only. */
function shown(picker) {
  const text = picker.lines().join("\n");
  const [all, ...counts] = text.match(/All (\d+) +Needs you (\d+) +Working (\d+) +Ready (\d+) +Inactive (\d+)/)?.slice(1).map(Number) ?? [];
  if (!all) return all === 0 ? "not listed" : "no list";
  return ["needs you", "working", "ready", "inactive"].filter((_, i) => counts[i]).join(" + ") || "no status";
}

/** A chat in simplePicker itself: what is seen when you come back to it from the list. On Linux the
 *  agent has to draw everything again when the size of its window changes, on Windows its console does
 *  that. Returns what is wrong. */
async function visit(picker) {
  const leave = async () => { picker.key(F12); await until(() => shown(picker) !== "no list", 5000); await nap(700); };
  const enter = async () => { picker.key("\r"); await until(() => shown(picker) === "no list", 5000); await picker.rest(1500); return picker.lines(); };
  // Alt+Enter prepares a new chat, Enter starts it.
  picker.key("\x1b\r");
  await nap(500);
  await enter();
  await picker.open();
  await picker.say("made-up hello"); await picker.rest(1500);
  const before = picker.lines();
  await leave();
  const after = await enter();
  if (!after.some((line) => line.includes("A short answer."))) return { before, after, wrong: "the answer is not seen after a visit to the list" };
  await picker.say("made-up slow 3");
  await leave(); await nap(4000);
  const later = await enter();
  if (!later.some((line) => line.includes("word5"))) return { before, after: later, wrong: "what came while the chat was hidden is not seen" };
  return { before, after };
}

async function watch(folder) {
  for (let files = look(folder); ; await nap(1000)) {
    const now = look(folder, files), lines = changes(files, now);
    if (lines.length) console.log([new Date().toTimeString().slice(0, 8), ...lines].join("\n  "));
    files = now;
  }
}

/** Whatever an agent leaves behind, for example a server, ends together with this program. */
async function guard() {
  const guard = spawn("pwsh", ["-NoProfile", "-File", path.join(import.meta.dirname, "job.ps1"), "-Guard", String(process.pid)], { stdio: ["ignore", "pipe", "inherit"] });
  await new Promise((done, fail) => { guard.stdout.once("data", done); guard.once("exit", () => fail(new Error("no job"))); });
}
/** The same on Linux: this program starts again in a room where nobody else is. */
function startInRoom() {
  const room = ["--user", "--map-current-user", "--pid", "--fork", "--kill-child", "--mount-proc"];
  const me = [process.execPath, ...process.argv.slice(1)];
  // The first process there has to notice when others end.
  const { status, error } = spawnSync("unshare", [...room, "sh", "-c", '"$@" & wait $!', "sh", ...me], { stdio: "inherit", env: { ...process.env, SPICK_BENCH: "1" } });
  if (error) throw error;
  process.exit(status ?? 1);
}

async function main() {
  if (isReal && spick) return watch(path.resolve(spick));
  if (!AGENTS[name]) return console.log(`node bench.mjs <${Object.keys(AGENTS).join("|")}> [path of spick.exe]\nnode bench.mjs watch <folder>`);
  if (spick && !fs.existsSync(spick)) return console.log(`there is no ${spick}`);
  if (!isWindows && !process.env.SPICK_BENCH) startInRoom();
  fs.rmSync(HOME, { recursive: true, force: true });
  fs.mkdirSync(WORK, { recursive: true });
  if (isWindows) await guard();

  const model = await start(WORK), agent = AGENTS[name](model.url), env = { ...environment(model.url), ...agent.env };
  fs.mkdirSync(agent.data, { recursive: true });
  const run = (args) => new Promise((done) => execFile(...command(name, args), { env, cwd: WORK, timeout: 15000, windowsHide: true }, (_, out, error) => done((out || error).trim())));
  const open = async (more = []) => { const window = new Window(command(name, [...(agent.args ?? []), ...more]), env, model); await window.open(); return window; };
  const text = [], version = (await run(["--version"])).split("\n")[0];
  const picker = spick && new Window([path.resolve(spick), []], env, model);
  let window = await open(), files = new Map(), id;

  const report = async (state) => {
    const [want, why] = agent.known?.[state] ?? [STATES[state]];
    let line = state;
    if (picker) {
      // It looks every two seconds. What it says already may be about the state before.
      if (shown(picker) === want) await nap(2300);
      await until(() => shown(picker) === want, 7000);
      const says = shown(picker), reason = picker.lines().join("\n").match(/reason\s+(.+?)\s*(│|\n|$)/)?.[1];
      line = `${says === want ? "ok  " : "BAD "} ${state.padEnd(20)} ${says}${reason ? ` (${reason})` : ""}${says === want ? "" : `, but should be ${want}`}${why ? `: ${why}` : ""}`;
      if (says !== want) process.exitCode = 1;
    }
    console.log(line);
    const now = look(agent.data, files), print = (title, lines) => lines.forEach((line, i) => text.push(cut(`${(i ? "" : title).padEnd(9)}| ${line}`)));
    text.push("", `== ${line}`);
    if (picker && shown(picker) === "no list") print("spick", picker.ended === undefined ? picker.lines() : [`ended with ${picker.ended}`, ...picker.lines()]);
    print("screen", window.ended === undefined ? window.lines().slice(-8) : [`ended with ${window.ended}`]);
    const list = agent.list ? await run(agent.list) : "";
    if (list) print("its list", [(parse(list) ? told(leaves(parse(list))) || "nothing" : list).slice(0, 700)]);
    print("files", changes(files, now).slice(0, 40));
    files = now;
    id ??= [...now.keys(), list].map((text) => text.match(new RegExp(agent.session, "i"))?.[1]).find(Boolean);
  };

  console.log(`${name} ${version}`);
  try {
    await report("started");
    await window.say("made-up hello"); await window.rest();
    await report("answered");
    await window.say("made-up slow 8");
    await report("works");
    await window.rest();
    await report("ready again");
    await window.say("made-up fail"); await window.rest();
    await report("had an error");
    await window.say("made-up run"); await window.rest();
    await report("asks for permission");
    await window.cancel();
    await window.say("made-up ask"); await window.rest();
    await report("asks a question");
    await window.cancel();
    await window.close(agent.quit);
    await report("closed");
    if (!id) throw new Error("no file has the ID of the session in its path");
    window = await open(agent.resume(id));
    await report("opened again");
    await window.say("made-up slow 30");
    if (isWindows) spawnSync("taskkill.exe", ["/F", "/T", "/PID", String(window.program.pid)]);
    else process.kill(-window.program.pid, "SIGKILL");
    await until(() => window.ended !== undefined, 5000);
    await report("killed at work");
    if (picker) {
      const { before, after, wrong } = await visit(picker);
      const lost = before.filter((line) => !after.includes(line));
      console.log(`${wrong ? "BAD " : "ok  "} ${"hidden and back".padEnd(20)} ${wrong ?? `${lost.length} of ${before.length} lines differ`}`);
      if (wrong) process.exitCode = 1;
      text.push("", "== a chat in simplePicker, before and after a visit to the list", ...before, "--", ...after);
    }
  } catch (error) {
    process.exitCode = 1;
    console.log(`stopped: ${error.message}`);
    text.push("", `== stopped: ${error.message}`, ...window.lines(), "-- spick", ...(picker?.lines() ?? []));
  }
  const file = `${HOME}.txt`;
  put(file, [`${name} ${version}`, ...text, "", "requests", ...new Set(model.log)].join("\n"));
  console.log(`report: ${file}`);
}
await main().catch((error) => { process.exitCode = 1; console.log(error.message); });
process.exit();
