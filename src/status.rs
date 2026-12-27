//! Asks the agents what their open sessions are doing. They are only asked: no agent is started
//! and nothing is changed.

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{self, DirEntry};
use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::os::windows::io::{
    AsRawHandle, AsRawSocket, FromRawHandle, FromRawSocket, OwnedHandle, OwnedSocket, RawHandle,
    RawSocket,
};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

use crate::session::{Agent, Status};
use crate::sources::{self, Roots, agy, copilot, kimi, opencode};
use crate::{console, launch};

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

/// Asks an agent every two seconds until the other end of `stop` is dropped.
pub fn watch(agent: Agent, roots: &Roots, stop: &Receiver<()>, tell: impl Fn(Report)) {
    let claude = Claude::if_asked(agent);
    let state = || match &claude {
        Some(claude) if claude.is_costly.get() => state_files(&roots.claude),
        // Asking is as cheap as looking at files.
        _ => None,
    };
    let work = || {
        let report = answer(agent, roots, claude.as_ref());
        let is_answered = report.answered;
        tell(report);
        is_answered
    };
    repeat(EVERY, AT_LEAST_EVERY, stop, state, work);
}

/// Repeats the work until the other end of `stop` is dropped. After work that is done, as it says
/// itself, there is a longer pause for as long as the state is known and stays the same.
fn repeat<S: PartialEq>(
    every: Duration,
    at_least_every: Duration,
    stop: &Receiver<()>,
    state: impl Fn() -> Option<S>,
    work: impl Fn() -> bool,
) {
    let mut last: Option<(Instant, S)> = None;
    loop {
        let now = Instant::now();
        // It is looked at before the work: what changes during it may be missed.
        let state = state();
        let is_same = last.as_ref().is_some_and(|(at, before)| {
            state.as_ref() == Some(before) && now.duration_since(*at) < at_least_every
        });
        if !is_same {
            let is_done = work();
            last = state.filter(|_| is_done).map(|state| (now, state));
        }
        let next = now + every;
        let pause = next.saturating_duration_since(Instant::now());
        if stop.recv_timeout(pause) != Err(RecvTimeoutError::Timeout) {
            return;
        }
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
        Self::new(launch::program(agent)?, console::folder()?.join("claude"))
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
            Err(e) if e.raw_os_error() != Some(ERROR_ACCESS_DENIED) => continue,
            // It is not known if it runs as an administrator.
            its_start => its_start.ok(),
        };
        let mut session = read(file.path())?;
        let start = session["procStart"].as_str();
        let start = start.and_then(|time| Some(time_of_windows(time.parse().ok()?)));
        // Another program has got the number of one that was killed.
        let is_other = its_start
            .zip(start)
            .is_some_and(|(its, start)| its != start);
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
    let (socket, _) = tungstenite::client("ws://localhost/", connection).ok()?;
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
    let _ = server.socket.close(None);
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
    socket: WebSocket<S>,
    calls: u64,
}

impl<S: Read + Write> Server<S> {
    fn send(&mut self, message: &Value) -> Option<()> {
        self.socket.send(message.to_string().into()).ok()
    }

    /// The result of a method, null if the server refuses. `None` if the connection is lost.
    fn call(&mut self, method: &str, params: Value) -> Option<Value> {
        self.calls += 1;
        self.send(&json!({"id": self.calls, "method": method, "params": params}))?;
        loop {
            let Message::Text(text) = self.socket.read().ok()? else {
                continue;
            };
            let mut message: Value = serde_json::from_str(&text).ok()?;
            // News and questions of the server come in between.
            if message["id"] == self.calls && message["method"].is_null() {
                return Some(message["result"].take());
            }
        }
    }
}

