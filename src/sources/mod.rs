//! Finds sessions in the agents' own logs. Nothing here writes to them, `files` only tells what
//! belongs to a session.
//!
//! Each agent has two steps: `list` is quick and reads only the ends of the files that have
//! changed, `load` reads everything and is meant for a background thread.

pub mod agy;
pub mod claude;
pub mod cline;
pub mod codex;
pub mod copilot;
pub mod crush;
pub mod cursor;
pub mod droid;
pub mod goose;
pub mod grok;
pub mod hermes;
pub mod kimi;
pub mod kiro;
pub mod memory;
pub mod opencode;
pub mod pi;
pub mod qwen;
pub mod vibe;

use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::kernels;
use crate::session::{Agent, Details, Session};

/// How far from the start of a log to look for the first message.
const HEAD_LINES: usize = 210;
/// How much of the end of a log the quick list reads.
const TAIL_BYTES: u64 = 64 * 1024;
/// How much is read from a log first: the quick list seldom needs more.
const FIRST_READ: usize = 64 * 1024;
/// How much is read at once after that. With less the disk is slower, more changes nothing.
const NEXT_READS: usize = 256 * 1024;
const TITLE_CHARS: usize = 200;

/// Folders where the agents keep their data.
#[derive(Clone)]
pub struct Roots {
    pub claude: PathBuf,
    pub codex: PathBuf,
    pub agy: PathBuf,
    pub kimi: PathBuf,
    pub copilot: PathBuf,
    /// It is a database, not a folder.
    pub opencode: PathBuf,
    pub cursor: PathBuf,
    pub qwen: PathBuf,
    /// It is a database, not a folder.
    pub cline: PathBuf,
    /// It is a database, not a folder.
    pub goose: PathBuf,
    /// It is a database, not a folder (empty if `:memory:`).
    pub kilo: PathBuf,
    /// It is `projects.json`, not a folder.
    pub crush: PathBuf,
    pub kiro_data: PathBuf,
    pub kiro_sessions: PathBuf,
    pub pi: PathBuf,
    pub omp: PathBuf,
    pub grok: PathBuf,
    pub droid: PathBuf,
    pub vibe: PathBuf,
    /// It is a database, not a folder.
    pub hermes: PathBuf,
}

impl Roots {
    /// `None` when there is no home folder.
    pub fn from_env() -> Option<Self> {
        let home = env::home_dir()?;
        let root = |var: &str, default: &str| match env::var_os(var) {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => home.join(default),
        };
        let opencode = root("XDG_DATA_HOME", ".local/share").join("opencode");
        // It may be a whole path too.
        let database = env::var_os("OPENCODE_DB").filter(|name| !name.is_empty());
        let qwen = match env::var_os("QWEN_RUNTIME_DIR").filter(|d| !d.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => root("QWEN_HOME", ".qwen"),
        };
        let cline = match env::var_os("CLINE_DB_DATA_DIR").filter(|d| !d.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => match env::var_os("CLINE_DATA_DIR").filter(|d| !d.is_empty()) {
                Some(dir) => PathBuf::from(dir).join("db"),
                None => root("CLINE_DIR", ".cline").join("data").join("db"),
            },
        }
        .join("sessions.db");
        let goose = match env::var_os("GOOSE_PATH_ROOT")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
        {
            Some(dir) => dir.join("data"),
            None if cfg!(windows) => env::var_os("APPDATA")
                .map(PathBuf::from)
                .filter(|d| d.is_absolute())
                .unwrap_or_else(|| home.join("AppData").join("Roaming"))
                .join("Block")
                .join("goose")
                .join("data"),
            None => env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|d| d.is_absolute())
                .unwrap_or_else(|| home.join(".local/share"))
                .join("goose"),
        }
        .join("sessions")
        .join("sessions.db");
        let kilo_dir = root("XDG_DATA_HOME", ".local/share").join("kilo");
        let kilo = match env::var_os("KILO_DB").filter(|v| !v.is_empty()) {
            Some(v) if v == ":memory:" => PathBuf::new(),
            Some(v) => kilo_dir.join(v),
            None => kilo_dir.join("kilo.db"),
        };
        let crush = match env::var_os("CRUSH_GLOBAL_DATA").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None if cfg!(windows) => env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .filter(|v| !v.as_os_str().is_empty())
                .unwrap_or_else(|| home.join("AppData/Local"))
                .join("crush"),
            None => root("XDG_DATA_HOME", ".local/share").join("crush"),
        }
        .join("projects.json");
        let kiro_data = if cfg!(target_os = "macos") {
            home.join("Library/Application Support/kiro-cli")
        } else if cfg!(windows) {
            env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .filter(|v| !v.as_os_str().is_empty())
                .unwrap_or_else(|| home.join("AppData/Local"))
                .join("kiro-cli")
        } else {
            root("XDG_DATA_HOME", ".local/share").join("kiro-cli")
        };
        let kiro_sessions = root("KIRO_HOME", ".kiro").join("sessions/cli");
        let pi = match env::var_os("PI_CODING_AGENT_SESSION_DIR").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => root("PI_CODING_AGENT_DIR", ".pi/agent").join("sessions"),
        };
        let droid = root("FACTORY_HOME_OVERRIDE", "")
            .join(".factory")
            .join("sessions");
        let vibe_home = root("VIBE_HOME", ".vibe");
        let vibe = match env::var_os("VIBE_SESSION_LOGGING__SAVE_DIR").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => vibe_save_dir(&vibe_home),
        };
        let hermes = match env::var_os("HERMES_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None if cfg!(windows) => env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .filter(|v| !v.as_os_str().is_empty())
                .unwrap_or_else(|| home.join("AppData/Local"))
                .join("hermes"),
            None => home.join(".hermes"),
        }
        .join("state.db");
        Some(Self {
            claude: root("CLAUDE_CONFIG_DIR", ".claude"),
            codex: root("CODEX_HOME", ".codex"),
            agy: home.join(".gemini").join("antigravity-cli"),
            kimi: root("KIMI_CODE_HOME", ".kimi-code"),
            copilot: root("COPILOT_HOME", ".copilot"),
            opencode: opencode.join(database.unwrap_or_else(|| "opencode.db".into())),
            cursor: home.join(".cursor"),
            qwen,
            cline,
            goose,
            kilo,
            crush,
            kiro_data,
            kiro_sessions,
            pi,
            omp: home.join(".omp/agent/sessions"),
            grok: root("GROK_HOME", ".grok"),
            droid,
            vibe,
            hermes,
        })
    }
}

