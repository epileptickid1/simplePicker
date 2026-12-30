//! Asks the agents what their open sessions are doing. They are only asked: no agent is started
//! and nothing is changed.

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::session::{Agent, Status};
use crate::sources::{self, Roots, agy, copilot, kimi, opencode};
use crate::system::process::{
    Process, Stream, connect, is_from, locked, processes, runs_kimi, start, started,
};
use crate::{launch, system};

pub const AGENTS: [Agent; 6] = [
    Agent::Claude,
    Agent::Codex,
    Agent::Agy,
    Agent::Kimi,
    Agent::Copilot,
    Agent::OpenCode,
];
const EVERY: Duration = Duration::from_secs(2);
/// If Claude Code has to be started for an answer, that happens at least this often even if its
/// files stay the same: a process that was killed leaves them as they were.
const AT_LEAST_EVERY: Duration = Duration::from_secs(10);
/// An agent that has not answered by then is not waited for.
const PATIENCE: Duration = Duration::from_secs(5);
/// The name with which Codex itself checks on its server. The server puts the name of any other
/// client into its own requests to OpenAI, so with a name of its own simplePicker would change
/// how your Codex presents itself.
const CODEX_CLIENT: &str = "codex_app_server_daemon";
/// Set when a new version of Codex treats that name like any other. Codex is not asked again then.
static CODEX_CHANGED: AtomicBool = AtomicBool::new(false);

/// What an agent says about its sessions.
#[derive(Debug, Default, PartialEq)]
pub struct Report {
    /// Without an answer nothing is known about the sessions that are not listed here.
    pub answered: bool,
    /// The open sessions by ID.
    pub open: HashMap<String, Open>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Open {
    /// `None` if it is not known what the session is doing.
    pub status: Option<Status>,
    /// What a session that needs you is waiting for.
    pub reason: Option<String>,
    /// It waits for you, but no program has it open. Claude Code lists such background sessions
    /// too, for example after the computer was turned off.
    pub asleep: bool,
    /// The program that has it open, if the agent tells.
    pub process: Option<u32>,
}

impl Open {
    /// `questions` are the kinds of what the agent asks you about.
    fn new(is_working: bool, questions: &[String]) -> Self {
        let mut reasons = Vec::new();
        for kind in questions {
            let reason = match kind.as_str() {
                "approval" | "permission" | "exit_plan_mode" => "approval",
                _ => "your answer",
            };
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        }
        let status = match (is_working, reasons.is_empty()) {
            (_, false) => Status::NeedsYou,
            (true, _) => Status::Working,
            (false, _) => Status::Ready,
        };
        Self {
            status: Some(status),
            reason: (!reasons.is_empty()).then(|| reasons.join(", ")),
            ..Self::default()
        }
    }
}

impl Report {
    /// Nothing is known about the other sessions.
    fn partial(open: HashMap<String, Open>) -> Self {
        Self {
            answered: false,
            open,
        }
    }

    /// `None` if the status is not known.
    pub fn status(&self, id: &str) -> Option<Status> {
        match self.open.get(id) {
            Some(open) => open.status,
            None => self.answered.then_some(Status::Inactive),
        }
    }
}

/// Asks an agent every two seconds until the other end of `orders` is dropped, and at once after
/// each order. `tell` gets the answer and whether it was ordered.
pub fn watch(agent: Agent, roots: &Roots, orders: &Receiver<()>, tell: impl Fn(Report, bool)) {
    let claude = Claude::if_asked(agent);
    let state = || match &claude {
        Some(claude) if claude.is_costly.get() => state_files(&roots.claude),
        // Asking is as cheap as looking at files.
        _ => None,
    };
    let work = |is_ordered| {
        let report = answer(agent, roots, claude.as_ref());
        let is_answered = report.answered;
        tell(report, is_ordered);
        is_answered
    };
    repeat(EVERY, AT_LEAST_EVERY, orders, state, work);
}

/// Repeats the work until the other end of `orders` is dropped. After work that is done, as it says
/// itself, there is a longer pause for as long as the state is known and stays the same. An order
/// ends any pause, and the work is told that there was one.
fn repeat<S: PartialEq>(
    every: Duration,
    at_least_every: Duration,
    orders: &Receiver<()>,
    state: impl Fn() -> Option<S>,
    work: impl Fn(bool) -> bool,
) {
    let mut last: Option<(Instant, S)> = None;
    let mut is_ordered = false;
    loop {
        let now = Instant::now();
        // It is looked at before the work: what changes during it may be missed.
        let state = state();
        let is_same = last.as_ref().is_some_and(|(at, before)| {
            state.as_ref() == Some(before) && now.duration_since(*at) < at_least_every
        });
        if is_ordered || !is_same {
            let is_done = work(is_ordered);
            last = state.filter(|_| is_done).map(|state| (now, state));
        }
        let next = now + every;
        let pause = next.saturating_duration_since(Instant::now());
        is_ordered = match orders.recv_timeout(pause) {
            Ok(()) => true,
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => return,
        };
    }
}

/// The files from which `claude agents` answers and when they were changed. They change together
/// with the statuses, so it is not necessary to start a program every two seconds.
/// `None` if this version of Claude Code has no such files.
fn state_files(claude: &Path) -> Option<Vec<(PathBuf, SystemTime)>> {
    let files = |dir: &str| fs::read_dir(claude.join(dir));
    let sessions = files("sessions").ok()?.flatten().map(|file| file.path());
    let jobs = files("jobs").into_iter().flatten().flatten();
    let jobs = jobs.map(|job| job.path().join("state.json"));
    let changed = |file: PathBuf| {
        let time = fs::metadata(&file).ok()?.modified().ok()?;
        Some((file, time))
    };
    let mut files: Vec<_> = sessions.chain(jobs).filter_map(changed).collect();
    files.sort_unstable();
    Some(files)
}

/// Asks an agent once.
pub fn ask(agent: Agent, roots: &Roots) -> Report {
    answer(agent, roots, Claude::if_asked(agent).as_ref())
}

fn answer(agent: Agent, roots: &Roots, claude: Option<&Claude>) -> Report {
    let open = match agent {
        Agent::Claude => claude.and_then(|claude| claude.ask(&roots.claude, PATIENCE)),
        Agent::Codex => codex(&roots.codex, PATIENCE, &CODEX_CHANGED),
        Agent::Copilot => copilot(&roots.copilot),
        Agent::Agy => agy(&roots.agy),
        Agent::Kimi => return kimi(&roots.kimi, runs_kimi()),
        // It tells only about the sessions it is busy with.
        Agent::OpenCode => return Report::partial(opencode(&roots.opencode, "opencode")),
        _ => return Report::default(),
    };
    let mut report = Report {
        answered: open.is_some(),
        open: open.unwrap_or_default(),
    };
    if agent == Agent::Codex {
        for id in locked(&roots.codex.join("thread-writer-locks")) {
            report.open.entry(id).or_default();
        }
    }
    report
}

/// Claude Code as it is installed now.
///
/// `claude agents` gets its answer from files. Reading them costs next to nothing, starting
/// a program does not. But the files are internal, and any version can change what they mean.
/// So a new version is asked itself until the files have said the same while a session worked.
struct Claude {
    program: PathBuf,
    /// Another one after each update.
    version: String,
    /// The file with the last version that simplePicker understands.
    note: PathBuf,
    is_understood: Cell<bool>,
    /// The next answer will probably need a start of the program.
    is_costly: Cell<bool>,
}

impl Claude {
    /// `None` for the other agents and if it is not installed.
    fn if_asked(agent: Agent) -> Option<Self> {
        if agent != Agent::Claude {
            return None;
        }
        Self::new(launch::program(agent)?, system::cache()?.join("claude"))
    }

    fn new(program: PathBuf, note: PathBuf) -> Option<Self> {
        let about = fs::metadata(&program).ok()?;
        let changed = about.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        let version = format!("{} {}", about.len(), changed.as_millis());
        let is_understood = fs::read_to_string(&note).is_ok_and(|known| known == version);
        Some(Self {
            program,
            version,
            note,
            is_understood: Cell::new(is_understood),
            is_costly: Cell::new(!is_understood),
        })
    }