/// A connection that ends when the time is up, however often something comes.
struct Impatient {
    stream: TcpStream,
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

#[link(name = "ws2_32")]
unsafe extern "system" {
    fn WSAStartup(version: u16, info: *mut u64) -> i32;
    fn WSASocketW(
        family: i32,
        kind: i32,
        protocol: i32,
        info: *const c_void,
        group: u32,
        flags: u32,
    ) -> RawSocket;
    #[link_name = "connect"]
    fn connect_socket(socket: RawSocket, address: *const c_void, len: i32) -> i32;
}

/// Connects to a socket with a path. The standard library cannot do it on Windows yet, but it can
/// work with such a connection as with any other.
fn connect(path: &Path) -> io::Result<TcpStream> {
    let socket = socket()?;
    let address = address(path)?;
    let len = address.len() as i32;
    // SAFETY: the socket is open, the address has this length.
    match unsafe { connect_socket(socket.as_raw_socket(), address.as_ptr().cast(), len) } {
        0 => Ok(socket.into()),
        _ => Err(io::Error::last_os_error()),
    }
}

const AF_UNIX: u8 = 1;

fn socket() -> io::Result<OwnedSocket> {
    const SOCK_STREAM: i32 = 1;
    // If the programs started here got the connection too, it would stay open as long as they run.
    const WSA_FLAG_NO_HANDLE_INHERIT: u32 = 0x80;
    const WSA_FLAG_OVERLAPPED: u32 = 0x01;
    static STARTED: Once = Once::new();
    // SAFETY: WSADATA takes 408 bytes. If this fails, there will be no socket either.
    STARTED.call_once(|| unsafe {
        WSAStartup(0x0202, [0_u64; 51].as_mut_ptr());
    });
    let flags = WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT;
    // SAFETY: the pointer may be null, the new socket belongs to nobody else.
    unsafe {
        let socket = WSASocketW(AF_UNIX.into(), SOCK_STREAM, 0, ptr::null(), 0, flags);
        if socket == RawSocket::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedSocket::from_raw_socket(socket))
    }
}

/// `sockaddr_un`: the family in two bytes, then the path with a zero at the end.
fn address(path: &Path) -> io::Result<[u8; 110]> {
    let mut address = [0; 110];
    let path = path.to_str().ok_or(ErrorKind::InvalidInput)?.as_bytes();
    if path.len() >= address.len() - 2 {
        return Err(ErrorKind::InvalidInput.into());
    }
    address[0] = AF_UNIX;
    address[2..2 + path.len()].copy_from_slice(path);
    Ok(address)
}

/// The sessions with a locked file in this folder. That is how any Codex marks what it has open,
/// also Codex Desktop, which does not use the shared server, and so does agy. Reading a locked file
/// fails, so nothing gets locked here.
fn locked(dir: &Path) -> Vec<String> {
    const ERROR_LOCK_VIOLATION: i32 = 33;
    let files = fs::read_dir(dir);
    let paths = files.into_iter().flatten().flatten().map(|f| f.path());
    paths
        .filter(|path| {
            fs::read(path).is_err_and(|e| e.raw_os_error() == Some(ERROR_LOCK_VIOLATION))
        })
        .filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned()))
        .collect()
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

/// Whether some window of Kimi Code is open. Each of them has a pipe. To list the pipes is much
/// quicker than to look into every session.
fn runs_kimi() -> bool {
    let is_kimi = |pipe: DirEntry| {
        let name = pipe.file_name();
        name.as_encoded_bytes().starts_with(b"kimi-code-live-")
    };
    fs::read_dir(r"\\.\pipe\").map_or(true, |pipes| pipes.flatten().any(is_kimi))
}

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

/// The process runs, but as an administrator.
const ERROR_ACCESS_DENIED: i32 = 5;

/// Whether this process still runs. One that was started later only has got the same number.
fn is_running(process: u32, since: SystemTime) -> bool {
    // The times of files and of processes can differ a little.
    const TOLERANCE: Duration = Duration::from_secs(2);
    match started(process) {
        Ok(started) => started <= since + TOLERANCE,
        Err(e) => e.raw_os_error() == Some(ERROR_ACCESS_DENIED),
    }
}

/// When a process was started. An error if it does not run.
fn started(process: u32) -> io::Result<SystemTime> {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: only numbers are passed, the new handle belongs to nobody else. The pointers point
    // to values of the right size.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = OwnedHandle::from_raw_handle(handle);
        let (mut code, mut times) = (0, [0_u64; 4]);
        let [started, ended, kernel, user] = &mut times;
        if GetExitCodeProcess(handle.as_raw_handle(), &mut code) == 0
            || GetProcessTimes(handle.as_raw_handle(), started, ended, kernel, user) == 0
        {
            return Err(io::Error::last_os_error());
        }
        if code != STILL_ACTIVE {
            return Err(ErrorKind::NotFound.into());
        }
        Ok(time_of_windows(times[0]))
    }
}