/// Reads `[session_logging] save_dir` from Vibe's `config.toml` without a TOML dependency.
fn vibe_save_dir(vibe_home: &Path) -> PathBuf {
    let default = vibe_home.join("logs/session");
    let Ok(text) = fs::read_to_string(vibe_home.join("config.toml")) else {
        return default;
    };
    let mut in_section = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_section = trimmed == "[session_logging]";
        } else if in_section
            && let Some((key, val)) = trimmed.split_once('=')
            && key.trim() == "save_dir"
        {
            let val = val.trim().trim_matches(['"', '\'']);
            if !val.is_empty() {
                return PathBuf::from(val);
            }
        }
    }
    default
}

/// The slow part: your messages and whatever the quick list could not see.
pub fn load(session: &Session) -> Details {
    match session.agent {
        Agent::Claude => claude::load(session),
        Agent::Codex => codex::load(session),
        Agent::Agy => agy::load(session),
        Agent::Kimi => kimi::load(session),
        Agent::Copilot => copilot::load(session),
        Agent::OpenCode | Agent::Kilo => opencode::load(session),
        Agent::Cursor => cursor::load(session),
        Agent::Qwen => qwen::load(session),
        Agent::Cline => cline::load(session),
        Agent::Goose => goose::load(session),
        Agent::Crush => crush::load(session),
        Agent::Kiro => kiro::load(session),
        Agent::Pi | Agent::Omp => pi::load(session),
        Agent::Grok => grok::load(session),
        Agent::Droid => droid::load(session),
        Agent::Vibe => vibe::load(session),
        Agent::Hermes => hermes::load(session),
    }
}

/// Whether the agent will go on with this session by itself, although it says that it has nothing to
/// do. That ends together with its program.
pub fn is_waiting(session: &Session) -> bool {
    match session.agent {
        Agent::Claude => claude::is_waiting(session),
        Agent::Codex => codex::is_waiting(session),
        _ => false,
    }
}

/// The files and folders of a session, to delete them. The first one is the most likely to be
/// in use. An error is a message for you.
pub fn files(session: &Session, roots: &Roots) -> Result<Vec<PathBuf>, String> {
    let mut files = match session.agent {
        Agent::Claude => claude::files(session),
        Agent::Codex => codex::files(&roots.codex, &session.id),
        Agent::Agy => agy::files(&roots.agy, &session.id),
        // Everything is in a folder with the name of the session.
        Agent::Kimi | Agent::Copilot => {
            let mut dirs = session.logs.iter().flat_map(|log| log.path.ancestors());
            let dir = dirs.find(|dir| file_name(dir) == session.id);
            dir.map(Path::to_owned).into_iter().collect()
        }
        Agent::OpenCode => {
            return Err(format!(
                "OpenCode keeps all sessions in one database, so there are no files to delete.\n\
                To delete it there: opencode session delete {}",
                session.id
            ));
        }
        Agent::Cursor => cursor::files(&roots.cursor, session),
        Agent::Qwen => session.logs.iter().map(|log| log.path.clone()).collect(),
        Agent::Cline => {
            return Err(
                "Cline keeps all sessions in one database, so there are no files to delete."
                    .to_owned(),
            );
        }
        Agent::Goose => {
            return Err(
                "Goose keeps all sessions in one database, so there are no files to delete."
                    .to_owned(),
            );
        }
        Agent::Kilo => {
            return Err(
                "Kilo keeps all sessions in one database, so there are no files to delete."
                    .to_owned(),
            );
        }
        Agent::Crush => {
            return Err(
                "Crush keeps all sessions in a project database, so there are no files to delete."
                    .to_owned(),
            );
        }
        Agent::Kiro => kiro::files(&roots.kiro_data, session)?,
        Agent::Pi | Agent::Omp => session.logs.iter().map(|log| log.path.clone()).collect(),
        Agent::Grok | Agent::Vibe => session
            .logs
            .iter()
            .filter_map(|log| log.path.parent().map(Path::to_owned))
            .collect(),
        Agent::Droid => droid::files(session),
        Agent::Hermes => {
            return Err(
                "Hermes keeps all sessions in one database, so there are no files to delete."
                    .to_owned(),
            );
        }
    };
    files.retain(|file| file.exists());
    match files.is_empty() {
        true => Err("the files of this session are already gone".to_owned()),
        false => Ok(files),
    }
}

