//! Holds the agent of one chat. The holder is a small process without a window: the agent goes on
//! while its chat is not on the screen, and can finish its work after simplePicker is closed.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, ErrorKind, PipeReader, Read, Write};
use std::os::windows::io::{AsHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{self, Child, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use std::{env, thread};

use crate::console::{self, Console, Size};
use crate::session::{self, Agent, Status};
use crate::sources::Roots;
use crate::sources::memory::Memory;
use crate::terminal::Asked;
use crate::{launch, status};

/// The first argument of a holder.
pub const ARGUMENT: &str = "--hold";
/// How long the console has to draw the last lines after the agent has ended.
const LAST_LINES: Duration = Duration::from_millis(300);
/// An agent notices a new size sooner than this.
const A_MOMENT: Duration = Duration::from_millis(50);
/// How often a chat that is left alone is checked while it is working. Three times as often if it
/// seems to be idle.
const CHECK_EVERY: Duration = Duration::from_secs(6);
/// An agent that works keeps drawing. If nothing else is known, after such a silence it is idle.
const SILENCE: Duration = Duration::from_secs(10);

/// What simplePicker and a holder tell each other.
#[derive(Debug, PartialEq)]
pub enum Message {
    // From simplePicker.
    /// Keys and everything else that comes from the terminal. It consists of whole sequences.
    Input(Vec<u8>),
    Size(Size),
    /// The chat comes to a screen of this size.
    Show(Size),
    Hide,
    // From the holder.
    /// The agent has started. This is the process of its console, see `console::host`.
    Started(u32),
    /// What the terminal is to show.
    Picture(Vec<u8>),
    /// After it there are no pictures until the chat is shown.
    Hidden,
    /// The last one. If something went wrong, with a message for you.
    Ended(String),
}

impl Message {
    /// The kind, the length of the rest and the rest.
    pub fn send(self, pipe: &mut impl Write) -> io::Result<()> {
        let number = |number: u32| number.to_le_bytes().to_vec();
        let size = |(width, height): Size| number(u32::from(width) | u32::from(height) << 16);
        let (kind, data) = match self {
            Self::Size(new) => (0, size(new)),
            Self::Show(new) => (1, size(new)),
            Self::Started(host) => (2, number(host)),
            Self::Hide => (3, Vec::new()),
            Self::Hidden => (4, Vec::new()),
            Self::Input(data) => (5, data),
            Self::Picture(data) => (6, data),
            Self::Ended(text) => (7, text.into_bytes()),
        };
        let mut message = vec![kind];
        message.extend(number(data.len() as u32));
        message.extend(data);
        pipe.write_all(&message)
    }

    pub fn receive(pipe: &mut impl Read) -> io::Result<Self> {
        let mut head = [0; 5];
        pipe.read_exact(&mut head)?;
        let [kind, len @ ..] = head;
        let mut data = vec![0; u32::from_le_bytes(len) as usize];
        pipe.read_exact(&mut data)?;
        let number = || match *data {
            [a, b, c, d] => Ok(u32::from_le_bytes([a, b, c, d])),
            _ => Err(io::Error::from(ErrorKind::InvalidData)),
        };
        let size = || number().map(|size| (size as u16, (size >> 16) as u16));
        Ok(match kind {
            0 => Self::Size(size()?),
            1 => Self::Show(size()?),
            2 => Self::Started(number()?),
            3 => Self::Hide,
            4 => Self::Hidden,
            5 => Self::Input(data),
            6 => Self::Picture(data),
            7 => Self::Ended(String::from_utf8_lossy(&data).into_owned()),
            _ => return Err(ErrorKind::InvalidData.into()),
        })
    }
}

/// Starts an agent in a holder of its own. The holder speaks to the standard input and output.
pub fn start(
    agent: Agent,
    id: Option<&str>,
    command: &launch::Command,
    (width, height): Size,
) -> io::Result<Child> {
    const DETACHED_PROCESS: u32 = 8;
    let program = console::this_program().ok_or(ErrorKind::NotFound)?;
    process::Command::new(program)
        .args([ARGUMENT, agent.name(), id.unwrap_or_default()])
        .args([width.to_string(), height.to_string()])
        .arg(console::host_program().unwrap_or_default())
        .arg(&command.program)
        .args(&command.args)
        .current_dir(&command.folder)
        // Windows Terminal shows all colors, but does not say so.
        .env("COLORTERM", "truecolor")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS)
        .spawn()
}

/// What a holder is started with.
struct Order {
    agent: Agent,
    /// Unknown for a new chat.
    id: Option<String>,
    size: Size,
    // See `Console::new`.
    host: Option<PathBuf>,
    copies: Option<PathBuf>,
    program: PathBuf,
    args: Vec<OsString>,
}

impl Order {
    fn new(mut args: impl Iterator<Item = OsString>) -> Option<Self> {
        let mut text = || args.next()?.into_string().ok();
        let agent = text()?;
        let agent = status::AGENTS.into_iter().find(|a| a.name() == agent)?;
        let id = text()?;
        let size = (text()?.parse().ok()?, text()?.parse().ok()?);
        let host = args.next()?;
        Some(Self {
            agent,
            id: (!id.is_empty()).then_some(id),
            size,
            host: (!host.is_empty()).then(|| host.into()),
            copies: console::copies(),
            program: args.next()?.into(),
            args: args.collect(),
        })
    }
}

/// The whole life of a holder. `args` come after `ARGUMENT`.
pub fn run(args: impl Iterator<Item = OsString>) -> Result<(), String> {
    let order = Order::new(args).ok_or("only simplePicker itself uses this argument")?;
    let pipes = || {
        let (orders, news) = (io::stdin(), io::stdout());
        // Otherwise the console would get them too and keep them open after the holder has ended.
        console::inherit(&orders, false)?;
        console::inherit(&news, false)?;
        // Without the buffers of the standard ones.
        let orders = orders.as_handle().try_clone_to_owned()?;
        let news = news.as_handle().try_clone_to_owned()?;
        io::Result::Ok((orders.into(), news.into()))
    };
    let (orders, news) = pipes().map_err(|e| e.to_string())?;
    let roots = Roots::from_env();
    hold(&order, orders, news, roots.as_ref(), CHECK_EVERY);
    Ok(())
}

/// The chat as its threads share it.
struct Chat {
    /// `None` when it is closed.
    console: Mutex<Option<Console>>,
    /// The process of the console, if it is known.
    host: OnceLock<u32>,
    /// What is typed for the agent. It consists of whole sequences: the console takes a part of
    /// one for a key.
    input: Sender<Vec<u8>>,
    view: Mutex<View>,
}

/// The way from the agent to the terminal.
struct View {
    news: File,
    is_shown: bool,
    asked: Asked,
    last_picture: Instant,
}

impl View {
    /// This fails only when simplePicker is closed, and then nobody wants to know.
    fn tell(&mut self, message: Message) {
        let _ = message.send(&mut self.news);
    }
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs the agent. Returns when it has ended and simplePicker has let go of the chat.
fn hold(order: &Order, orders: File, mut news: File, roots: Option<&Roots>, check_every: Duration) {
    let name = order.program.file_stem().unwrap_or_default().display();
    let start = || {
        let (keys, input) = io::pipe()?;
        let (picture, output) = io::pipe()?;
        let (host, copies) = (order.host.as_deref(), order.copies.as_deref());
        let console = Console::new(order.size, host, copies, &keys, &output)?;
        let agent = console.start(&order.program, &order.args)?;
        io::Result::Ok((console, agent, input, picture))
    };
    let (console, agent, input, picture) = match start() {
        Ok(started) => started,
        Err(e) => {
            let _ = Message::Ended(format!("cannot start {name}: {e}")).send(&mut news);
            return;
        }
    };
    let (typed, to_type) = mpsc::channel();
    // The console may not read this for a while, and nobody else should have to wait for that.
    thread::spawn(move || type_in(OwnedHandle::from(input).into(), &to_type));
    let chat = &Chat {
        console: Mutex::new(Some(console)),
        host: OnceLock::new(),
        input: typed,
        view: Mutex::new(View {
            news,
            is_shown: true,
            asked: Asked::default(),
            last_picture: Instant::now(),
        }),
    };
    let (drawing, is_drawn) = mpsc::channel::<()>();
    let (running, has_ended) = mpsc::channel::<()>();
    thread::scope(|scope| {
        scope.spawn(move || {
            chat.draw(picture);
            drop(drawing);
        });
        let name = name.to_string();
        scope.spawn(move || {
            // It takes a moment until this is known.
            let mut pause = Duration::from_millis(10);
            while agent.wait(Some(pause)).is_none() {
                if let Some(host) = agent.host() {
                    chat.host.get_or_init(|| host);
                    lock(&chat.view).tell(Message::Started(host));
                    break;
                }
                pause = (pause * 2).min(Duration::from_secs(1));
            }
            let status = agent.wait(None).unwrap_or_default();
            drop(running);
            // Whatever else runs in this console ends too, but nobody has to wait for that.
            drop(lock(&chat.console).take());
            let _ = is_drawn.recv_timeout(LAST_LINES);
            let mut view = lock(&chat.view);
            let message = how(&name, status, view.is_shown);
            view.is_shown = false;
            view.tell(Message::Ended(message));
        });
        chat.obey(orders, order.size);
        chat.finish(order, roots, &has_ended, check_every);
    });
}

/// The console reads 4 KB at once. So that it does not get only a part of a sequence, it has to have
/// read everything before there is more.
fn type_in(mut pipe: File, input: &Receiver<Vec<u8>>) {
    for piece in input {
        // This fails only when the agent has ended.
        let _ = pipe.write_all(&piece).and_then(|()| pipe.sync_all());
    }
}

impl Chat {
    /// This cannot fail: the other end is there as long as the chat.
    fn type_in(&self, input: Vec<u8>) {
        let _ = self.input.send(input);
    }

    fn resize(&self, size: Size) {
        if let Some(console) = &mut *lock(&self.console) {
            // If this fails, the agent only stays as it is.
            let _ = console.resize(size);
        }
    }

    /// Passes on what the agent draws until it has ended.
    fn draw(&self, mut picture: PipeReader) {
        let mut data = vec![0; 64 * 1024];
        while let Ok(len @ 1..) = picture.read(&mut data) {
            let mut view = lock(&self.view);
            view.last_picture = Instant::now();
            let answers = view.asked.see(&data[..len]);
            if view.is_shown {
                view.tell(Message::Picture(data[..len].to_vec()));
            } else if !answers.is_empty() {
                self.type_in(answers);
            }
        }
    }

    /// Does what it is told until simplePicker is closed or does not need the chat any more.
    fn obey(&self, mut orders: File, mut size: Size) {
        // Agents can see whether their window has the focus.
        const FOCUS: &[u8] = b"\x1b[I";
        const NO_FOCUS: &[u8] = b"\x1b[O";
        while let Ok(order) = Message::receive(&mut orders) {
            match order {
                Message::Input(input) => self.type_in(input),
                Message::Size(new) => {
                    size = new;
                    self.resize(size);
                }
                Message::Show(new) => {
                    // An agent draws everything again only if the size changes. While the chat is
                    // hidden, nobody else has to answer the questions of the console.
                    if new == size {
                        self.resize((new.0 + 1, new.1));
                        thread::sleep(A_MOMENT);
                    }
                    let mut view = lock(&self.view);
                    let again = view.asked.again();
                    view.tell(Message::Picture(again));
                    view.is_shown = true;
                    drop(view);
                    self.type_in(FOCUS.to_vec());
                    size = new;
                    self.resize(size);
                }
                Message::Hide => {
                    let mut view = lock(&self.view);
                    view.is_shown = false;
                    view.tell(Message::Hidden);
                    drop(view);
                    self.type_in(NO_FOCUS.to_vec());
                    // So that it changes again when the chat is shown.
                    size.0 = size.0.saturating_sub(1).max(1);
                    self.resize(size);
                }
                // The others go the other way.
                _ => {}
            }
        }
        lock(&self.view).is_shown = false;
    }

    /// Nobody will see this chat any more. The agent may finish what it is doing, then its console
    /// is closed.
    fn finish(
        &self,
        order: &Order,
        roots: Option<&Roots>,
        has_ended: &Receiver<()>,
        check_every: Duration,
    ) {
        let mut memory = Memory::default();
        let mut pause = Duration::ZERO;
        let mut times_idle = 0;
        // Twice, because the agent may be just about to begin.
        while times_idle < 2 {
            if has_ended.recv_timeout(pause) != Err(RecvTimeoutError::Timeout) {
                return;
            }
            let is_busy = roots.is_some_and(|roots| self.is_busy(order, roots, &mut memory));
            (pause, times_idle) = match is_busy {
                true => (check_every, 0),
                false => (check_every / 3, times_idle + 1),
            };
        }
        drop(lock(&self.console).take());
    }

    /// Whether the agent is working. An agent that waits for you is not.
    fn is_busy(&self, order: &Order, roots: &Roots, memory: &mut Memory) -> bool {
        let report = status::ask(order.agent, roots);
        // By now it may have another session than at the start, for example after `/clear`.
        let mut in_this_folder = |id: &str| {
            let folder = env::current_dir().map(|folder| session::comparable(&folder));
            memory.list(roots, false).iter().any(|found| {
                let session = &found.session;
                let is_same = session.agent == order.agent && session.id == id;
                is_same && folder.as_ref().ok() == Some(&session::comparable(&session.cwd))
            })
        };
        let is_working = report.open.iter().any(|(id, open)| {
            open.status == Some(Status::Working)
                && match open.process.map(console::host) {
                    Some(host) => host.is_some() && host.as_ref() == self.host.get(),
                    None => order.id.as_ref() == Some(id) || in_this_folder(id),
                }
        });
        is_working || !report.answered && lock(&self.view).last_picture.elapsed() < SILENCE
    }
}

/// What to tell you about how the agent has ended.
fn how(name: &str, status: ExitStatus, is_shown: bool) -> String {
    match (status.success(), is_shown) {
        (true, _) => String::new(),
        (_, true) => format!("{name} ended with {status}. Quit to see what it has printed."),
        (_, false) => format!("{name} ended with {status}."),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rusqlite::Connection;

    use super::*;
    use crate::sources::{self, TempDir};
    use crate::terminal::RESET;

    #[test]
    fn understands_its_own_messages() {
        use Message::{Ended, Hidden, Hide, Input, Picture, Show, Size, Started};
        let mut sent = Vec::new();
        let messages = || {
            [
                Input(b"\x1b[1;2u\0".to_vec()),
                Size((300, 1)),
                Show((80, 25)),
                Hide,
                Started(u32::MAX - 1),
                Picture(vec![b'x'; 70_000]),
                Hidden,
                Ended("привіт".to_owned()),
                Ended(String::new()),
            ]
        };
        for message in messages() {
            message.send(&mut sent).unwrap();
        }
        let mut sent = sent.as_slice();
        for message in messages() {
            assert_eq!(Message::receive(&mut sent).unwrap(), message);
        }
        // The other side is gone.
        assert!(Message::receive(&mut sent).is_err());
        let unknown = [99, 0, 0, 0, 0];
        assert!(Message::receive(&mut unknown.as_slice()).is_err());
    }

    #[test]
    fn knows_what_it_is_started_with() {
        let order = |args: &str| Order::new(args.split(' ').map(OsString::from));
        let first = order("codex 1-2 120 30 C:\\host.exe codex.cmd resume 1-2").unwrap();
        assert_eq!((first.agent, first.size), (Agent::Codex, (120, 30)));
        assert_eq!(first.id.as_deref(), Some("1-2"));
        assert_eq!(first.host, Some("C:\\host.exe".into()));
        assert_eq!(first.program, PathBuf::from("codex.cmd"));
        assert_eq!(first.args, ["resume", "1-2"]);
        let new = order("claude  80 25  claude.exe").unwrap();
        assert_eq!((new.id, new.host, new.args.len()), (None, None, 0));
        for wrong in [
            "",
            "codex",
            "cat 1 80 25  cat",
            "agy 1 80 x  agy",
            "agy 1 80 25 ",
        ] {
            assert!(order(wrong).is_none(), "{wrong:?}");
        }
    }

    /// The other end of a holder that runs in this process.
    struct Held {
        orders: Option<File>,
        news: PipeReader,
        holder: thread::JoinHandle<()>,
        /// See `Message::Started`.
        host: u32,
    }

    impl Held {
        /// The agent is a script, its folder is also the home folder.
        fn new(dir: &TempDir, script: &str, id: &str) -> Self {
            let program = dir.0.join("agent.cmd");
            fs::write(&program, format!("@echo off\r\n{script}")).unwrap();
            Self::with(dir, program, id)
        }

        fn with(dir: &TempDir, program: PathBuf, id: &str) -> Self {
            let (from_here, orders) = io::pipe().unwrap();
            let (news, to_here) = io::pipe().unwrap();
            let order = Order {
                agent: Agent::Agy,
                id: Some(id.to_owned()),
                size: (60, 10),
                host: None,
                copies: None,
                program,
                args: Vec::new(),
            };
            let roots = sources::roots(&dir.0);
            let [orders, from_here, to_here] = [
                OwnedHandle::from(orders),
                OwnedHandle::from(from_here),
                OwnedHandle::from(to_here),
            ]
            .map(File::from);
            let holder = thread::spawn(move || {
                let often = Duration::from_millis(50);
                hold(&order, from_here, to_here, Some(&roots), often);
            });
            Self {
                orders: Some(orders),
                news,
                holder,
                host: 0,
            }
        }

        fn order(&mut self, order: Message) {
            order.send(self.orders.as_mut().unwrap()).unwrap();
        }

        fn hear(&mut self) -> Message {
            loop {
                match Message::receive(&mut self.news).unwrap() {
                    Message::Started(host) => self.host = host,
                    other => return other,
                }
            }
        }

        /// Everything that is drawn until this text is there.
        fn see(&mut self, text: &str) -> String {
            let mut seen = Vec::new();
            loop {
                match self.hear() {
                    Message::Picture(picture) => seen.extend(picture),
                    other => panic!("{other:?}"),
                }
                let seen = String::from_utf8_lossy(&seen);
                if seen.contains(text) {
                    return seen.into_owned();
                }
            }
        }

        /// How the agent has ended.
        fn end(mut self) -> String {
            loop {
                if let Message::Ended(message) = self.hear() {
                    drop(self.orders);
                    self.holder.join().unwrap();
                    return message;
                }
            }
        }
    }

    /// Repeats what is typed, also in a file.
    const ECHO: &str = ":next\r\nset line=\r\nset /p line=\r\necho [%line%]\r\n\
        echo [%line%]>>\"%~dp0seen\"\r\n\
        if not \"%line%\"==\"end\" goto next\r\nexit /b 7\r\n";

    #[test]
    fn the_agent_goes_on_while_its_chat_is_hidden() {
        let dir = TempDir::new("hold-hide");
        let mut held = Held::new(&dir, ECHO, "one");
        held.order(Message::Input(b"one\r".to_vec()));
        held.see("[one]");
        assert_ne!(held.host, 0);
        held.order(Message::Hide);
        while held.hear() != Message::Hidden {}
        held.order(Message::Input(b"two\r".to_vec()));
        let start = Instant::now();
        while !fs::read_to_string(dir.0.join("seen"))
            .unwrap()
            .contains("[two]")
        {
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(5));
        }
        held.order(Message::Show((60, 10)));
        let seen = held.see("[two]");
        // Nothing was told about it before.
        assert!(seen.starts_with(RESET), "{seen:?}");
        assert!(seen.contains("[one]"), "{seen:?}");
        held.order(Message::Input(b"end\r".to_vec()));
        assert_eq!(
            held.end(),
            "agent ended with exit code: 7. Quit to see what it has printed."
        );
    }

    #[test]
    fn tells_how_the_agent_has_ended() {
        let dir = TempDir::new("hold-end");
        assert_eq!(Held::new(&dir, "exit /b 0\r\n", "one").end(), "");
        // Nobody has seen what it has printed.
        let mut held = Held::new(&dir, ECHO, "one");
        held.order(Message::Hide);
        held.order(Message::Input(b"end\r".to_vec()));
        assert_eq!(held.end(), "agent ended with exit code: 7.");
        let error = Held::with(&dir, dir.0.join("gone.exe"), "one").end();
        assert!(error.starts_with("cannot start gone: "), "{error}");
    }

    #[test]
    fn a_working_agent_may_finish_without_simplepicker() {
        let dir = TempDir::new("hold-finish");
        let root = sources::roots(&dir.0).agy;
        let locks = root.join("presence");
        fs::create_dir_all(&locks).unwrap();
        let db = Connection::open(root.join("conversation_summaries.db")).unwrap();
        db.execute_batch(include_str!("../tests/fixtures/agy.sql"))
            .unwrap();
        let window = |id: &str| {
            let lock = File::create(locks.join(format!("{id}.lock"))).unwrap();
            lock.lock().unwrap();
            lock
        };
        // Neither one that waits for you nor one that has nothing to do is left alone.
        for (id, is_working) in [("works", true), ("asks", false), ("idle", false)] {
            let window = window(id);
            let mut held = Held::new(&dir, ECHO, id);
            held.order(Message::Input(b"one\r".to_vec()));
            held.see("[one]");
            let start = Instant::now();
            held.orders = None;
            if is_working {
                thread::sleep(Duration::from_millis(500));
                assert!(!held.holder.is_finished());
            }
            // Its work is done.
            drop(window);
            held.holder.join().unwrap();
            assert!(start.elapsed() < Duration::from_secs(8), "{id}");
        }
    }
}