/// Windows counts in units of 100 nanoseconds.
fn time_of_windows(time: u64) -> SystemTime {
    // From 1601 to 1970.
    const UNIX_EPOCH_IN_WINDOWS: u64 = 116_444_736_000_000_000;
    let time = time.saturating_sub(UNIX_EPOCH_IN_WINDOWS);
    UNIX_EPOCH + Duration::from_micros(time / 10)
}

/// When the oldest of the running programs whose names begin like this was started.
fn oldest(name: &str) -> Option<SystemTime> {
    let is_wanted = |process: &Process| {
        let mut start = process.name.iter().zip(name.bytes());
        let is_same =
            |(&a, b): (&u16, u8)| u8::try_from(a).is_ok_and(|a| a.eq_ignore_ascii_case(&b));
        start.all(is_same)
    };
    let times = processes().into_iter().filter(is_wanted);
    times.filter_map(|process| started(process.id).ok()).min()
}

/// Whether an agent has started a program that still runs, for example a server for you. What it
/// has started within `its_start` does not count, those are its own helpers.
pub fn has_commands(agent: u32, its_start: Duration) -> bool {
    let Ok(start) = started(agent) else {
        return false;
    };
    let all = processes();
    let mut family = vec![(agent, start)];
    let mut n = 0;
    while let Some(&(parent, since)) = family.get(n) {
        for process in all.iter().filter(|process| process.parent == parent) {
            // An older one had another parent with the same number.
            if let Ok(time) = started(process.id)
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

/// All programs that are running.
fn processes() -> Vec<Process> {
    const TH32CS_SNAPPROCESS: u32 = 2;
    let mut process = Process {
        size: size_of::<Process>() as u32,
        _uses: 0,
        id: 0,
        _heap: 0,
        _module: 0,
        _threads: 0,
        parent: 0,
        _others: [0; 2],
        name: [0; 260],
    };
    let mut found = Vec::new();
    // SAFETY: the new handle belongs to nobody else. `process` has the layout of PROCESSENTRY32W
    // and tells its size.
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if all as isize == -1 {
            return found;
        }
        let all = OwnedHandle::from_raw_handle(all);
        let mut is_there = Process32FirstW(all.as_raw_handle(), &mut process) != 0;
        while is_there {
            found.push(process);
            is_there = Process32NextW(all.as_raw_handle(), &mut process) != 0;
        }
    }
    found
}

/// `PROCESSENTRY32W`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Process {
    size: u32,
    _uses: u32,
    id: u32,
    _heap: usize,
    _module: u32,
    _threads: u32,
    parent: u32,
    _others: [u32; 2],
    name: [u16; 260],
}

/// Starts a program that is not seen and cannot touch this console: it gets one of its own.
/// It ends together with everything it has started when the time is up or the second value dropped.
fn start(command: &mut Command, patience: Duration) -> io::Result<(Child, Sender<()>)> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let child = command.creation_flags(CREATE_NO_WINDOW).spawn()?;
    let group = group(&child)?;
    let (limit, dropped) = mpsc::channel();
    thread::spawn(move || {
        let _: Result<(), _> = dropped.recv_timeout(patience);
        drop(group);
    });
    Ok((child, limit))
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(security: *const c_void, name: *const u16) -> RawHandle;
    fn SetInformationJobObject(job: RawHandle, class: i32, info: *const c_void, len: u32) -> i32;
    fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
    fn OpenProcess(access: u32, inherit: i32, process: u32) -> RawHandle;
    fn CreateToolhelp32Snapshot(what: u32, process: u32) -> RawHandle;
    fn Process32FirstW(all: RawHandle, process: *mut Process) -> i32;
    fn Process32NextW(all: RawHandle, process: *mut Process) -> i32;
    fn GetExitCodeProcess(process: RawHandle, code: *mut u32) -> i32;
    fn GetProcessTimes(
        process: RawHandle,
        started: *mut u64,
        ended: *mut u64,
        kernel: *mut u64,
        user: *mut u64,
    ) -> i32;
}