/// Does the same work for many items in all threads of the processor. The results come in any order.
pub fn at_once<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = thread::available_parallelism()
        .map_or(1, NonZero::get)
        .min(items.len());
    if threads <= 1 {
        return items.iter().map(work).collect();
    }
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut results = Vec::new();
        while let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
            results.push(work(item));
        }
        results
    };
    thread::scope(|scope| {
        let workers: Vec<_> = (1..threads).map(|_| scope.spawn(worker)).collect();
        let mut results = worker();
        for worker in workers {
            results.extend(worker.join().expect("a reading thread"));
        }
        results
    })
}

/// Lines of a `.jsonl` or `.jsonl.zst` file.
struct Lines {
    input: Box<dyn Read>,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    done: bool,
}

impl Lines {
    fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let input: Box<dyn Read> = if path.extension().is_some_and(|e| e == "zst") {
            Box::new(zstd::Decoder::new(file)?)
        } else {
            Box::new(file)
        };
        Ok(Self::new(input))
    }

    fn new(input: Box<dyn Read>) -> Self {
        Self {
            input,
            buf: vec![0; FIRST_READ],
            start: 0,
            end: 0,
            done: false,
        }
    }

    /// The next line without its line break. A read error ends the file: a log may be cut short.
    fn next_line(&mut self) -> Option<&[u8]> {
        let mut searched = 0;
        let len = loop {
            let unread = &self.buf[self.start..self.end];
            if let Some(i) = kernels::find_byte(&unread[searched..], b'\n') {
                break searched + i;
            }
            searched = unread.len();
            if self.done {
                if searched == 0 {
                    return None;
                }
                break searched;
            }
            self.fill();
        };
        let line = self.start..self.start + len;
        self.start = (line.end + 1).min(self.end);
        Some(&self.buf[line])
    }

    fn fill(&mut self) {
        let is_first = self.end == 0;
        if !is_first && self.buf.len() < NEXT_READS {
            self.buf.resize(NEXT_READS, 0);
        }
        self.buf.copy_within(self.start..self.end, 0);
        self.end -= self.start;
        self.start = 0;
        if self.end == self.buf.len() {
            self.buf.resize(self.buf.len() * 2, 0);
        }
        match self.input.read(&mut self.buf[self.end..]) {
            Ok(0) => self.done = true,
            Ok(n) => self.end += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => self.done = true,
        }
    }
}

/// Whole lines from the end of an uncompressed log.
fn tail(path: &Path) -> Vec<u8> {
    end(path, TAIL_BYTES)
}

pub fn end(path: &Path, limit: u64) -> Vec<u8> {
    let read = || -> io::Result<Vec<u8>> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let from = len.saturating_sub(limit);
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::with_capacity(len.min(limit) as usize + 1);
        file.read_to_end(&mut bytes)?;
        if from > 0 {
            // The first line is cut.
            let end = kernels::find_byte(&bytes, b'\n').map_or(bytes.len(), |i| i + 1);
            bytes.drain(..end);
        }
        Ok(bytes)
    };
    read().unwrap_or_default()
}

/// Opens a database of an agent for reading.
fn database(file: &Path) -> Option<Connection> {
    let mut changes = file.as_os_str().to_owned();
    changes.push("-wal");
    // Nobody has a database open if there is no log of changes next to it, and even for reading
    // SQLite would create one and leave it there. It does not if it is told that nothing changes.
    let is_quiet = !Path::new(&changes).exists();
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(uri(file, is_quiet)?, flags).ok()
}

