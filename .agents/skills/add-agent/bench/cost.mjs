// What two builds of simplePicker cost, side by side on the real chats. The chats are only read, and
// only numbers are printed.
//   node cost.mjs <old spick.exe> <new spick.exe>
import { execFile } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import pty from "node-pty";
import xterm from "@xterm/headless";

const STARTS = 25;
const programs = process.argv.slice(2).map((file) => path.resolve(file));
if (!programs.length || !programs.every((file) => fs.existsSync(file))) {
  console.log("node cost.mjs <old spick.exe> <new spick.exe>");
  process.exit(1);
}
// What simplePicker itself writes goes to a folder that is deleted at the end.
const notes = fs.mkdtempSync(path.join(os.tmpdir(), "spick-cost-"));
process.on("exit", () => fs.rmSync(notes, { recursive: true, force: true, maxRetries: 5 }));

/** A window, and how many milliseconds later it had the list. */
function open(program) {
  const began = performance.now();
  const window = pty.spawn(program, [], { cols: 160, rows: 45, env: { ...process.env, LOCALAPPDATA: notes } });
  const screen = new xterm.Terminal({ cols: 160, rows: 45, allowProposedApi: true });
  const has = (text) => Array.from({ length: 45 }, (_, y) => screen.buffer.active.getLine(y)?.translateToString() ?? "").some((line) => text.test(line));
  const ended = new Promise((done) => window.onExit(done));
  const listed = new Promise((done, fail) => {
    window.onData((data) => {
      const after = performance.now() - began;
      screen.write(data, () => has(/All +[1-9]/) && done(after));
    });
    setTimeout(() => fail(new Error(`${program} shows no list`)), 15000).unref();
  });
  const close = () => { window.write("\x03"); return ended; };
  return { window, listed, close };
}
const middle = (all) => all.toSorted((a, b) => a - b)[Math.floor(all.length / 2)];

const starts = programs.map(() => []);
for (let i = 0; i < STARTS; i++)
  for (const [j, program] of programs.entries()) {
    const { listed, close } = open(program);
    starts[j].push(await listed);
    await close();
  }

const windows = programs.map(open);
await Promise.all(windows.map(({ listed }) => listed));
const ids = windows.map(({ window }) => window.pid).join(",");
const { stdout } = await promisify(execFile)("pwsh", ["-NoProfile", "-File", path.join(import.meta.dirname, "job.ps1"), "-Measure", ids]);
const idle = stdout.trim().split("\n").map((line) => JSON.parse(line));
await Promise.all(windows.map(({ close }) => close()));

const print = (title, values) => console.log(title.padEnd(30) + values.map((value) => String(value).padStart(14)).join(""));
print("list on the screen, ms", starts.map((all) => middle(all).toFixed(1)));
print("idle, % of a core", idle.map((one) => one.percent));
print("programs started in 30 s", idle.map((one) => one.started));
print("memory, MB", idle.map((one) => one.megabytes));
print("size, bytes", programs.map((file) => fs.statSync(file).size));
process.exit();