/// The program and everything it starts. All of them end when the handle is closed,
/// even if this program has crashed.
fn group(child: &Child) -> io::Result<OwnedHandle> {
    // JOBOBJECT_EXTENDED_LIMIT_INFORMATION. Only the flags are set, they are the third field.
    const LIMITS: i32 = 9;
    const KILL_ON_JOB_CLOSE: u64 = 0x2000;
    let mut limits = [0_u64; 18];
    limits[2] = KILL_ON_JOB_CLOSE;
    let len = size_of_val(&limits) as u32;
    // SAFETY: the pointers are null where that is allowed or point to `limits` of this length,
    // the handles are open.
    unsafe {
        let job = CreateJobObjectW(ptr::null(), ptr::null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job);
        let limits = limits.as_ptr().cast();
        if SetInformationJobObject(job.as_raw_handle(), LIMITS, limits, len) == 0 {
            return Err(io::Error::last_os_error());
        }
        // This fails only if the program has already ended.
        AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle());
        Ok(job)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use rusqlite::Connection;

    use super::*;
    use crate::sources::TempDir;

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

    /// A program for a test: a batch file.
    fn program(dir: &TempDir, name: &str, script: &str) -> std::path::PathBuf {
        let path = dir.0.join(name);
        fs::write(&path, format!("@echo off\r\n{script}\r\n")).unwrap();
        path
    }

    #[test]
    fn asks_claude() {
        let dir = TempDir::new("status-claude");
        let report = r#"[{"sessionId":"one","status":"busy"}]"#;
        fs::write(dir.0.join("report.json"), report).unwrap();
        let ask = |script| claude(&program(&dir, "claude.cmd", script), PATIENCE);

        let script = r#"if "%*"=="agents --json" type "%~dp0report.json""#;
        let expected = HashMap::from([("one".to_owned(), open(Status::Working, None))]);
        assert_eq!(ask(script), Some(expected));
        // An older version, a warning before the report, a program that cannot start.
        assert_eq!(ask("echo unknown command>&2& exit /b 1"), None);
        assert_eq!(ask("echo Warning& echo []"), None);
        assert_eq!(ask("echo {}"), None);
        assert_eq!(ask("echo []"), Some(HashMap::new()));
        assert_eq!(claude(&dir.0.join("gone.cmd"), PATIENCE), None);
    }

    /// What Claude Code writes about a window. The program that runs in it is this one.
    fn window(changes: Value) -> Value {
        let me = std::process::id();
        let start = started(me).unwrap().duration_since(UNIX_EPOCH).unwrap();
        // From 1601, in units of 100 nanoseconds.
        let start = (start.as_micros() + 11_644_473_600_000_000) * 10;
        let mut window = json!({
            "pid": me, "procStart": start.to_string(), "kind": "interactive",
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
        let mut ended = Command::new("cmd").args(["/c", "exit"]).spawn().unwrap();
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
        let script = r#"echo once>>"%~dp0starts"& type "%~dp0report.json""#;
        let program = program(&dir, "claude.cmd", script);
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
        fs::write(&program, format!("@echo off\r\n{script}\r\nrem 2\r\n")).unwrap();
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
        let program = program(&dir, "hangs.cmd", "ping -n 60 127.0.0.1");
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
            let work = || {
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
        let mut child = Command::new("cmd").args(["/c", "exit"]).spawn().unwrap();
        child.wait().unwrap();
        assert!(!is_running(child.id(), SystemTime::now()));

        let me = std::env::current_exe().unwrap();
        let me = me.file_name().unwrap().to_str().unwrap();
        let time = started(std::process::id()).unwrap();
        assert!(time <= now && now.duration_since(time).unwrap() < Duration::from_secs(3600));
        // The same tests may run twice at the same time.
        assert!(oldest(&me.to_uppercase()).unwrap() <= time);
        assert_eq!(oldest("no such program"), None);
    }

    #[test]
    fn finds_what_an_agent_has_started() {
        let me = std::process::id();
        let mut shell = Command::new("cmd")
            .args(["/c", "ping -n 60 127.0.0.1 & rem"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let start = Instant::now();
        // The program of the shell belongs to the agent too.
        while !has_commands(shell.id(), Duration::ZERO) {
            assert!(start.elapsed() < Duration::from_secs(10));
        }
        assert!(has_commands(me, Duration::ZERO));
        let hour = Duration::from_secs(3600);
        assert!(!has_commands(shell.id(), hour) && !has_commands(me, hour));
        let ping = processes().into_iter().find(|p| p.parent == shell.id());
        let ping = ping.unwrap().id;
        for id in [ping, shell.id()] {
            let mut kill = Command::new("taskkill");
            kill.args(["/f", "/pid", &id.to_string()]).output().unwrap();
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
        drop(windows);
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
        let Ok(mut client) = tungstenite::accept(client) else {
            panic!("this is not a client");
        };
        let mut got = Vec::new();
        loop {
            match client.read() {
                Ok(Message::Text(text)) => {
                    let message = serde_json::from_str(&text).unwrap();
                    client.send(Message::Ping("ping".into())).unwrap();
                    for answer in answer(&message) {
                        if answer.is_null() {
                            return got;
                        }
                        client.send(answer.to_string().into()).unwrap();
                    }
                    got.push(message);
                }
                Ok(Message::Close(_)) => {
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
                let mut server = tungstenite::accept(Pipes(from_client, to_client)).unwrap();
                let Message::Text(text) = server.read().unwrap() else {
                    panic!("this is not a greeting");
                };
                let message: Value = serde_json::from_str(&text).unwrap();
                server.send(hello(&message).to_string().into()).unwrap();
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

    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn bind(socket: RawSocket, address: *const c_void, len: i32) -> i32;
        fn listen(socket: RawSocket, waiting: i32) -> i32;
        fn accept(socket: RawSocket, address: *mut c_void, len: *mut i32) -> RawSocket;
    }

    /// Listens where Codex does. The folder must exist.
    fn listener(home: &TempDir) -> OwnedSocket {
        let path = home.0.join("app-server-control/app-server-control.sock");
        let socket = socket().unwrap();
        let address = address(&path).unwrap();
        let len = address.len() as i32;
        // SAFETY: the socket is open, the address has this length.
        unsafe {
            assert_eq!(
                bind(socket.as_raw_socket(), address.as_ptr().cast(), len),
                0
            );
            assert_eq!(listen(socket.as_raw_socket(), 5), 0);
        }
        socket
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
        // SAFETY: the pointers may be null, the new socket belongs to nobody else.
        let stream = unsafe {
            let stream = accept(listener.as_raw_socket(), ptr::null_mut(), ptr::null_mut());
            TcpStream::from_raw_socket(stream)
        };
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
        drop(held);
        assert_eq!(locked(&locks), ["free"]);
    }
}