/// `C:\my files\a.db` → `file:///C:/my files/a.db`. <https://sqlite.org/uri.html>
fn uri(file: &Path, is_quiet: bool) -> Option<String> {
    let mut path = file.to_str()?.replace('%', "%25");
    path = path.replace('?', "%3f").replace('#', "%23");
    if cfg!(windows) {
        path = path.replace('\\', "/");
    }
    let root = if path.starts_with('/') { "" } else { "/" };
    let options = if is_quiet { "?immutable=1" } else { "" };
    Some(format!("file://{root}{path}{options}"))
}

/// Unknown or broken lines are skipped: log formats change between versions.
fn parse(line: &[u8]) -> Option<Value> {
    serde_json::from_slice(line).ok()
}

fn contains(line: &[u8], needle: &str) -> bool {
    kernels::find_substr(line, needle.as_bytes()).is_some()
}

fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
}

fn file_name(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

fn modified(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(UNIX_EPOCH)
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// Text of a message stored as a string or as a list of blocks.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(open)?;
    Some(rest.split_once(close)?.0)
}

/// A message without control characters, `None` if nothing is left.
fn clean(text: &str) -> Option<String> {
    let text: String = text
        .trim()
        .chars()
        .filter(|&c| !c.is_control() || c == '\n' || c == '\t')
        .collect();
    (!text.is_empty()).then_some(text)
}

/// A title: one line of limited length, `None` if nothing is left.
fn title(text: &str) -> Option<String> {
    let line: String = text
        .split_whitespace()
        .flat_map(|word| word.chars().chain([' ']))
        .filter(|c| !c.is_control())
        .take(TITLE_CHARS)
        .collect();
    let line = line.trim_end();
    (!line.is_empty()).then(|| line.to_owned())
}

/// Lists column names of a SQLite table.
fn table_columns(db: &Connection, table: &str) -> Option<HashSet<String>> {
    let mut stmt = db.prepare(&format!("PRAGMA table_info({table})")).ok()?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1)).ok()?;
    rows.collect::<rusqlite::Result<_>>().ok()
}

/// Parses ISO-8601 timestamps (`Z`, `+HH:MM`/`-HH:MM`, or SQLite `YYYY-MM-DD HH:MM:SS` UTC).
fn parse_iso_time(text: &str) -> Option<SystemTime> {
    let text = text.trim();
    let number = |from: usize, to: usize| text.get(from..to)?.parse::<u64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let sep = text.as_bytes().get(10).copied()?;
    if !matches!(sep, b'T' | b't' | b' ') {
        return None;
    }
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if year < 1970
        || !(1..=12).contains(&month)
        || day == 0
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut rest = text.get(19..)?;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        rest = &after_dot[digits..];
    }
    let offset_secs: i64 = if rest.is_empty() || matches!(rest, "Z" | "z") {
        0
    } else {
        let sign = match rest.as_bytes().first()? {
            b'+' => 1_i64,
            b'-' => -1_i64,
            _ => return None,
        };
        let tz = &rest[1..];
        let (oh, om) = if let Some((h, m)) = tz.split_once(':') {
            (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?)
        } else if tz.len() == 4 {
            (tz[..2].parse::<i64>().ok()?, tz[2..].parse::<i64>().ok()?)
        } else if tz.len() == 2 {
            (tz.parse::<i64>().ok()?, 0)
        } else {
            return None;
        };
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    };
    let (y, m) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + day - 1 - 719_468;
    let seconds = ((days * 24 + hour) * 60 + minute) * 60 + second;
    let utc = (seconds as i64).checked_sub(offset_secs)?;
    (utc >= 0).then(|| UNIX_EPOCH + Duration::from_secs(utc as u64))
}

/// `2026-12-24T13:38:05.123Z`, to the second. The agents write only UTC.
fn time(text: &str) -> Option<SystemTime> {
    let number = |from: usize, to: usize| text.get(from..to)?.parse::<u64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if !text.ends_with('Z') || year < 1970 || !(1..=12).contains(&month) || day == 0 {
        return None;
    }
    // Years start in March here, so a leap day is the last day of a year.
    let (y, m) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + day - 1 - 719_468;
    let seconds = ((days * 24 + hour) * 60 + minute) * 60 + second;
    Some(UNIX_EPOCH + Duration::from_secs(seconds))
}

/// The sessions of one agent, as if they had never been listed before.
#[cfg(test)]
fn list_once(
    list: fn(&Path, &mut memory::Known, bool) -> Vec<memory::Found>,
    root: &Path,
) -> Vec<Session> {
    let found = list(root, &mut memory::Known::default(), true);
    found.into_iter().map(|found| found.session).collect()
}