    fn ask(&self, root: &Path, patience: Duration) -> Option<HashMap<String, Open>> {
        let files = claude_files(root).map(|sessions| claude_sessions(&sessions));
        self.is_costly
            .set(files.is_none() || !self.is_understood.get());
        if !self.is_costly.get() {
            return files;
        }
        let answer = claude(&self.program, patience)?;
        let works = |open: &Open| open.process.is_some() && open.status == Some(Status::Working);
        if files.as_ref() == Some(&answer) && answer.values().any(works) {
            self.is_understood.set(true);
            self.is_costly.set(false);
            // If this fails, it is only asked once more.
            let _ = self.note.parent().map(fs::create_dir_all);
            let _ = fs::write(&self.note, &self.version);
        }
        Some(answer)
    }
}

/// The sessions as `claude agents` lists them, from its files: there is one for each running
/// process and one for each background task. `None` if something in them is unknown.
fn claude_files(root: &Path) -> Option<Vec<Value>> {
    let read = |file: PathBuf| serde_json::from_slice::<Value>(&fs::read(file).ok()?).ok();
    let tasks = fs::read_dir(root.join("jobs"));
    let tasks = tasks.into_iter().flatten().flatten().filter_map(|task| {
        let about = read(task.path().join("state.json"))?;
        Some((task.file_name(), about))
    });
    let mut tasks: Vec<_> = tasks.collect();
    let mut sessions = Vec::new();
    for file in fs::read_dir(root.join("sessions")).ok()?.flatten() {
        let name = file.file_name();
        let process = |name: &str| name.strip_suffix(".json")?.parse().ok();
        // The other files there are secrets.
        let Some(process) = name.to_str().and_then(process) else {
            continue;
        };
        let its_start = match started(process) {
            Err(e) if e.kind() != ErrorKind::PermissionDenied => continue,
            // It is not known if it runs as an administrator.
            its_start => its_start.ok(),
        };
        let mut session = read(file.path())?;
        // Another program has got the number of one that was killed.
        let noted = session["procStart"].as_str();
        let is_other = its_start
            .zip(noted)
            .is_some_and(|(start, noted)| is_from(start, noted) == Some(false));
        // A process that waits for a task, and a window whose chat has become a task.
        let has_no_session = session["spare"] == true || session["parkedJobId"].is_string();
        if is_other || has_no_session {
            continue;
        }
        // In the first moments there is no status yet.
        let is_known = matches!(session["kind"].as_str(), Some("interactive" | "bg"))
            && matches!(
                session["status"].as_str(),
                None | Some("busy" | "shell" | "waiting" | "idle")
            )
            && session["sessionId"].is_string();
        if !is_known {
            return None;
        }
        if let Some(task) = session["jobId"].as_str() {
            let Some(at) = tasks.iter().position(|(name, _)| name == task) else {
                continue;
            };
            let (_, about) = tasks.swap_remove(at);
            let Some(state) = task_state(&about) else {
                continue;
            };
            session["state"] = state.into();
        }
        sessions.push(session);
    }
    // Without a process only those are listed that wait for you.
    let tasks = tasks.iter().map(|(_, about)| about);
    let blocked = tasks.filter(|task| task["state"] == "blocked");
    sessions
        .extend(blocked.map(|task| json!({"sessionId": task["sessionId"], "state": "blocked"})));
    Some(sessions)
}

/// What a background task with a process is doing.
fn task_state(task: &Value) -> Option<&str> {
    let state = task["state"].as_str()?;
    Some(match (task["tempo"].as_str(), state) {
        (Some("active"), _) => "working",
        (_, "done" | "failed" | "stopped") => state,
        (Some("blocked"), _) => "blocked",
        _ => "working",
    })
}

fn claude(program: &Path, patience: Duration) -> Option<HashMap<String, Open>> {
    let mut command = Command::new(program);
    command
        .args(["agents", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (child, _limit) = start(&mut command, patience).ok()?;
    let output = child.wait_with_output().ok()?;
    let sessions: Value = serde_json::from_slice(&output.stdout).ok()?;
    Some(claude_sessions(sessions.as_array()?))
}

/// <https://code.claude.com/docs/en/agent-view#list-sessions-as-json>
fn claude_sessions(sessions: &[Value]) -> HashMap<String, Open> {
    let open = |session: &Value| {
        let id = session["sessionId"].as_str()?.to_owned();
        // The first is about the process, the second about the task of a background session.
        let status = match (session["status"].as_str(), session["state"].as_str()) {
            (Some("waiting"), _) => Some(Status::NeedsYou),
            // A command that runs in the background is a shell, but only in the files. And a task
            // can go on without you after a pause, for example in a loop.
            (Some("busy" | "shell"), _) | (_, Some("working")) => Some(Status::Working),
            // An answer that ends with a question makes a task blocked, but it is a whole answer.
            (Some("idle"), _) | (_, Some("blocked")) => Some(Status::Ready),
            _ => None,
        };
        let reason = session["waitingFor"].as_str().map(str::to_owned);
        let open = Open {
            status,
            reason,
            asleep: status == Some(Status::Ready) && session["pid"].is_null(),
            process: number(&session["pid"]),
        };
        let order = (
            Reverse((open.status, open.asleep)),
            session["startedAt"].as_u64(),
        );
        Some((order, id, open))
    };
    let mut sessions: Vec<_> = sessions.iter().filter_map(open).collect();
    // A session that is open in two windows is listed twice. The last one stays, the most urgent
    // or the newest.
    sessions.sort_unstable_by_key(|(order, ..)| *order);
    let sessions = sessions.into_iter();
    sessions.map(|(_, id, open)| (id, open)).collect()
}

/// All Codex windows in terminals share one server. It listens on a socket with a path instead of
/// an address, the same one to which `codex app-server proxy` connects.
fn codex(home: &Path, patience: Duration, changed: &AtomicBool) -> Option<HashMap<String, Open>> {
    if changed.load(Ordering::Relaxed) {
        return None;
    }
    let path = home
        .join("app-server-control")
        .join("app-server-control.sock");
    match connect(&path) {
        Ok(stream) => {
            let until = Instant::now() + patience;
            codex_sessions(Impatient { stream, until }, changed)
        }
        // The first window starts the server. Without it nothing is open.
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => Some(HashMap::new()),
        // For example, an older version, which has no such folder.
        Err(_) => None,
    }
}

/// The server subscribes every client to all new sessions, and it does not unload a session that
/// has subscribers, even if its window is closed. So this connects, asks and leaves.
fn codex_sessions(
    connection: impl Read + Write,
    changed: &AtomicBool,
) -> Option<HashMap<String, Open>> {
    let socket = ws::connect(connection).ok()?;
    let mut server = Server { socket, calls: 0 };
    let name = json!({"name": CODEX_CLIENT, "version": env!("CARGO_PKG_VERSION")});
    let hello = server.call("initialize", json!({"clientInfo": name}))?;
    // This is how the server presents itself to OpenAI from now on. If it does not say it or
    // refuses the name, nothing can be asked either.
    if hello["userAgent"].as_str()?.contains(CODEX_CLIENT) {
        changed.store(true, Ordering::Relaxed);
        return None;
    }
    server.send(&json!({"method": "initialized"}))?;
    let loaded = server.call("thread/loaded/list", json!({}))?;
    let mut open = HashMap::new();
    for id in loaded["data"].as_array()? {
        let id = id.as_str()?;
        let thread = json!({"threadId": id, "includeTurns": false});
        let answer = server.call("thread/read", thread)?;
        if let Some(session) = codex_session(&answer["thread"]["status"]) {
            open.insert(id.to_owned(), session);
        }
    }
    // The server does not answer to this. It does not matter if it fails: everything is known.
    let _ = server.socket.close();
    Some(open)
}

/// `None` if the session has just been closed.
fn codex_session(status: &Value) -> Option<Open> {
    let flags = status["activeFlags"].as_array().into_iter().flatten();
    let waits_for = |flag: &Value| match flag.as_str()? {
        "waitingOnApproval" => Some("approval"),
        "waitingOnUserInput" => Some("your answer"),
        _ => None,
    };
    let reasons: Vec<_> = flags.filter_map(waits_for).collect();
    let status = match status["type"].as_str() {
        Some("notLoaded") => return None,
        Some("active") if reasons.is_empty() => Some(Status::Working),
        Some("active") => Some(Status::NeedsYou),
        // An error has ended the last turn of the second one. It is also your turn there.
        Some("idle" | "systemError") => Some(Status::Ready),
        _ => None,
    };
    let reason = (!reasons.is_empty()).then(|| reasons.join(", "));
    Some(Open {
        status,
        reason,
        ..Open::default()
    })
}

/// JSON-RPC over WebSocket.
struct Server<S> {
    socket: ws::Ws<S>,
    calls: u64,
}

impl<S: Read + Write> Server<S> {
    fn send(&mut self, message: &Value) -> Option<()> {
        self.socket.send_text(&message.to_string()).ok()
    }

    /// The result of a method, null if the server refuses. `None` if the connection is lost.
    fn call(&mut self, method: &str, params: Value) -> Option<Value> {
        self.calls += 1;
        self.send(&json!({"id": self.calls, "method": method, "params": params}))?;
        loop {
            let text = self.socket.read_text().ok()?;
            let mut message: Value = serde_json::from_str(&text).ok()?;
            // News and questions of the server come in between.
            if message["id"] == self.calls && message["method"].is_null() {
                return Some(message["result"].take());
            }
        }
    }
}

/// Minimal local RFC 6455 WebSocket client for `ws://localhost/` (no TLS, no compression).
mod ws {
    use std::io::{self, ErrorKind, Read, Write};
    use std::time::{SystemTime, UNIX_EPOCH};

    const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    const MAX_HEADER_BYTES: usize = 16 * 1024;
    const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

    pub struct Ws<S> {
        stream: S,
        buf: Vec<u8>,
        pos: usize,
        rng: u64,
    }

    #[cfg(test)]
    pub enum Frame {
        Text(String),
        Close,
        Other,
    }

    pub fn connect<S: Read + Write>(stream: S) -> io::Result<Ws<S>> {
        let mut ws = Ws::new(stream);
        let key_bytes: [u8; 16] = [ws.next_u64().to_le_bytes(), ws.next_u64().to_le_bytes()]
            .concat()
            .try_into()
            .expect("16 bytes");
        let key = base64(&key_bytes);
        let request = format!(
            "GET / HTTP/1.1\r\n\
             Host: localhost\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        ws.stream.write_all(request.as_bytes())?;
        ws.stream.flush()?;
        let headers = ws.read_headers()?;
        let headers = std::str::from_utf8(&headers)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "invalid handshake UTF-8"))?;
        let mut lines = headers.split("\r\n");
        let status = lines.next().unwrap_or_default();
        let is_101 = status
            .strip_prefix("HTTP/1.1 101")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
        let (mut upgrade, mut connection, mut accept) = (false, false, None);
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            if name.eq_ignore_ascii_case("upgrade") {
                upgrade = value.eq_ignore_ascii_case("websocket");
            } else if name.eq_ignore_ascii_case("connection") {
                connection = value
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("upgrade"));
            } else if name.eq_ignore_ascii_case("sec-websocket-accept") {
                accept = Some(value);
            }
        }
        let expected = accept_key(&key);
        if !is_101 || !upgrade || !connection || accept != Some(expected.as_str()) {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "invalid websocket handshake",
            ));
        }
        Ok(ws)
    }

    impl<S: Read + Write> Ws<S> {
        fn new(stream: S) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64;
            let addr = &stream as *const S as usize as u64;
            let seed = nanos ^ u64::from(std::process::id()).rotate_left(17) ^ addr.rotate_left(31);
            Self {
                stream,
                buf: Vec::new(),
                pos: 0,
                rng: seed.max(0x9e37_79b9_7f4a_7c15),
            }
        }

        fn next_u64(&mut self) -> u64 {
            let mut x = self.rng;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.rng = x;
            x
        }

        fn mask(&mut self) -> [u8; 4] {
            self.next_u64().to_le_bytes()[..4].try_into().unwrap()
        }

        fn read_headers(&mut self) -> io::Result<Vec<u8>> {
            let mut chunk = [0_u8; 1024];
            loop {
                let unread = &self.buf[self.pos..];
                if let Some(end) = unread.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = unread[..end].to_vec();
                    self.pos += end + 4;
                    if self.pos == self.buf.len() {
                        self.buf.clear();
                        self.pos = 0;
                    }
                    return Ok(headers);
                }
                if unread.len() >= MAX_HEADER_BYTES {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        "handshake headers too large",
                    ));
                }
                match self.stream.read(&mut chunk) {
                    Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                    Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
        }

        fn read_exact_buf(&mut self, mut dst: &mut [u8]) -> io::Result<()> {
            while !dst.is_empty() {
                if self.pos < self.buf.len() {
                    let avail = self.buf.len() - self.pos;
                    let take = avail.min(dst.len());
                    dst[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
                    self.pos += take;
                    dst = &mut dst[take..];
                    if self.pos == self.buf.len() {
                        self.buf.clear();
                        self.pos = 0;
                    }
                } else {
                    self.stream.read_exact(dst)?;
                    break;
                }
            }
            Ok(())
        }

        fn write_frame(&mut self, opcode: u8, payload: &[u8], masked: bool) -> io::Result<()> {
            let mut head = Vec::with_capacity(14);
            head.push(0x80 | opcode);
            let mask_bit = if masked { 0x80 } else { 0 };
            let len = payload.len();
            if len < 126 {
                head.push(mask_bit | len as u8);
            } else if len <= u16::MAX as usize {
                head.push(mask_bit | 126);
                head.extend_from_slice(&(len as u16).to_be_bytes());
            } else {
                head.push(mask_bit | 127);
                head.extend_from_slice(&(len as u64).to_be_bytes());
            }
            if masked {
                let key = self.mask();
                head.extend_from_slice(&key);
                self.stream.write_all(&head)?;
                let mut buf = Vec::with_capacity(len.min(8192));
                for chunk in payload.chunks(8192) {
                    buf.clear();
                    buf.extend(chunk.iter().enumerate().map(|(i, &b)| b ^ key[i & 3]));
                    self.stream.write_all(&buf)?;
                }
            } else {
                self.stream.write_all(&head)?;
                self.stream.write_all(payload)?;
            }
            self.stream.flush()
        }

        pub fn send_text(&mut self, text: &str) -> io::Result<()> {
            self.write_frame(0x1, text.as_bytes(), true)
        }

        pub fn close(&mut self) -> io::Result<()> {
            self.write_frame(0x8, &[], true)
        }

        fn read_raw_frame(&mut self) -> io::Result<(bool, u8, Vec<u8>)> {
            let mut head = [0_u8; 2];
            self.read_exact_buf(&mut head)?;
            let fin = head[0] & 0x80 != 0;
            if head[0] & 0x70 != 0 {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "unexpected websocket RSV bits",
                ));
            }
            let opcode = head[0] & 0x0f;
            let masked = head[1] & 0x80 != 0;
            let len: u64 = match head[1] & 0x7f {
                n @ 0..=125 => n.into(),
                126 => {
                    let mut ext = [0_u8; 2];
                    self.read_exact_buf(&mut ext)?;
                    u16::from_be_bytes(ext).into()
                }
                _ => {
                    let mut ext = [0_u8; 8];
                    self.read_exact_buf(&mut ext)?;
                    u64::from_be_bytes(ext)
                }
            };
            if len > MAX_PAYLOAD_BYTES as u64 || (opcode >= 0x8 && (!fin || len > 125)) {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "invalid websocket frame length",
                ));
            }
            let mask = if masked {
                let mut key = [0_u8; 4];
                self.read_exact_buf(&mut key)?;
                Some(key)
            } else {
                None
            };
            let mut payload = vec![0_u8; len as usize];
            self.read_exact_buf(&mut payload)?;
            if let Some(key) = mask {
                for (i, byte) in payload.iter_mut().enumerate() {
                    *byte ^= key[i & 3];
                }
            }
            Ok((fin, opcode, payload))
        }

        fn read_message(&mut self, mask_pong: bool) -> io::Result<(u8, Vec<u8>)> {
            let mut frag: Option<(u8, Vec<u8>)> = None;
            loop {
                let (fin, opcode, payload) = self.read_raw_frame()?;
                match opcode {
                    0x8 => return Ok((0x8, payload)),
                    0x9 => self.write_frame(0xA, &payload, mask_pong)?,
                    0xA => {}
                    0x1 | 0x2 => {
                        if frag.is_some() {
                            return Err(io::Error::new(
                                ErrorKind::InvalidData,
                                "unexpected fragmented frame start",
                            ));
                        }
                        if fin {
                            return Ok((opcode, payload));
                        }
                        frag = Some((opcode, payload));
                    }
                    0x0 => {
                        let Some((_, data)) = frag.as_mut() else {
                            return Err(io::Error::new(
                                ErrorKind::InvalidData,
                                "unexpected continuation frame",
                            ));
                        };
                        if data.len() + payload.len() > MAX_PAYLOAD_BYTES {
                            return Err(io::Error::new(
                                ErrorKind::InvalidData,
                                "websocket message too large",
                            ));
                        }
                        data.extend_from_slice(&payload);
                        if fin {
                            return Ok(frag.take().unwrap());
                        }
                    }
                    _ => {
                        return Err(io::Error::new(
                            ErrorKind::InvalidData,
                            "unknown websocket opcode",
                        ));
                    }
                }
            }
        }

        pub fn read_text(&mut self) -> io::Result<String> {
            loop {
                let (opcode, data) = self.read_message(true)?;
                if opcode == 0x8 {
                    return Err(ErrorKind::UnexpectedEof.into());
                }
                if opcode == 0x1 {
                    return String::from_utf8(data).map_err(|_| {
                        io::Error::new(ErrorKind::InvalidData, "invalid websocket UTF-8")
                    });
                }
            }
        }
    }

    #[cfg(test)]
    pub struct TestServer<S>(Ws<S>);

    #[cfg(test)]
    pub fn accept<S: Read + Write>(stream: S) -> io::Result<TestServer<S>> {
        let mut ws = Ws::new(stream);
        let headers = ws.read_headers()?;
        let headers = std::str::from_utf8(&headers)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "invalid request UTF-8"))?;
        let key = headers.split("\r\n").skip(1).find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("sec-websocket-key")
                .then_some(value.trim())
        });
        let key = key.ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "missing key"))?;
        let accept = accept_key(key);
        let reply = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        ws.stream.write_all(reply.as_bytes())?;
        ws.stream.flush()?;
        Ok(TestServer(ws))
    }

    #[cfg(test)]
    impl<S: Read + Write> TestServer<S> {
        pub fn read(&mut self) -> io::Result<Frame> {
            match self.0.read_message(false)? {
                (0x1, data) => String::from_utf8(data)
                    .map(Frame::Text)
                    .map_err(|_| io::Error::new(ErrorKind::InvalidData, "invalid UTF-8")),
                (0x8, _) => Ok(Frame::Close),
                _ => Ok(Frame::Other),
            }
        }

        pub fn send_text(&mut self, text: &str) -> io::Result<()> {
            self.0.write_frame(0x1, text.as_bytes(), false)
        }

        pub fn send_ping(&mut self, data: &[u8]) -> io::Result<()> {
            self.0.write_frame(0x9, data, false)
        }

        pub fn send_raw_frame(&mut self, fin: bool, opcode: u8, payload: &[u8]) -> io::Result<()> {
            let mut head = Vec::with_capacity(10);
            head.push((if fin { 0x80 } else { 0 }) | opcode);
            let len = payload.len();
            if len < 126 {
                head.push(len as u8);
            } else if len <= u16::MAX as usize {
                head.push(126);
                head.extend_from_slice(&(len as u16).to_be_bytes());
            } else {
                head.push(127);
                head.extend_from_slice(&(len as u64).to_be_bytes());
            }
            self.0.stream.write_all(&head)?;
            self.0.stream.write_all(payload)?;
            self.0.stream.flush()
        }

        pub fn get_mut(&mut self) -> &mut S {
            &mut self.0.stream
        }
    }

    fn accept_key(key: &str) -> String {
        let mut input = Vec::with_capacity(key.len() + GUID.len());
        input.extend_from_slice(key.as_bytes());
        input.extend_from_slice(GUID.as_bytes());
        base64(&sha1(&input))
    }

    /// RFC 3174 SHA-1, used only for the WebSocket handshake digest.
    fn sha1(data: &[u8]) -> [u8; 20] {
        let mut state: [u32; 5] = [
            0x6745_2301,
            0xefcd_ab89,
            0x98ba_dcfe,
            0x1032_5476,
            0xc3d2_e1f0,
        ];
        let whole = data.len() - data.len() % 64;
        let mut end = data[whole..].to_vec();
        end.push(0x80);
        end.resize(
            end.len().next_multiple_of(64) + if end.len() > 56 { 64 } else { 0 },
            0,
        );
        let len = end.len();
        end[len - 8..].copy_from_slice(&(data.len() as u64 * 8).to_be_bytes());

        let (blocks, _) = data[..whole].as_chunks::<64>();
        let (last, _) = end.as_chunks::<64>();
        for block in blocks.iter().chain(last) {
            let mut w = [0_u32; 80];
            for (word, bytes) in w[..16].iter_mut().zip(block.as_chunks::<4>().0) {
                *word = u32::from_be_bytes(*bytes);
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let [mut a, mut b, mut c, mut d, mut e] = state;
            for (i, &wi) in w.iter().enumerate() {
                let (f, k) = match i {
                    0..20 => ((b & c) | (!b & d), 0x5a82_7999),
                    20..40 => (b ^ c ^ d, 0x6ed9_eba1),
                    40..60 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                    _ => (b ^ c ^ d, 0xca62_c1d6),
                };
                let temp = a
                    .rotate_left(5)
                    .wrapping_add(f)
                    .wrapping_add(e)
                    .wrapping_add(k)
                    .wrapping_add(wi);
                (e, d, c, b, a) = (d, c, b.rotate_left(30), a, temp);
            }
            for (sum, word) in state.iter_mut().zip([a, b, c, d, e]) {
                *sum = sum.wrapping_add(word);
            }
        }
        let mut out = [0_u8; 20];
        for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
            *bytes = word.to_be_bytes();
        }
        out
    }

    fn base64(data: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
        for chunk in data.chunks(3) {
            let b0 = u32::from(chunk[0]);
            let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
            let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
            let triple = (b0 << 16) | (b1 << 8) | b2;
            out.push(TABLE[((triple >> 18) & 63) as usize] as char);
            out.push(TABLE[((triple >> 12) & 63) as usize] as char);
            out.push(if chunk.len() > 1 {
                TABLE[((triple >> 6) & 63) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                TABLE[(triple & 63) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    #[cfg(test)]
    pub fn test_accept_key(key: &str) -> String {
        accept_key(key)
    }
}

/// A connection that ends when the time is up, however often something comes.
struct Impatient {
    stream: Stream,
    until: Instant,
}

impl Impatient {
    /// The time that is left. If there is none, it is an error.
    fn left(&self) -> io::Result<Option<Duration>> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok(Some(left))
    }
}

impl Read for Impatient {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(self.left()?)?;
        self.stream.read(buf)
    }
}

impl Write for Impatient {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(self.left()?)?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// The windows of agy lock their conversations, and what they are doing is in a database. After
/// a crash the database is out of date, but nothing is locked.
fn agy(root: &Path) -> Option<HashMap<String, Open>> {
    let locks = root.join("presence");
    // An older version has no such folder.
    if !locks.is_dir() {
        return None;
    }
    let ids = locked(&locks);
    if ids.is_empty() {
        return Some(HashMap::new());
    }
    let states = agy::states(root).unwrap_or_default();
    let open = |id: String| {
        let status = states.get(&id).map(|state| match state {
            // It does not say what it waits for.
            state if state.needs_you => Status::NeedsYou,
            state if state.is_working => Status::Working,
            _ => Status::Ready,
        });
        let open = Open {
            status,
            ..Open::default()
        };
        (id, open)
    };
    Some(ids.into_iter().map(open).collect())
}

/// OpenCode does not tell which sessions are open, but its database has the answers that are not
/// finished. One that was interrupted by a crash stays there, so it has to be newer than some
/// OpenCode that runs now: a program whose file name begins with `program`.
fn opencode(file: &Path, program: &str) -> HashMap<String, Open> {
    let turns = || {
        let since = file.exists().then(|| oldest(program))??;
        opencode::turns(file, since)
    };
    let mut open: HashMap<String, Vec<String>> = HashMap::new();
    for turn in turns().unwrap_or_default() {
        let questions = open.entry(turn.session).or_default();
        questions.extend(turn.questions);
    }
    let open = open.into_iter();
    open.map(|(id, questions)| (id, Open::new(true, &questions)))
        .collect()
}

/// How much of a log to look at for an open question. One question can hold a whole file.
const LAST_TURN: u64 = 1024 * 1024;

/// Kimi Code notes in each session which windows have it open. It also locks a session while it is
/// busy with it or waits for you, and a few seconds longer.
fn kimi(root: &Path, has_windows: bool) -> Report {
    let files = |folder: PathBuf| fs::read_dir(folder).into_iter().flatten().flatten();
    // The process that has written this file, if it still runs.
    let holder = |file: &Path| {
        let holder: Value = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
        let since = UNIX_EPOCH + Duration::from_millis(holder["startedAt"].as_u64()?);
        number(&holder["pid"]).filter(|&process| is_running(process, since))
    };
    let mut report = Report::default();
    for (id, folder) in kimi::windows(root) {
        report.answered |= folder.is_dir();
        if has_windows {
            let window = files(folder).find_map(|file| holder(&file.path()));
            let ready = |process| Open {
                process: Some(process),
                ..Open::new(false, &[])
            };
            report
                .open
                .extend(window.map(|process| (id, ready(process))));
        } else if report.answered {
            break;
        }
    }
    let busy = |lock: PathBuf| {
        let id = lock
            .file_name()?
            .to_str()?
            .strip_suffix(".lock")?
            .to_owned();
        let process = holder(&lock)?;
        let turns = kimi::wires(root, &id).into_iter();
        let mut turns = turns.map(|wire| kimi::turn(&sources::end(&wire, LAST_TURN)));
        let main = turns.next().unwrap_or_default();
        // Subagents ask too.
        let mut questions = main.questions;
        questions.extend(turns.flat_map(|turn| turn.questions));
        let open = Open {
            process: Some(process),
            ..Open::new(!main.is_over, &questions)
        };
        Some((id, open))
    };
    let locks = files(root.join("locks").join("sessions"));
    let busy: Vec<_> = locks.filter_map(|lock| busy(lock.path())).collect();
    // An older version is at work, it does not tell about its other windows.
    let is_noted = |(id, _): &(String, Open)| report.open.contains_key(id);
    report.answered &= busy.iter().all(is_noted);
    report.open.extend(busy);
    report
}

/// GitHub Copilot CLI keeps a list of its open sessions. Each of them also has a file with
/// the number of the process in its name: without the process it was not closed properly.
fn copilot(root: &Path) -> Option<HashMap<String, Open>> {
    let list = fs::read(root.join("open-sessions-state.json")).ok()?;
    let list: Value = serde_json::from_slice(&list).ok()?;
    let process = |id: &str| {
        let files = fs::read_dir(root.join("session-state").join(id));
        files.into_iter().flatten().flatten().find_map(|file| {
            let name = file.file_name();
            let process = name.to_str()?.strip_prefix("inuse.")?;
            let process = process.strip_suffix(".lock")?.parse().ok()?;
            let since = file.metadata().and_then(|about| about.modified()).ok()?;
            is_running(process, since).then_some(process)
        })
    };
    let open = |(id, about): (&String, &Value)| {
        // The ID becomes a part of a path.
        let is_id = id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
        let process = Some(is_id.then(|| process(id))??);
        let Some(is_working) = about["working"].as_bool() else {
            let open = Open::default();
            return Some((id.clone(), Open { process, ..open }));
        };
        let questions = match is_working {
            true => copilot::questions(&sources::end(&copilot::log(root, id), LAST_TURN)),
            false => Vec::new(),
        };
        let open = Open::new(is_working, &questions);
        Some((id.clone(), Open { process, ..open }))
    };
    Some(list.as_object()?.iter().filter_map(open).collect())
}

/// The number of a process.
fn number(value: &Value) -> Option<u32> {
    value.as_u64()?.try_into().ok()
}

/// Whether this process still runs. One that was started later only has got the same number.
fn is_running(process: u32, since: SystemTime) -> bool {
    // The times of files and of processes can differ a little.
    const TOLERANCE: Duration = Duration::from_secs(2);
    match started(process) {
        Ok(started) => started <= since + TOLERANCE,
        // It runs, but as an administrator.
        Err(e) => e.kind() == ErrorKind::PermissionDenied,
    }
}

/// When the oldest of the running programs whose names begin like this was started.
fn oldest(name: &str) -> Option<SystemTime> {
    let all = processes().into_iter();
    let wanted = all.filter(|process| process.is_named(name));
    wanted.filter_map(|process| process.started()).min()
}

/// Whether an agent has started a program that still runs, for example a server for you. What it
/// has started within `its_start` does not count, those are its own helpers.
pub fn has_commands(agent: u32, its_start: Duration) -> bool {
    let all = processes();
    let its_own = all.iter().find(|process| process.id == agent);
    let Some(start) = its_own.and_then(Process::started) else {
        return false;
    };
    let mut family = vec![(agent, start)];
    let mut n = 0;
    while let Some(&(parent, since)) = family.get(n) {
        for process in all.iter().filter(|process| process.parent == parent) {
            // An older one had another parent with the same number.
            if let Some(time) = process.started()
                && time >= since
                && process.id != parent
            {
                if time > start + its_start {
                    return true;
                }
                family.push((process.id, time));
            }
        }
        n += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::sync::mpsc;
    use std::thread;

    use rusqlite::Connection;

    use super::*;
    use crate::sources::{TempDir, script};
    use crate::system::process::tests::{Listener, noted};

    fn open(status: Status, reason: Option<&str>) -> Open {
        Open {
            status: Some(status),
            reason: reason.map(str::to_owned),
            ..Open::default()
        }
    }

    #[test]
    fn understands_the_report_of_claude() {
        let report = json!([
            {"pid": 1, "cwd": "C:\\dev", "kind": "interactive", "startedAt": 5, "sessionId": "busy", "name": "a", "status": "busy"},
            {"pid": 2, "kind": "interactive", "sessionId": "idle", "status": "idle"},
            {"pid": 3, "kind": "interactive", "sessionId": "asks", "status": "waiting", "waitingFor": "permission prompt"},
            {"pid": 4, "id": "x", "kind": "background", "sessionId": "works", "status": "busy", "state": "working"},
            {"pid": 5, "id": "x", "kind": "background", "sessionId": "loops", "status": "idle", "state": "working"},
            {"pid": 6, "id": "x", "kind": "background", "sessionId": "done", "status": "idle", "state": "done"},
            {"pid": 7, "id": "x", "kind": "background", "sessionId": "blocked", "status": "idle", "state": "blocked"},
            {"id": "x", "kind": "background", "sessionId": "no process", "state": "blocked"},
            {"pid": 8, "id": "x", "kind": "background", "sessionId": "asks for a tool", "status": "waiting", "state": "blocked", "waitingFor": "permission prompt"},
            {"pid": 8, "id": "x", "kind": "background", "sessionId": "goes on", "status": "busy", "state": "blocked"},
            {"id": "x", "kind": "background", "sessionId": "no process, works", "state": "working"},
            {"pid": 8, "kind": "interactive", "sessionId": "new", "status": "dreaming"},
            {"pid": 9, "kind": "interactive", "status": "busy"},
            null,
        ]);
        let asleep = Open {
            asleep: true,
            ..open(Status::Ready, None)
        };
        let asks = || open(Status::NeedsYou, Some("permission prompt"));
        let expected = [
            ("busy", Some(1), open(Status::Working, None)),
            ("idle", Some(2), open(Status::Ready, None)),
            ("asks", Some(3), asks()),
            ("works", Some(4), open(Status::Working, None)),
            ("loops", Some(5), open(Status::Working, None)),
            ("done", Some(6), open(Status::Ready, None)),
            ("blocked", Some(7), open(Status::Ready, None)),
            ("no process", None, asleep),
            ("asks for a tool", Some(8), asks()),
            ("goes on", Some(8), open(Status::Working, None)),
            ("no process, works", None, open(Status::Working, None)),
            ("new", Some(8), Open::default()),
        ];
        let expected =
            expected.map(|(id, process, open)| (id.to_owned(), Open { process, ..open }));
        let expected = HashMap::from(expected);
        assert_eq!(claude_sessions(report.as_array().unwrap()), expected);
    }

    #[test]
    fn takes_the_most_urgent_of_two_windows() {
        let window = |status| json!({"sessionId": "both", "status": status});
        for (one, other, expected) in [
            ("idle", "busy", Status::Working),
            ("waiting", "busy", Status::NeedsYou),
            ("waiting", "idle", Status::NeedsYou),
        ] {
            for report in [[one, other], [other, one]] {
                let report = report.map(window);
                let open = claude_sessions(&report);
                assert_eq!(open["both"].status, Some(expected), "{report:?}");
            }
        }
    }

    #[test]
    fn a_window_counts_more_than_a_sleeping_session() {
        let window = json!({"pid": 1, "sessionId": "both", "status": "idle"});
        let asleep = json!({"sessionId": "both", "state": "blocked"});
        for report in [[window.clone(), asleep.clone()], [asleep, window]] {
            assert!(!claude_sessions(&report)["both"].asleep);
        }
    }

    #[test]
    fn tells_unknown_from_inactive() {
        let mut report = Report::default();
        assert_eq!(report.status("any"), None);
        report.answered = true;
        assert_eq!(report.status("any"), Some(Status::Inactive));
        let ready = open(Status::Ready, None);
        report.open.insert("ready".to_owned(), ready);
        assert_eq!(report.status("ready"), Some(Status::Ready));
    }

    #[test]
    fn takes_the_newest_of_two_equal_windows() {
        let window = |n| json!({"pid": n, "startedAt": n, "sessionId": "both", "status": "idle"});
        for report in [[window(1), window(2)], [window(2), window(1)]] {
            assert_eq!(claude_sessions(&report)["both"].process, Some(2));
        }
    }

    #[test]
    fn asks_claude() {
        let dir = TempDir::new("status-claude");
        let report = r#"[{"sessionId":"one","status":"busy"}]"#;
        fs::write(dir.0.join("report.json"), report).unwrap();
        let ask = |text| claude(&script(&dir, "claude", text), PATIENCE);

        let report = match cfg!(windows) {
            true => r#"if "%*"=="agents --json" type "%~dp0report.json""#,
            false => r#"[ "$*" = "agents --json" ] && cat "$(dirname "$0")/report.json""#,
        };
        let expected = HashMap::from([("one".to_owned(), open(Status::Working, None))]);
        assert_eq!(ask(report), Some(expected));
        // An older version, a warning before the report, a program that cannot start.
        assert_eq!(ask("echo unknown command>&2\nexit 1"), None);
        assert_eq!(ask("echo Warning\necho []"), None);
        assert_eq!(ask("echo {}"), None);
        assert_eq!(ask("echo []"), Some(HashMap::new()));
        assert_eq!(claude(&dir.0.join("gone.cmd"), PATIENCE), None);
    }

    /// What Claude Code writes about a window. The program that runs in it is this one.
    fn window(changes: Value) -> Value {
        let me = std::process::id();
        let mut window = json!({
            "pid": me, "procStart": noted(me), "kind": "interactive",
            "sessionId": "one", "status": "idle", "version": "2.1.358",
        });
        for (name, value) in changes.as_object().unwrap() {
            window[name] = value.clone();
        }
        window
    }

    #[test]
    fn reads_the_files_of_claude() {
        let dir = TempDir::new("status-claude-files");
        let (sessions, tasks) = (dir.0.join("sessions"), dir.0.join("jobs"));
        assert_eq!(claude_files(&dir.0), None);
        fs::create_dir(&sessions).unwrap();
        assert_eq!(claude_files(&dir.0), Some(Vec::new()));

        // None of these say anything, and those that are broken do not matter.
        let mut ended = Command::new(script(&dir, "ends", "exit 0"))
            .spawn()
            .unwrap();
        ended.wait().unwrap();
        fs::write(sessions.join(format!("{}.json", ended.id())), "\0\0").unwrap();
        fs::write(sessions.join("1.0a.key"), "secret").unwrap();
        for (name, state) in [
            ("spare", None),
            ("broken", Some("\0\0")),
            ("over", Some(r#"{"sessionId":"over","state":"done"}"#)),
            ("lost", Some(r#"{"sessionId":"lost","state":"working"}"#)),
        ] {
            fs::create_dir_all(tasks.join(name)).unwrap();
            if let Some(state) = state {
                fs::write(tasks.join(name).join("state.json"), state).unwrap();
            }
        }
        fs::write(tasks.join("pins.json"), "[]").unwrap();
        assert_eq!(claude_files(&dir.0), Some(Vec::new()));

        let me = std::process::id();
        let file = sessions.join(format!("{me}.json"));
        let look = |about: String| {
            fs::write(&file, about).unwrap();
            claude_files(&dir.0).map(|sessions| claude_sessions(&sessions))
        };
        let one = |status, reason| {
            let open = Open {
                process: Some(me),
                ..open(status, reason)
            };
            Some(HashMap::from([("one".to_owned(), open)]))
        };
        let (works, ready) = (one(Status::Working, None), one(Status::Ready, None));
        let asks = one(Status::NeedsYou, Some("permission prompt"));
        let just_opened = Open {
            process: Some(me),
            ..Open::default()
        };
        let just_opened = Some(HashMap::from([("one".to_owned(), just_opened)]));
        let nothing = Some(HashMap::new());
        for (changes, expected) in [
            (json!({}), &ready),
            (json!({"status": "busy"}), &works),
            (json!({"status": "shell"}), &works),
            (
                json!({"status": "waiting", "waitingFor": "permission prompt"}),
                &asks,
            ),
            (json!({"status": null}), &just_opened),
            // An older version may not write it.
            (json!({"procStart": null}), &ready),
            // This process has only got the number of another one.
            (json!({"procStart": "134000000000000000"}), &nothing),
            (json!({"spare": true}), &nothing),
            (json!({"parkedJobId": "gone"}), &nothing),
            (json!({"kind": "bg", "jobId": "gone"}), &nothing),
            (json!({"kind": "bg", "jobId": "spare"}), &nothing),
            (json!({"status": "dreaming"}), &None),
            (json!({"kind": "new"}), &None),
            (json!({"sessionId": null}), &None),
        ] {
            assert_eq!(
                look(window(changes.clone()).to_string()),
                *expected,
                "{changes}"
            );
        }
        assert_eq!(look("{".to_owned()), None);
        assert_eq!(look("[]".to_owned()), None);

        // Background tasks.
        let state = tasks.join("task").join("state.json");
        fs::create_dir(tasks.join("task")).unwrap();
        let task = window(json!({"kind": "bg", "jobId": "task"})).to_string();
        for (about, expected) in [
            (json!({"state": "working", "tempo": "active"}), &works),
            (json!({"state": "done", "tempo": "active"}), &works),
            (json!({"state": "working", "tempo": "idle"}), &works),
            (json!({"state": "working"}), &works),
            (json!({"state": "working", "tempo": "blocked"}), &ready),
            (json!({"state": "blocked", "tempo": "blocked"}), &ready),
            (json!({"state": "done", "tempo": "idle"}), &ready),
            (json!({"state": "failed", "tempo": "blocked"}), &ready),
            (json!({"state": "stopped"}), &ready),
            (json!({"tempo": "active"}), &nothing),
        ] {
            fs::write(&state, about.to_string()).unwrap();
            assert_eq!(look(task.clone()), *expected, "{about}");
        }

        // The process is gone, but the task still waits for you.
        fs::remove_file(&file).unwrap();
        let about = json!({"sessionId": "one", "state": "blocked", "tempo": "blocked"});
        fs::write(&state, about.to_string()).unwrap();
        let sessions = claude_sessions(&claude_files(&dir.0).unwrap());
        let asleep = Open {
            asleep: true,
            ..open(Status::Ready, None)
        };
        assert_eq!(sessions, HashMap::from([("one".to_owned(), asleep)]));
    }

    #[test]
    fn asks_a_new_version_of_claude_itself() {
        let dir = TempDir::new("status-claude-version");
        fs::create_dir(dir.0.join("sessions")).unwrap();
        let starts = dir.0.join("starts");
        let text = match cfg!(windows) {
            true => "echo once>>\"%~dp0starts\"\ntype \"%~dp0report.json\"",
            false => "cd \"$(dirname \"$0\")\"\necho once >> starts\ncat report.json",
        };
        let program = script(&dir, "claude", text);
        let note = dir.0.join("new folder").join("claude");
        let claude = || Claude::new(program.clone(), note.clone()).unwrap();
        // The status in the files and in the answer of the program, then what is expected:
        // the status and whether the program had to be started.
        let ask = |claude: &Claude, in_files: &str, in_answer: &str| {
            let me = std::process::id();
            let about = window(json!({"status": in_files})).to_string();
            fs::write(dir.0.join("sessions").join(format!("{me}.json")), about).unwrap();
            let report = json!([{"pid": me, "sessionId": "one", "status": in_answer}]);
            fs::write(dir.0.join("report.json"), report.to_string()).unwrap();
            let _ = fs::remove_file(&starts);
            let open = claude.ask(&dir.0, PATIENCE).unwrap();
            let started = fs::read_to_string(&starts).map_or(0, |starts| starts.lines().count());
            (open["one"].status.unwrap(), started)
        };
        use Status::{NeedsYou, Ready, Working};

        let new = claude();
        // The same, but nothing works. Then the files are wrong.
        assert_eq!(ask(&new, "idle", "idle"), (Ready, 1));
        assert_eq!(ask(&new, "idle", "busy"), (Working, 1));
        assert_eq!(ask(&new, "busy", "idle"), (Ready, 1));
        assert!(new.is_costly.get() && !note.exists());
        assert_eq!(ask(&new, "busy", "busy"), (Working, 1));
        assert!(!new.is_costly.get());
        // From now on the files are enough, also after a restart.
        for claude in [new, claude()] {
            assert!(!claude.is_costly.get());
            assert_eq!(ask(&claude, "waiting", "idle"), (NeedsYou, 0));
            assert_eq!(ask(&claude, "dreaming", "busy"), (Working, 1));
            assert!(claude.is_costly.get());
            assert_eq!(ask(&claude, "idle", "busy"), (Ready, 0));
            assert!(!claude.is_costly.get());
        }
        // An update.
        assert_eq!(script(&dir, "claude", &format!("{text}\nexit 0")), program);
        assert!(claude().is_costly.get());
        assert_eq!(ask(&claude(), "idle", "busy"), (Working, 1));
    }

    /// The answer to a question that takes as long as it may and not longer.
    fn hangs<T>(ask: impl Fn(Duration) -> T) -> T {
        let started = Instant::now();
        let answer = ask(Duration::from_millis(300));
        let passed = started.elapsed();
        assert!(passed > Duration::from_millis(290), "{passed:?}");
        assert!(passed < Duration::from_secs(10), "{passed:?}");
        answer
    }

    #[test]
    fn does_not_wait_for_a_program_that_hangs() {
        let dir = TempDir::new("status-hangs");
        // The output stays open until the program started from the script has ended too.
        let text = ["sleep 60\nexit", "ping -n 60 127.0.0.1"][usize::from(cfg!(windows))];
        let program = script(&dir, "hangs", text);
        assert_eq!(hangs(|patience| claude(&program, patience)), None);
    }

    #[test]
    fn sees_when_claude_changes_its_files() {
        let dir = TempDir::new("status-files");
        // Without the folder nothing is known, so Claude Code has to be asked every time.
        assert_eq!(state_files(&dir.0), None);
        let (sessions, job) = (dir.0.join("sessions"), dir.0.join("jobs").join("one"));
        fs::create_dir(&sessions).unwrap();
        fs::create_dir_all(&job).unwrap();
        fs::write(dir.0.join("jobs").join("pins.json"), "").unwrap();
        assert_eq!(state_files(&dir.0), Some(Vec::new()));

        let mut before = state_files(&dir.0);
        let mut is_changed = || {
            let now = state_files(&dir.0);
            assert_eq!(now, state_files(&dir.0));
            std::mem::replace(&mut before, now.clone()) != now
        };
        // The new text is as long as the old one.
        for text in ["busy", "idle"] {
            for file in [sessions.join("1.json"), job.join("state.json")] {
                thread::sleep(Duration::from_millis(20));
                fs::write(file, text).unwrap();
                assert!(is_changed());
            }
        }
        assert!(!is_changed());
        fs::remove_file(sessions.join("1.json")).unwrap();
        assert!(is_changed());
    }

    #[test]
    fn repeats_only_what_can_give_something_new() {
        const SOON: Duration = Duration::from_millis(5);
        const LATER: Duration = Duration::from_secs(600);
        // How often the work is done in the time for at least several repetitions.
        let count = |at_least_every, state: fn(usize) -> Option<usize>, is_done| {
            let (stop, stopped) = mpsc::channel::<()>();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(300));
                drop(stop);
            });
            let (times, works) = (Cell::new(0), Cell::new(0));
            let state = || {
                times.set(times.get() + 1);
                state(times.get())
            };
            let work = |is_ordered: bool| {
                assert!(!is_ordered);
                works.set(works.get() + 1);
                is_done
            };
            repeat(SOON, at_least_every, &stopped, state, work);
            works.get()
        };
        assert_eq!(count(LATER, |_| Some(7), true), 1);
        // The state changes once, on the third time.
        assert_eq!(count(LATER, |time| Some(time.min(3) / 3), true), 2);
        // The state is not known, there was no answer, the answer is too old.
        assert!(count(LATER, |_| None, true) > 2);
        assert!(count(LATER, |_| Some(7), false) > 2);
        assert!(count(SOON, |_| Some(7), true) > 2);

        // An order does not wait for the end of the pause, nor for another state.
        let (orders, ordered) = mpsc::channel();
        orders.send(()).unwrap();
        let orders = Cell::new(Some(orders));
        let works = RefCell::new(Vec::new());
        let work = |is_ordered| {
            works.borrow_mut().push(is_ordered);
            if is_ordered {
                orders.take();
            }
            true
        };
        repeat(LATER, LATER, &ordered, || Some(7), work);
        assert_eq!(works.into_inner(), [false, true]);
    }

    /// Milliseconds since 1970.
    fn millis(time: SystemTime) -> u128 {
        time.duration_since(UNIX_EPOCH).unwrap().as_millis()
    }

    #[test]
    fn knows_which_processes_run() {
        let now = SystemTime::now();
        assert!(is_running(std::process::id(), now));
        // This one has only got the number of a process that ran an hour ago.
        assert!(!is_running(
            std::process::id(),
            now - Duration::from_secs(3600)
        ));
        let dir = TempDir::new("status-ends");
        let mut child = Command::new(script(&dir, "ends", "exit 0"))
            .spawn()
            .unwrap();
        child.wait().unwrap();
        assert!(!is_running(child.id(), SystemTime::now()));

        let me = std::env::current_exe().unwrap();
        let me = me.file_name().unwrap().to_str().unwrap();
        let time = started(std::process::id()).unwrap();
        assert!(time <= now && now.duration_since(time).unwrap() < Duration::from_secs(3600));
        // The same tests may run twice at the same time. And on Linux the time is reckoned with two
        // clocks that are not read at the same moment.
        assert!(oldest(&me.to_uppercase()).unwrap() <= time + Duration::from_millis(1));
        assert_eq!(oldest("no such program"), None);
    }

    #[test]
    fn finds_what_an_agent_has_started() {
        let me = std::process::id();
        let dir = TempDir::new("status-family");
        let text = match cfg!(windows) {
            true => "ping -n 60 127.0.0.1 >nul\nrem",
            // The time of a process is known to a hundredth of a second.
            false => "sleep 0.1\nsleep 60\nexit",
        };
        let mut shell = Command::new(script(&dir, "agent", text)).spawn().unwrap();
        let start = Instant::now();
        // The program of the shell belongs to the agent too.
        while !has_commands(shell.id(), Duration::ZERO) {
            assert!(start.elapsed() < Duration::from_secs(10));
        }
        assert!(has_commands(me, Duration::ZERO));
        let hour = Duration::from_secs(3600);
        assert!(!has_commands(shell.id(), hour) && !has_commands(me, hour));
        let child = processes().into_iter().find(|p| p.parent == shell.id());
        for id in [child.unwrap().id, shell.id()] {
            let mut kill = match cfg!(windows) {
                true => Command::new("taskkill"),
                // Not every system has a program for this.
                false => Command::new("sh"),
            };
            kill.args(match cfg!(windows) {
                true => ["/f", "/pid"],
                false => ["-c", "kill -9 $0"],
            });
            kill.arg(id.to_string()).output().unwrap();
        }
        shell.wait().unwrap();
        assert!(!has_commands(shell.id(), Duration::ZERO));
    }

    #[test]
    fn asks_kimi() {
        let dir = TempDir::new("status-kimi");
        let locks = dir.0.join("locks").join("sessions");
        assert_eq!(kimi(&dir.0, true), Report::default());
        fs::create_dir_all(&locks).unwrap();
        let me = std::process::id();
        let session = |name: &str, process: u32, since: SystemTime, logs: &[(&str, &str)]| {
            let id = format!("session_{name}");
            let lock = json!({"version": 1, "pid": process, "startedAt": millis(since) as u64});
            fs::write(locks.join(format!("{id}.lock")), lock.to_string()).unwrap();
            for (agent, log) in logs {
                let agent = dir
                    .0
                    .join("sessions/project")
                    .join(&id)
                    .join("agents")
                    .join(agent);
                fs::create_dir_all(&agent).unwrap();
                fs::write(agent.join("wire.jsonl"), log).unwrap();
            }
        };
        let now = SystemTime::now();
        let begin = r#"{"type":"turn.prompt"}"#;
        let end = r#"{"type":"turn.ended"}"#;
        let ask = r#"{"type":"interaction.request","id":"1","kind":"approval"}"#;
        session("works", me, now, &[("main", begin)]);
        session("asks", me, now, &[("main", &format!("{begin}\n{ask}"))]);
        session(
            "subagent asks",
            me,
            now,
            &[("main", begin), ("agent-0", ask)],
        );
        session("done", me, now, &[("main", &format!("{begin}\n{end}"))]);
        session("no log", me, now, &[]);
        // The computer was turned off, and now another process has this number.
        session(
            "cut",
            me,
            now - Duration::from_secs(3600),
            &[("main", begin)],
        );
        fs::write(locks.join("session_broken.lock"), "\0\0").unwrap();
        fs::write(locks.join("session_works.lock.tmp-1"), "{}").unwrap();
        let expected = [
            ("works", open(Status::Working, None)),
            ("asks", open(Status::NeedsYou, Some("approval"))),
            ("subagent asks", open(Status::NeedsYou, Some("approval"))),
            ("done", open(Status::Ready, None)),
            ("no log", open(Status::Working, None)),
        ];
        let expected = expected.map(|(name, open)| {
            let process = Some(me);
            (format!("session_{name}"), Open { process, ..open })
        });
        // Older versions do not note their windows, so nothing is known about the other sessions.
        let report = Report::partial(HashMap::from(expected));
        assert_eq!(kimi(&dir.0, true), report);
        assert_eq!(kimi(&dir.0, false), report);
        assert_eq!(report.status("session_cut"), None);
    }

    #[test]
    fn sees_the_windows_of_kimi() {
        let dir = TempDir::new("status-kimi-windows");
        let me = std::process::id();
        let now = SystemTime::now();
        let id = |n: u32| format!("session_c1b0de00-0000-4000-8000-00000000000{n}");
        let note = |file: PathBuf, since: SystemTime| {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let holder = json!({"version": 1, "pid": me, "startedAt": millis(since) as u64});
            fs::write(file, holder.to_string()).unwrap();
        };
        let session = |n| dir.0.join("sessions").join("project").join(id(n));
        let window = |n| session(n).join("presence").join(format!("{me}-0a1b.json"));
        let lock = |n| dir.0.join("locks/sessions").join(format!("{}.lock", id(n)));
        // One is open, one is busy, one was killed, and one was closed.
        note(window(1), now);
        note(window(2), now);
        note(lock(2), now);
        note(window(3), now - Duration::from_secs(3600));
        fs::write(session(3).join("presence").join("broken.json"), "\0\0").unwrap();
        fs::create_dir_all(session(4).join("presence")).unwrap();
        // This one was last open in an older version.
        fs::create_dir_all(session(5)).unwrap();
        let statuses = |has_windows| {
            let report = kimi(&dir.0, has_windows);
            [1, 2, 3, 4, 5].map(|n| report.status(&id(n)))
        };
        let [ready, works, closed] = [Status::Ready, Status::Working, Status::Inactive].map(Some);
        assert_eq!(statuses(true), [ready, works, closed, closed, closed]);
        assert_eq!(kimi(&dir.0, true).open[&id(1)].process, Some(me));
        // A session is busy in an older version, which may have more windows.
        note(lock(5), now);
        assert_eq!(statuses(true), [ready, works, None, None, works]);
        assert_eq!(statuses(false), [None, works, None, None, works]);
        for n in [2, 5] {
            fs::remove_file(lock(n)).unwrap();
        }
        assert_eq!(statuses(false), [closed; 5]);
    }

    #[test]
    fn asks_agy() {
        let dir = TempDir::new("status-agy");
        // An older version.
        assert_eq!(agy(&dir.0), None);
        let locks = dir.0.join("presence");
        fs::create_dir(&locks).unwrap();
        assert_eq!(agy(&dir.0), Some(HashMap::new()));
        // The others are closed, whatever the database says about them.
        let ids = ["idle", "works", "asks", "has a subagent", "new"];
        for id in ids.iter().chain(&["stops", "is over"]) {
            fs::write(locks.join(format!("{id}.lock")), "").unwrap();
        }
        let windows = ids.map(|id| {
            let lock = fs::File::options()
                .write(true)
                .open(locks.join(format!("{id}.lock")));
            let lock = lock.unwrap();
            lock.lock().unwrap();
            lock
        });
        let unknown = ids.map(|id| (id.to_owned(), Open::default()));
        assert_eq!(agy(&dir.0), Some(HashMap::from(unknown)));

        let db = Connection::open(dir.0.join("conversation_summaries.db")).unwrap();
        db.execute_batch(include_str!("../tests/fixtures/agy.sql"))
            .unwrap();
        let expected = [
            ("idle", open(Status::Ready, None)),
            ("works", open(Status::Working, None)),
            ("asks", open(Status::NeedsYou, None)),
            ("has a subagent", open(Status::NeedsYou, None)),
            ("new", Open::default()),
        ];
        let expected = expected.map(|(id, open)| (id.to_owned(), open));
        assert_eq!(agy(&dir.0), Some(HashMap::from(expected)));
        // To close them would not be enough on Linux: a program that another test starts has them for
        // a moment too.
        for window in windows {
            window.unlock().unwrap();
        }
        assert_eq!(agy(&dir.0), Some(HashMap::new()));
    }

    #[test]
    fn asks_opencode() {
        let dir = TempDir::new("status-opencode");
        let file = dir.0.join("opencode.db");
        // This test is the program that runs.
        let me = std::env::current_exe().unwrap();
        let me = me.file_stem().unwrap().to_str().unwrap().to_uppercase();
        let ask = || opencode(&file, &me);
        assert_eq!(ask(), HashMap::new());
        let db = Connection::open(&file).unwrap();
        db.execute_batch(include_str!("../tests/fixtures/opencode.sql"))
            .unwrap();
        assert_eq!(ask(), HashMap::new());

        let begin = |message: &str, session: &str, at: SystemTime| {
            let answer = r#"{"role":"assistant","time":{"created":1}}"#;
            let at = millis(at) as i64;
            db.execute(
                "INSERT INTO message VALUES (?1, ?2, ?3, ?3, ?4)",
                (message, session, at, answer),
            )
            .unwrap();
            db.execute(
                "UPDATE session SET time_updated = ?1 WHERE id = ?2",
                (at, session),
            )
            .unwrap();
        };
        let now = SystemTime::now();
        // The computer was turned off then.
        begin("msg_1cut", "ses_1", now - Duration::from_secs(24 * 3600));
        begin("msg_2new", "ses_2", now);
        let works = || ("ses_2".to_owned(), open(Status::Working, None));
        assert_eq!(ask(), HashMap::from([works()]));
        // Both the session and its subagent are busy.
        begin("msg_1new", "ses_1", now);
        begin("msg_1sub", "ses_1sub", now);
        db.execute_batch(
            r#"INSERT INTO part VALUES ('prt_new', 'msg_1sub', 'ses_1sub', 0, 0,
                '{"type":"tool","tool":"bash","state":{"status":"running","input":{},"time":{"start":1}}}')"#,
        )
        .unwrap();
        let asks = open(Status::NeedsYou, Some("approval"));
        assert_eq!(ask(), HashMap::from([works(), ("ses_1".to_owned(), asks)]));
        // No such program runs.
        assert_eq!(opencode(&file, "no such program"), HashMap::new());
    }

    #[test]
    fn asks_copilot() {
        let dir = TempDir::new("status-copilot");
        // An older version has no such list.
        assert_eq!(copilot(&dir.0), None);
        let id = |n: usize| format!("c0b0de00-0000-4000-8000-00000000000{n}");
        let me = std::process::id();
        let asks = r#"{"type":"user_input.requested","data":{"requestId":"1"}}"#;
        let sessions = [
            (
                me,
                json!({"working": true}),
                "",
                Some(open(Status::Working, None)),
            ),
            (
                me,
                json!({"working": true}),
                asks,
                Some(open(Status::NeedsYou, Some("your answer"))),
            ),
            // A question from the last time.
            (
                me,
                json!({"working": false}),
                asks,
                Some(open(Status::Ready, None)),
            ),
            (me, json!({}), "", Some(Open::default())),
            // It was not closed properly.
            (u32::MAX, json!({"working": true}), "", None),
        ];
        let mut list = serde_json::Map::new();
        let mut expected = HashMap::new();
        for (n, (process, about, log, open)) in sessions.into_iter().enumerate() {
            let session = dir.0.join("session-state").join(id(n));
            fs::create_dir_all(&session).unwrap();
            fs::write(session.join(format!("inuse.{process}.lock")), "").unwrap();
            fs::write(session.join("events.jsonl"), log).unwrap();
            list.insert(id(n), about);
            let process = Some(process);
            expected.extend(open.map(|open| (id(n), Open { process, ..open })));
        }
        // Neither has a folder.
        for other in ["../../secret", "c0b0de00-0000-4000-8000-0000000000ff"] {
            list.insert(other.to_owned(), json!({"working": true}));
        }
        let file = dir.0.join("open-sessions-state.json");
        fs::write(&file, Value::Object(list).to_string()).unwrap();
        assert_eq!(copilot(&dir.0), Some(expected));
        fs::write(&file, "{}").unwrap();
        assert_eq!(copilot(&dir.0), Some(HashMap::new()));
        fs::write(&file, "").unwrap();
        assert_eq!(copilot(&dir.0), None);
    }

    /// Input and output of the two ends of a talk as one connection.
    struct Pipes<R, W>(R, W);

    impl<R: Read, W> Read for Pipes<R, W> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
    }

    impl<R, W: Write> Write for Pipes<R, W> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.1.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.1.flush()
        }
    }

    /// A made-up server for one client. Returns the messages it has got.
    /// `answer` gives everything the server sends after a message.
    fn serve(client: impl Read + Write, answer: fn(&Value) -> Vec<Value>) -> Vec<Value> {
        let Ok(mut client) = ws::accept(client) else {
            panic!("this is not a client");
        };
        let mut got = Vec::new();
        loop {
            match client.read() {
                Ok(ws::Frame::Text(text)) => {
                    let message = serde_json::from_str(&text).unwrap();
                    client.send_ping(b"ping").unwrap();
                    for answer in answer(&message) {
                        if answer.is_null() {
                            return got;
                        }
                        client.send_text(&answer.to_string()).unwrap();
                    }
                    got.push(message);
                }
                Ok(ws::Frame::Close) => {
                    got.push(json!("close"));
                    // Codex does not say goodbye, the client must leave without waiting for it.
                    assert!(matches!(client.get_mut().read(&mut [0]), Ok(0) | Err(_)));
                    return got;
                }
                Ok(_) => {}
                Err(e) => panic!("{e}"),
            }
        }
    }

    /// Asks a made-up server. Also returns the messages it has got from the client.
    fn talk(answer: fn(&Value) -> Vec<Value>) -> (Option<HashMap<String, Open>>, Vec<Value>) {
        let (from_client, to_server) = io::pipe().unwrap();
        let (from_server, to_client) = io::pipe().unwrap();
        let server = thread::spawn(move || serve(Pipes(from_client, to_client), answer));
        let open = codex_sessions(Pipes(from_server, to_server), &AtomicBool::new(false));
        (open, server.join().unwrap())
    }

    /// Answers like the server of Codex. The ID of a session here tells its status.
    fn like_codex(message: &Value) -> Vec<Value> {
        let id = &message["id"];
        let result = |result| json!({"id": id, "result": result});
        let news = json!({"method": "account/updated", "params": {}});
        match message["method"].as_str().unwrap() {
            "initialize" => {
                let agent = "codex-tui/0.180.0 (Windows; x86_64) unknown (codex-tui; 0.180.0)";
                vec![result(json!({"userAgent": agent})), news]
            }
            "initialized" => vec![news],
            "thread/loaded/list" => {
                let ids = [
                    "idle",
                    "active",
                    "notLoaded",
                    "systemError",
                    "asks",
                    "asks twice",
                ];
                let ids = [&ids[..], &["dreaming", "refused"]].concat();
                vec![news, result(json!({"data": ids, "nextCursor": null}))]
            }
            "thread/read" => {
                let session = message["params"]["threadId"].as_str().unwrap();
                let (kind, flags) = match session {
                    "refused" => return vec![json!({"id": id, "error": {"code": -32600}})],
                    "asks" => ("active", vec!["waitingOnApproval"]),
                    "asks twice" => ("active", vec!["waitingOnApproval", "waitingOnUserInput"]),
                    "active" => ("active", vec!["somethingNew"]),
                    kind => (kind, vec![]),
                };
                let status = json!({"type": kind, "activeFlags": flags});
                // Neither a question to the user with the same number nor another number is an answer.
                let question = json!({"id": id, "method": "item/requestApproval", "params": {}});
                let other = json!({"id": 999, "result": {}});
                vec![
                    other,
                    question,
                    result(json!({"thread": {"id": session, "status": status}})),
                ]
            }
            other => panic!("the server must not be asked for {other}"),
        }
    }

    #[test]
    fn asks_the_server_of_codex() {
        let (open, got) = talk(like_codex);
        let open = open.unwrap();
        let mut seen: Vec<_> = open
            .iter()
            .map(|(id, open)| (id.as_str(), open.status, open.reason.as_deref()))
            .collect();
        seen.sort_unstable();
        #[rustfmt::skip]
        assert_eq!(seen, [
            ("active", Some(Status::Working), None),
            ("asks", Some(Status::NeedsYou), Some("approval")),
            ("asks twice", Some(Status::NeedsYou), Some("approval, your answer")),
            ("dreaming", None, None),
            ("idle", Some(Status::Ready), None),
            ("refused", None, None),
            ("systemError", Some(Status::Ready), None),
        ]);

        // It says hello, asks and says goodbye.
        let client = &got[0]["params"]["clientInfo"]["name"];
        assert_eq!(client, CODEX_CLIENT);
        let methods = got.iter().map(|message| message["method"].as_str());
        let mut expected = vec![
            Some("initialize"),
            Some("initialized"),
            Some("thread/loaded/list"),
        ];
        expected.extend([Some("thread/read"); 8]);
        expected.push(None);
        assert_eq!(methods.collect::<Vec<_>>(), expected);
        assert_eq!(
            got[3]["params"],
            json!({"threadId": "idle", "includeTurns": false})
        );
        assert_eq!(got.last(), Some(&json!("close")));
    }

    #[test]
    fn needs_a_whole_answer_from_codex() {
        // The server ends in the middle, for example for an update of Codex.
        let (open, _) = talk(|message| match message["method"].as_str() {
            Some("thread/read") => vec![Value::Null],
            _ => like_codex(message),
        });
        assert_eq!(open, None);
        // It does not know the method.
        let (open, _) = talk(|message| match message["method"].as_str() {
            Some("thread/loaded/list") => {
                vec![json!({"id": message["id"], "error": {}}), Value::Null]
            }
            _ => like_codex(message),
        });
        assert_eq!(open, None);
        // Something else answers.
        let answer = b"HTTP/1.1 404 Not Found\r\n\r\n";
        let changed = AtomicBool::new(false);
        assert_eq!(
            codex_sessions(Pipes(&answer[..], io::sink()), &changed),
            None
        );
        assert!(!changed.into_inner());
    }

    #[test]
    fn leaves_codex_alone_if_the_name_gets_into_its_requests() {
        let greet = |hello: fn(&Value) -> Value| {
            let (from_client, to_server) = io::pipe().unwrap();
            let (from_server, to_client) = io::pipe().unwrap();
            let changed = AtomicBool::new(false);
            thread::scope(|scope| {
                scope.spawn(|| codex_sessions(Pipes(from_server, to_server), &changed));
                let mut server = ws::accept(Pipes(from_client, to_client)).unwrap();
                let ws::Frame::Text(text) = server.read().unwrap() else {
                    panic!("this is not a greeting");
                };
                let message: Value = serde_json::from_str(&text).unwrap();
                server.send_text(&hello(&message).to_string()).unwrap();
                // Nothing else is asked.
                assert!(server.read().is_err());
            });
            changed.into_inner()
        };
        // The name is the first one the server has got, or only the last one.
        assert!(greet(|message| {
            let agent = "codex_app_server_daemon/9.0.0 (Windows; x86_64) unknown";
            json!({"id": message["id"], "result": {"userAgent": agent}})
        }));
        assert!(greet(|message| {
            let agent =
                "codex-tui/9.0.0 (Windows; x86_64) unknown (codex_app_server_daemon; 0.1.0)";
            json!({"id": message["id"], "result": {"userAgent": agent}})
        }));
        // A refusal changes nothing in Codex, so it can be asked again.
        assert!(!greet(|message| json!({"id": message["id"], "error": {}})));

        // Once it is known, even a server that is there is not asked.
        let dir = TempDir::new("cdx-off");
        fs::create_dir(dir.0.join("app-server-control")).unwrap();
        let _listener = listener(&dir);
        let started = Instant::now();
        assert_eq!(codex(&dir.0, PATIENCE, &AtomicBool::new(true)), None);
        assert!(started.elapsed() < PATIENCE);
    }

    /// Listens where Codex does. The folder must exist.
    fn listener(home: &TempDir) -> Listener {
        Listener::new(&home.0.join("app-server-control/app-server-control.sock"))
    }

    #[test]
    fn finds_the_server_of_codex() {
        let changed = &AtomicBool::new(false);
        // The path of a socket has to be shorter than 108 bytes, so the name is short.
        let dir = TempDir::new("cdx");
        // An older version has no such folder, so nothing is known.
        assert_eq!(codex(&dir.0, PATIENCE, changed), None);
        fs::create_dir(dir.0.join("app-server-control")).unwrap();
        // There is no server now, so nothing is open.
        assert_eq!(codex(&dir.0, PATIENCE, changed), Some(HashMap::new()));

        let listener = listener(&dir);
        let home = dir.0.clone();
        let client = thread::spawn(move || codex(&home, PATIENCE, &AtomicBool::new(false)));
        let stream = listener.accept();
        // Windows does not always tell the server that the client has left.
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        serve(stream, like_codex);
        let open = client.join().unwrap().unwrap();
        assert_eq!(open.len(), 7);
        assert_eq!(open["active"].status, Some(Status::Working));

        // The server is there, but it does not answer.
        assert_eq!(hangs(|patience| codex(&dir.0, patience, changed)), None);
        // It has ended and left its file behind.
        drop(listener);
        assert_eq!(codex(&dir.0, PATIENCE, changed), Some(HashMap::new()));

        let long = dir.0.join("x".repeat(100));
        assert_eq!(codex(&long, PATIENCE, changed), None);
    }

    #[test]
    fn sees_which_sessions_are_locked() {
        let dir = TempDir::new("status-locks");
        let locks = dir.0.join("locks");
        assert_eq!(locked(&locks), [""; 0]);
        fs::create_dir(&locks).unwrap();
        for name in ["free.lock", "held.lock"] {
            fs::write(locks.join(name), "").unwrap();
        }
        // It cannot be read either, but it is not locked.
        fs::create_dir(locks.join("folder.lock")).unwrap();
        assert_eq!(locked(&locks), [""; 0]);
        let held = fs::File::options()
            .write(true)
            .open(locks.join("held.lock"));
        let held = held.unwrap();
        held.lock().unwrap();
        assert_eq!(locked(&locks), ["held"]);
        // Nothing has got in the way of Codex.
        let free = fs::File::open(locks.join("free.lock")).unwrap();
        free.try_lock().unwrap();
        held.unlock().unwrap();
        assert_eq!(locked(&locks), ["free"]);
    }

    #[test]
    fn websocket_handles_rfc6455_edge_cases() {
        // RFC 6455 Section 1.3 handshake vector.
        assert_eq!(
            ws::test_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );

        // Fragmented text with interleaved Ping, plus 16-bit (>125) and 64-bit (>65535) payloads.
        let (from_client, to_server) = io::pipe().unwrap();
        let (from_server, to_client) = io::pipe().unwrap();
        let medium = "m".repeat(300);
        let large = "l".repeat(70_000);
        let medium_s = medium.clone();
        let large_s = large.clone();
        let server = thread::spawn(move || {
            let mut server = ws::accept(Pipes(from_client, to_client)).unwrap();
            server.send_raw_frame(false, 0x1, b"hel").unwrap();
            server.send_ping(b"mid").unwrap();
            server.send_raw_frame(true, 0x0, b"lo").unwrap();
            server.send_text(&medium_s).unwrap();
            server.send_text(&large_s).unwrap();
            assert!(matches!(server.read().unwrap(), ws::Frame::Text(t) if t == medium_s));
            assert!(matches!(server.read().unwrap(), ws::Frame::Text(t) if t == large_s));
            assert!(matches!(server.read().unwrap(), ws::Frame::Close));
        });
        let mut client = ws::connect(Pipes(from_server, to_server)).unwrap();
        assert_eq!(client.read_text().unwrap(), "hello");
        assert_eq!(client.read_text().unwrap(), medium);
        assert_eq!(client.read_text().unwrap(), large);
        client.send_text(&medium).unwrap();
        client.send_text(&large).unwrap();
        client.close().unwrap();
        server.join().unwrap();

        // Invalid Sec-WebSocket-Accept header is rejected.
        let bad_accept = concat!(
            "HTTP/1.1 101 Switching Protocols\r\n",
            "Upgrade: websocket\r\n",
            "Connection: Upgrade\r\n",
            "Sec-WebSocket-Accept: wrong==\r\n\r\n"
        );
        assert!(ws::connect(Pipes(bad_accept.as_bytes(), io::sink())).is_err());
        assert!(ws::connect(Pipes(&b"HTTP/1.1 404 Not Found\r\n\r\n"[..], io::sink())).is_err());
    }
}