/// The folders of the agents in a home folder.
#[cfg(test)]
pub fn roots(home: &Path) -> Roots {
    Roots {
        claude: home.join(".claude"),
        codex: home.join(".codex"),
        agy: home.join(".gemini/antigravity-cli"),
        kimi: home.join(".kimi-code"),
        copilot: home.join(".copilot"),
        opencode: home.join(".local/share/opencode/opencode.db"),
        cursor: home.join(".cursor"),
        qwen: home.join(".qwen"),
        cline: home.join(".cline/data/db/sessions.db"),
        goose: home.join(".local/share/goose/sessions/sessions.db"),
        kilo: home.join(".local/share/kilo/kilo.db"),
        crush: home.join(".local/share/crush/projects.json"),
        kiro_data: home.join(".local/share/kiro-cli"),
        kiro_sessions: home.join(".kiro/sessions/cli"),
        pi: home.join(".pi/agent/sessions"),
        omp: home.join(".omp/agent/sessions"),
        grok: home.join(".grok"),
        droid: home.join(".factory/sessions"),
        vibe: home.join(".vibe/logs/session"),
        hermes: home.join(".hermes/state.db"),
    }
}

/// Made-up sessions for tests.
#[cfg(test)]
pub fn fixture(dir: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/home")
        .join(dir)
}

/// A folder that an agent has written with slashes, as this system writes it.
#[cfg(test)]
pub fn local(folder: &str) -> String {
    match cfg!(windows) {
        true => folder.replace('/', "\\"),
        false => folder.to_owned(),
    }
}

/// A made-up program: some lines for the shell of the system. An old one is replaced.
#[cfg(test)]
pub fn script(dir: &TempDir, name: &str, lines: &str) -> PathBuf {
    #[cfg(windows)]
    let (file, text) = (
        dir.0.join(format!("{name}.cmd")),
        format!("@echo off\n{lines}\n").replace('\n', "\r\n"),
    );
    #[cfg(unix)]
    let (file, text) = (dir.0.join(name), format!("#!/bin/sh\n{lines}\n"));
    crate::system::tests::put_program(&file, text.as_bytes());
    file
}

/// A folder that is removed after the test.
#[cfg(test)]
pub struct TempDir(pub PathBuf);

#[cfg(test)]
impl TempDir {
    pub fn new(name: &str) -> Self {
        // On macOS the usual one has a long path, and that of a socket may have only 104 bytes.
        let all = match cfg!(target_os = "macos") {
            true => PathBuf::from("/tmp"),
            false => env::temp_dir(),
        };
        let dir = all.join(format!("simplepicker-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

#[cfg(test)]
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives a few bytes at a time.
    struct Slow(io::Cursor<Vec<u8>>, usize);

    impl Read for Slow {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(self.1);
            self.0.read(&mut buf[..n])
        }
    }

    fn lines(mut lines: Lines) -> Vec<String> {
        let mut all = Vec::new();
        while let Some(line) = lines.next_line() {
            all.push(String::from_utf8(line.to_vec()).unwrap());
        }
        all
    }

    #[test]
    fn splits_lines_wherever_the_reads_end() {
        let long = "x".repeat(200_000);
        for (text, expected) in [
            (String::new(), vec![]),
            ("\n".into(), vec![""]),
            ("a\n\nb".into(), vec!["a", "", "b"]),
            (format!("a\n{long}\nb\n"), vec!["a", &long, "b"]),
        ] {
            for step in [1, 7, 65_536] {
                let input = Slow(io::Cursor::new(text.clone().into_bytes()), step);
                assert_eq!(lines(Lines::new(Box::new(input))), expected);
            }
        }
    }

    #[test]
    fn reads_what_is_left_of_a_damaged_packed_log() {
        let dir = TempDir::new("damaged");
        let path = dir.0.join("log.jsonl.zst");
        let text: String = (0..50_000).map(|n| format!("line {n}\n")).collect();
        let packed = zstd::encode_all(text.as_bytes(), 3).unwrap();

        fs::write(&path, &packed).unwrap();
        assert_eq!(lines(Lines::open(&path).unwrap()).len(), 50_000);

        fs::write(&path, &packed[..packed.len() / 2]).unwrap();
        assert!(lines(Lines::open(&path).unwrap()).len() < 50_000);
    }

    #[test]
    fn tail_starts_with_a_whole_record() {
        let dir = TempDir::new("tail");
        let path = dir.0.join("log.jsonl");
        let text: String = (0..20_000).map(|n| format!("{{\"n\":{n}}}\n")).collect();
        fs::write(&path, text).unwrap();

        let tail = |path: &Path| -> Vec<_> {
            tail(path)
                .split(|&b| b == b'\n')
                .filter_map(parse)
                .collect()
        };
        assert!(super::tail(&path).starts_with(b"{\"n\":"));
        let rows = tail(&path);
        let first = rows[0]["n"].as_u64().unwrap();
        assert!(first > 0);
        assert_eq!(rows.len() as u64, 20_000 - first);
        assert!(tail(&dir.0.join("missing.jsonl")).is_empty());
    }

    #[test]
    fn opens_databases_with_any_name() {
        let dir = TempDir::new("database");
        for name in ["a.db", "my 50% #1 мережі.db"] {
            let file = dir.0.join(name);
            assert!(database(&file).is_none());
            let db = Connection::open(&file).unwrap();
            db.execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (7)")
                .unwrap();
            for journal in ["delete", "wal"] {
                db.pragma_update(None, "journal_mode", journal).unwrap();
                let read = database(&file).unwrap();
                let value = read.query_row("SELECT a FROM t", [], |row| row.get(0));
                assert_eq!(value, Ok(7));
                assert!(read.execute_batch("DELETE FROM t").is_err());
            }
        }
        if cfg!(windows) {
            let uri = |path| uri(Path::new(path), true).unwrap();
            assert_eq!(uri(r"C:\a\b?.db"), "file:///C:/a/b%3f.db?immutable=1");
            assert_eq!(uri(r"\\server\a.db"), "file:////server/a.db?immutable=1");
        }
    }

    #[test]
    fn reads_utc_time() {
        let seconds = |text| time(text).map(|t| t.duration_since(UNIX_EPOCH).unwrap().as_secs());
        assert_eq!(seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(seconds("2000-02-29T12:00:00Z"), Some(951_825_600));
        assert_eq!(seconds("2026-12-24T13:38:05.123Z"), Some(1_798_119_485));
        assert_eq!(seconds("2027-03-01T00:00:00Z"), Some(1_803_859_200));
        for bad in [
            "",
            "unknown",
            "2026-12-24T13:38:05+02:00",
            "2026-13-01T00:00:00Z",
        ] {
            assert_eq!(seconds(bad), None, "{bad}");
        }
    }

    #[test]
    fn makes_a_safe_one_line_title() {
        assert_eq!(
            title("  two\n\tlines \u{1b}[31mred  ").as_deref(),
            Some("two lines [31mred")
        );
        assert_eq!(title(" \n "), None);
        assert_eq!(title(&"ж".repeat(1000)).unwrap().chars().count(), 200);
    }

    fn copy(from: &Path, to: &Path, more: &str) {
        fs::create_dir_all(to).unwrap();
        for path in entries(from) {
            let to = to.join(file_name(&path));
            if path.is_dir() {
                copy(&path, &to, more);
            } else {
                let mut text = fs::read_to_string(&path).unwrap();
                if to.extension().unwrap() == "jsonl" {
                    text.push_str(more);
                }
                fs::write(to, text).unwrap();
            }
        }
    }

    fn list(roots: &Roots) -> Vec<Session> {
        let found = memory::Memory::default().list(roots, true);
        found.into_iter().map(|found| found.session).collect()
    }

    /// Everything that is known about the sessions after all is read, except when they were
    /// active: the copies of the logs are new.
    fn known(home: &Path) -> Vec<(Session, Vec<String>)> {
        let mut known: Vec<_> = list(&roots(home))
            .into_iter()
            .map(|mut session| {
                let details = load(&session);
                session.refine(&details);
                (session, details.prompts)
            })
            .collect();
        known.sort_by(|(a, _), (b, _)| a.id.cmp(&b.id));
        known
    }

    /// What a power cut leaves at the end of a log: half of a record or zeros.
    fn cuts() -> [String; 3] {
        let zeros = |n| "\0".repeat(n);
        let half = r#"{"type":"user","timestamp":"2026-12-25T14:35"#.to_owned();
        // The last one is longer than what the quick list reads.
        [half, zeros(700), zeros(100_000)]
    }

    #[test]
    fn a_power_cut_takes_only_the_last_record() {
        let whole = known(&fixture(""));
        // After it the agents start a new line. This is a message for each of them.
        let next = r#"
{"type":"user","message":{"content":"after the cut"},"origin":{"kind":"human"}}
{"ordinal":999,"type":"event_msg","payload":{"item":{"type":"UserMessage","content":[{"type":"text","text":"after the cut"}]}}}
{"type":"USER_INPUT","content":"<USER_REQUEST>after the cut</USER_REQUEST>"}
{"type":"turn.prompt","input":[{"type":"text","text":"after the cut"}],"origin":{"kind":"user"}}
{"type":"user.message","data":{"content":"after the cut"}}
"#;
        for (n, cut) in cuts().iter().enumerate() {
            let dir = TempDir::new(&format!("cut-{n}"));
            copy(&fixture(""), &dir.0, cut);
            let left = known(&dir.0);
            assert_eq!(left.len(), whole.len());
            for ((left, prompts), (whole, expected)) in left.iter().zip(&whole) {
                assert_eq!(prompts, expected);
                assert_eq!(
                    (&left.id, &left.title, &left.cwd),
                    (&whole.id, &whole.title, &whole.cwd)
                );
            }

            let dir = TempDir::new(&format!("cut-next-{n}"));
            copy(&fixture(""), &dir.0, &format!("{cut}{next}"));
            let all = known(&dir.0);
            for (session, prompts) in &whole {
                let (_, now) = all.iter().find(|(s, _)| s.id == session.id).unwrap();
                assert_eq!(now[..prompts.len()], prompts[..]);
                assert_eq!(now[prompts.len()..], ["after the cut"]);
            }
        }
    }

    #[test]
    fn a_wiped_file_takes_only_its_own_session() {
        fn files(dir: &Path) -> Vec<PathBuf> {
            let inside = |path: PathBuf| match path.is_dir() {
                true => files(&path),
                false => vec![path],
            };
            entries(dir).flat_map(inside).collect()
        }
        let dir = TempDir::new("wiped");
        copy(&fixture(""), &dir.0, "");
        let whole = known(&dir.0);
        for file in files(&dir.0) {
            let text = fs::read(&file).unwrap();
            for left in [vec![0; text.len()], Vec::new()] {
                fs::write(&file, left).unwrap();
                let now = known(&dir.0);
                // Some agents keep a session in a folder of its own, with a description next to the log.
                let is_own = |s: &Session| {
                    s.logs.iter().any(|log| log.path == file)
                        || file.iter().any(|dir| dir == s.id.as_str())
                };
                let others = |s: &Session| !is_own(s);
                for (session, prompts) in whole.iter().filter(|(s, _)| others(s)) {
                    let same = now.iter().find(|(s, _)| s.id == session.id);
                    let (_, now) =
                        same.unwrap_or_else(|| panic!("{} without {file:?}", session.id));
                    assert_eq!(now, prompts);
                }
            }
            fs::write(&file, text).unwrap();
        }
    }

    #[test]
    fn survives_broken_records() {
        let broken = r#"
null
[]
"text"
{"type":5}
{"type":"user"}
{"type":"user","message":"text"}
{"type":"user","message":{"content":[5,null,{"text":7}]},"origin":[]}
{"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt"}}
{"type":"ai-title"}
{"id":7,"thread_name":[]}
{"type":"session_meta","payload":"text"}
{"type":"turn_context","payload":[]}
{"type":"event_msg","payload":{"item":{"type":"UserMessage","content":{}}}}
{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":null}}
{"type":"USER_INPUT","content":{}}
{"type":"USER_INPUT","content":"<USER_REQUEST></USER_REQUEST>"}
{"type":"turn.prompt"}
{"type":"turn.prompt","input":7,"origin":{"kind":"user"}}
{"type":"turn.steer","input":[],"origin":{"kind":"skill_activation","trigger":"user-slash"}}
{"type":"user.message"}
{"type":"user.message","data":{"content":[]}}
{"type":"user","message":{"content":"cut"#;
        let dir = TempDir::new("broken");
        copy(&fixture(""), &dir.0, broken);
        let all = |home: &Path| -> Vec<_> {
            let quick = list(&roots(home));
            let mut all: Vec<_> = quick
                .iter()
                .map(|s| (s.id.clone(), s.title.clone(), load(s).prompts))
                .collect();
            all.sort();
            all
        };
        assert_eq!(all(&dir.0), all(&fixture("")));
    }

    #[test]
    fn missing_agents_give_an_empty_list() {
        assert!(list(&roots(&fixture("nowhere"))).is_empty());
    }

    #[test]
    fn knows_the_files_of_each_session() {
        let dir = TempDir::new("files");
        copy(&fixture(""), &dir.0, "");
        let roots = roots(&dir.0);
        let sessions = list(&roots);
        assert_eq!(sessions.len(), 12);
        // The rest of what agy keeps about a conversation, and a packed copy of a log of Codex.
        let agy = "a9000000-0000-4000-8000-000000000001";
        let more = [
            format!("conversations/{agy}.db"),
            format!("conversations/{agy}.db-wal"),
            format!("annotations/{agy}.pbtxt"),
            format!("presence/{agy}.lock"),
        ];
        for file in &more {
            let file = roots.agy.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
        }
        let codex = "01a20000-0000-7000-8000-00000000000";
        let packed = format!("sessions/2026/12/10/rollout-2026-12-10T09-00-00-{codex}1.jsonl.zst");
        fs::write(roots.codex.join(&packed), "").unwrap();

        let of = |agent: Agent, id: &str| -> Vec<String> {
            let mut sessions = sessions.iter();
            let session = sessions.find(|s| (s.agent, s.id.as_str()) == (agent, id));
            let files = files(session.unwrap(), &roots).unwrap();
            let mut files: Vec<_> = files
                .iter()
                .map(|file| file.strip_prefix(&dir.0).unwrap().to_str().unwrap())
                .map(|file| file.replace('\\', "/"))
                .collect();
            files[1..].sort();
            files
        };
        let claude = "c1a0de00-0000-4000-8000-00000000000";
        let folder = ".claude/projects/C--dev-simplePicker";
        assert_eq!(
            of(Agent::Claude, &format!("{claude}1")),
            [
                format!("{folder}/{claude}1.jsonl"),
                format!("{folder}/{claude}1")
            ]
        );
        // This one has no subagents.
        assert_eq!(
            of(Agent::Claude, &format!("{claude}2")),
            [format!(".claude/projects/C--dev-shop-api/{claude}2.jsonl")]
        );
        let mut all = of(Agent::Codex, &format!("{codex}1"));
        all.sort();
        assert_eq!(
            all,
            [
                format!(".codex/{}", packed.trim_end_matches(".zst")),
                format!(".codex/{packed}"),
                format!(
                    ".codex/sessions/2026/12/12/rollout-2026-12-12T09-00-00-{codex}1_{codex}9.jsonl"
                ),
                // Its subagent.
                format!(".codex/sessions/2026/12/16/rollout-2026-12-16T09-00-00-{codex}4.jsonl"),
            ]
        );
        let root = ".gemini/antigravity-cli";
        let [db, wal, notes, lock] = more.map(|file| format!("{root}/{file}"));
        assert_eq!(
            of(Agent::Agy, agy),
            [db, notes, format!("{root}/brain/{agy}"), wal, lock]
        );
        let kimi = "session_c1b0de00-0000-4000-8000-000000000001";
        assert_eq!(
            of(Agent::Kimi, kimi),
            [format!(
                ".kimi-code/sessions/wd_simplepicker_0a1b2c3d4e5f/{kimi}"
            )]
        );
        let copilot = "c0b0de00-0000-4000-8000-000000000001";
        assert_eq!(
            of(Agent::Copilot, copilot),
            [format!(".copilot/session-state/{copilot}")]
        );
    }

    #[test]
    fn each_session_can_be_deleted_alone() {
        let whole = known(&fixture(""));
        for (n, (session, _)) in whole.iter().enumerate() {
            let dir = TempDir::new(&format!("alone-{n}"));
            copy(&fixture(""), &dir.0, "");
            let roots = roots(&dir.0);
            let copied = list(&roots);
            let copied = copied.iter().find(|s| s.id == session.id).unwrap();
            for file in files(copied, &roots).unwrap() {
                match file.is_dir() {
                    true => fs::remove_dir_all(file).unwrap(),
                    false => fs::remove_file(file).unwrap(),
                }
            }
            let ids = |all: &[(Session, Vec<String>)]| -> Vec<_> {
                all.iter()
                    .map(|(s, prompts)| (s.id.clone(), prompts.clone()))
                    .collect()
            };
            let mut expected = ids(&whole);
            expected.remove(n);
            assert_eq!(ids(&known(&dir.0)), expected);
            // There is nothing more to delete.
            assert!(files(copied, &roots).is_err());
        }
    }

    /// What has been listed before must not change what is listed now.
    #[test]
    fn remembers_nothing_that_is_out_of_date() {
        let sorted = |mut found: Vec<memory::Found>| {
            found.sort_by(|a, b| a.session.id.cmp(&b.session.id));
            found
        };
        let dir = TempDir::new("up-to-date");
        copy(&fixture(""), &dir.0, "");
        let roots = roots(&dir.0);
        let mut memory = memory::Memory::default();
        let mut check = |sessions| {
            let now = sorted(memory.list(&roots, false));
            assert_eq!(now.len(), sessions);
            assert_eq!(now, sorted(memory::Memory::default().list(&roots, true)));
            now
        };
        let before = check(12);
        assert_eq!(check(12), before);

        let append = |file: PathBuf, text: &str| {
            let text = fs::read_to_string(&file).unwrap_or_default() + text + "\n";
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        // The names of Codex sessions and what is known about conversations of agy are in files
        // of their own.
        let codex = before.iter().find(|f| f.session.agent == Agent::Codex);
        let id = &codex.unwrap().session.id;
        let name = format!(r#"{{"id":"{id}","thread_name":"another name"}}"#);
        append(roots.codex.join("session_index.jsonl"), &name);
        let now = check(12);
        assert!(now.iter().any(|f| f.session.title == "another name"));
        fs::remove_file(roots.agy.join("cache/conversation_metadata.json")).unwrap();
        assert_ne!(check(12), now);

        // A chat that is started: first there is only a folder, then a log without messages.
        let id = "c1a0de00-0000-4000-8000-0000000000ff";
        let log = roots.claude.join(format!("projects/C--dev-new/{id}.jsonl"));
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        check(12);
        append(log.clone(), r#"{"type":"mode","cwd":"C:\\dev\\new"}"#);
        check(12);
        let message = r#"{"type":"user","message":{"content":"hello"},"cwd":"C:\\dev\\new"}"#;
        append(log.clone(), message);
        let now = check(13);
        assert!(now.iter().any(|f| f.session.title == "hello"));
        // A later message does not change the title, but the log is not the same.
        append(log.clone(), message);
        assert_ne!(check(13), now);
        fs::remove_file(log).unwrap();
        check(12);
    }
}
