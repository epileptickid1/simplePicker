//! The screen and the keys. The look and the behavior follow the mock-up linked in PLAN.md.

use std::array;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io;
use std::mem;
use std::ops::Range;
use std::panic;
use std::path::{self, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use ratatui::DefaultTerminal;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::terminal::{self, EndSynchronizedUpdate, EnterAlternateScreen};
use ratatui::crossterm::{execute, style::ResetColor};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use crate::art::Picture;
use crate::chat::{self, Chat, New, Typed, Visits};
use crate::session::{Agent, Log, Session, Status, comparable};
use crate::sources::memory::{Found, Memory};
use crate::sources::{self, Roots};
use crate::status::{self, Open, Report};
use crate::system::bell::Bell;
use crate::system::stage::{self, Stage};
use crate::system::{console, trash};
use crate::terminal::{Held, HotKey, Input, Key, Press, Said, hot_key};
use crate::theme::{self, Theme};
use crate::update::{self, Version};
use crate::{launch, search, slide};

const TABS: [(&str, Option<Status>); 5] = [
    ("All", None),
    ("Needs you", Some(Status::NeedsYou)),
    ("Working", Some(Status::Working)),
    ("Ready", Some(Status::Ready)),
    ("Inactive", Some(Status::Inactive)),
];
const AGENTS: [Option<Agent>; Agent::ALL.len() + 1] = [
    None,
    Some(Agent::Claude),
    Some(Agent::Codex),
    Some(Agent::Agy),
    Some(Agent::Kimi),
    Some(Agent::Copilot),
    Some(Agent::OpenCode),
    Some(Agent::Cursor),
    Some(Agent::Qwen),
    Some(Agent::Cline),
    Some(Agent::Goose),
    Some(Agent::Kilo),
    Some(Agent::Crush),
    Some(Agent::Kiro),
    Some(Agent::Pi),
    Some(Agent::Omp),
    Some(Agent::Grok),
    Some(Agent::Droid),
    Some(Agent::Vibe),
    Some(Agent::Hermes),
];
const PAGE: usize = 10;
/// Narrower windows have no preview.
const PREVIEW_FROM: u16 = 90;
/// Everything on the screen except the list.
const OTHER_ROWS: u16 = 8;
/// Codex keeps a session open for a minute after its last window is closed. A little more,
/// because closing takes time too.
const CODEX_KEEPS: Duration = Duration::from_secs(70);

/// How often the logs are looked at.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// How often also those that have been quiet for long.
const LOOK_AT_ALL_EVERY: Duration = Duration::from_secs(10);
/// After a session is read, it is not read again for this many times as long as it took:
/// an agent writes to its log all the time, and some logs are large.
const REST: u32 = 200;
/// Sessions that were active within this time do not change places.
const CALM: Duration = Duration::from_secs(5 * 60);

/// After an Enter that opens a chat, the agent gets keys when nothing has been pressed for this
/// long: the second of two quick Enters is not for it.
const QUIET: Duration = Duration::from_millis(300);
/// But it does not wait longer than this.
const QUIET_AT_MOST: Duration = Duration::from_secs(1);
/// The parts of an escape sequence come together. After this long, what has come is all of it.
const AT_ONCE: Duration = Duration::from_millis(50);
const CHECKING_AGAIN: &str = "Checking once more that this session is not open…\nEsc: cancel";
/// This many chats have a number, one for each digit.
const NUMBERS: u8 = 10;

/// Shows the picker and the chats that are chosen until you leave it.
/// The terminal is back to normal afterwards.
pub fn run(roots: Roots) -> io::Result<()> {
    let here = env::current_dir()?;
    let (sender, news) = mpsc::channel();
    let bell = Arc::new(Bell::new()?);
    let tell = {
        let bell = bell.clone();
        move |report| {
            // This fails only when the picker is closed.
            let _ = sender.send(report);
            bell.ring();
        }
    };
    let failed = tell.clone();
    let result = ratatui::try_init().and_then(|mut terminal| {
        // The hook of ratatui restores the terminal. If another thread fails,
        // this one is still drawing and shows what has happened.
        let hook = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if thread::current().name() == Some("main") {
                chat::write(stage::NO_LIST.as_bytes());
                hook(info);
            } else {
                failed(News::Failed(info.to_string()));
            }
        }));
        let mut app = App::new(here, roots.clone());
        app.theme_file = theme::file();
        app.color_mode = theme::color_mode();
        app.theme = match app.color_mode {
            theme::ColorMode::TrueColor => app
                .theme_file
                .as_deref()
                .map_or(&theme::THEMES[0], theme::load),
            theme::ColorMode::Basic => &theme::BASIC,
            theme::ColorMode::Monochrome => &theme::MONOCHROME,
        };
        let memory = Arc::default();
        chat::write(stage::LIST.as_bytes());
        loop {
            app.reading = true;
            app.round += 1;
            let following = follow(&roots, &memory, &tell);
            let watching = watch(&roots, app.round, &tell);
            let ask = |agent| {
                let mut agents = status::AGENTS.iter().zip(&watching);
                if let Some((_, orders)) = agents.find(|(known, _)| **known == agent) {
                    // This fails only if the thread has failed, and then there is a message.
                    let _ = orders.send(());
                }
            };
            let Some(choice) = app.run(&mut terminal, &news, &bell, ask)? else {
                return Ok(());
            };
            // While a chat has the terminal, nobody sees the list.
            drop((following, watching));
            let stage = Stage::new(&bell);
            if let Choice::Open(key) | Choice::Switch(key) = choice {
                // What the agent draws has to wait until the list is away.
                let _screen = io::stdout().lock();
                app.show(key)?;
                slide::away(terminal.backend_mut())?;
            }
            // What is pressed right after the Enter that opens a chat is not for the agent.
            let mut quiet = Some(Quiet::new(app.enter_is_down, Instant::now()));
            let mut next = match choice {
                Choice::New(new) => {
                    stage.clear();
                    app.begin(*new, &tell)?
                }
                Choice::Open(key) => Some(key),
                Choice::Switch(key) => {
                    quiet = None;
                    Some(key)
                }
            };
            while let Some(key) = next {
                next = app.on_screen(key, quiet.take(), &news, &bell)?;
            }
            app.came_back();
            stage.give_back_keys();
            app.leave_out(&bell.take()?.text);
            if mem::take(&mut app.slides) {
                let mut list = Buffer::empty(terminal.size()?.into());
                app.draw(&mut list);
                slide::back(terminal.backend_mut(), &list, || bell.is_pressed())?;
            }
            drop(stage);
            execute!(io::stdout(), ResetColor, EnterAlternateScreen)?;
            chat::write(stage::LIST.as_bytes());
            // This clears it. `clear` would also ask where the cursor is, and on Linux the answer
            // comes in between the keys.
            terminal.resize(terminal.size()?.into())?;
            terminal.draw(|frame| app.draw(frame.buffer_mut()))?;
            execute!(io::stdout(), EndSynchronizedUpdate)?;
        }
    });
    chat::write(stage::NO_LIST.as_bytes());
    // Nothing more can be done if this fails.
    let _ = ratatui::try_restore();
    result
}

/// Finds out when the keys that are pressed right after an Enter are over.
struct Quiet {
    enter_is_down: bool,
    last_key: Instant,
    end: Instant,
}

impl Quiet {
    fn new(enter_is_down: bool, now: Instant) -> Self {
        Self {
            enter_is_down,
            last_key: now,
            end: now + QUIET_AT_MOST,
        }
    }

    fn see(&mut self, key: Key, now: Instant) {
        if key.is_enter {
            self.enter_is_down = key.is_down;
        }
        if key.is_down {
            self.last_key = now;
        }
    }

    /// A key that is held down is repeated only after a while, so it has to be let go of.
    fn is_over(&self, now: Instant) -> bool {
        now >= match self.enter_is_down {
            true => self.end,
            false => self.end.min(self.last_key + QUIET),
        }
    }
}

/// What the background threads report.
enum News {
    /// All sessions, before your messages in them are read.
    List(Vec<Item>),
    /// A session that is new or has changed.
    Read(Box<Item>),
    Gone(Id),
    /// Everything that was there at the beginning of the round is read.
    End,
    /// The round it was asked in, see `App::round`.
    Statuses(usize, Agent, Report),
    /// The last statuses of this agent in this round are the answer to `Action::Ask`.
    Asked(usize, Agent),
    /// See `Chat::key`.
    Chat(usize, chat::Event),
    /// See `update::look`.
    Update(Version),
    Failed(String),
}

/// Asks the agents for statuses until the returned values are dropped.
fn watch(
    roots: &Roots,
    round: usize,
    tell: &(impl Fn(News) + Clone + Send + 'static),
) -> [Sender<()>; status::AGENTS.len()] {
    status::AGENTS.map(|agent| {
        let (watching, stop) = mpsc::channel();
        let (roots, tell) = (roots.clone(), tell.clone());
        thread::spawn(move || {
            let tell = |report, is_ordered| {
                tell(News::Statuses(round, agent, report));
                if is_ordered {
                    tell(News::Asked(round, agent));
                }
            };
            status::watch(agent, &roots, &stop, tell);
        });
        watching
    })
}

/// Reads the sessions and then everything that changes in them until the returned value is dropped.
fn follow(
    roots: &Roots,
    memory: &Arc<Mutex<Told>>,
    tell: &(impl Fn(News) + Clone + Send + Sync + 'static),
) -> Sender<()> {
    let (following, stop) = mpsc::channel::<()>();
    let (roots, memory, tell) = (roots.clone(), memory.clone(), tell.clone());
    thread::spawn(move || {
        // The thread of the last round may still be busy. If it has failed, what it has not
        // told is read again.
        let mut told = memory.lock().unwrap_or_else(PoisonError::into_inner);
        let mut last_full: Option<Instant> = None;
        loop {
            let now = Instant::now();
            let all = last_full.is_none_or(|at| now.duration_since(at) >= LOOK_AT_ALL_EVERY);
            told.look(&roots, all, &tell);
            if last_full.is_none() {
                tell(News::End);
                crate::give_memory_back();
            }
            if told.next_update.is_none_or(|at| now >= at) {
                told.next_update = Some(now + update::LOOK_EVERY);
                let tell = tell.clone();
                // A download takes a while, and most of the time there is nothing to do.
                thread::spawn(move || update::look().map(|version| tell(News::Update(version))));
            }
            if all {
                last_full = Some(now);
            }
            if stop.recv_timeout(LOOK_EVERY) != Err(RecvTimeoutError::Timeout) {
                return;
            }
        }
    });
    following
}

/// What the picker already knows about the sessions.
#[derive(Default)]
struct Told {
    memory: Memory,
    /// Also when a session may be read again.
    sessions: HashMap<Id, (Found, Instant)>,
    /// When to look for a new version of simplePicker.
    next_update: Option<Instant>,
}

impl Told {
    /// Looks at the logs and tells what is new. The first time the list comes at once,
    /// and then each session with your messages.
    fn look(&mut self, roots: &Roots, all: bool, tell: &(impl Fn(News) + Sync)) {
        let found = self.memory.list(roots, all);
        if self.sessions.is_empty() && !found.is_empty() {
            let items = found.iter().map(|f| Item::new(f.session.clone(), None));
            tell(News::List(items.collect()));
        }
        let ids: HashSet<_> = found.iter().map(|f| id(&f.session)).collect();
        self.sessions.retain(|id, _| {
            let is_there = ids.contains(id);
            if !is_there {
                tell(News::Gone(id.clone()));
            }
            is_there
        });

        let now = Instant::now();
        let is_new = |found: &Found| {
            let told = self.sessions.get(&id(&found.session));
            told.is_none_or(|(told, rest)| told != found && now >= *rest)
        };
        let new: Vec<_> = found.into_iter().filter(is_new).collect();
        let read = sources::at_once(&new, |found| {
            let started = Instant::now();
            let details = sources::load(&found.session);
            let mut session = found.session.clone();
            session.refine(&details);
            tell(News::Read(Box::new(Item::new(
                session,
                Some(details.prompts),
            ))));
            let rest = Instant::now() + started.elapsed() * REST;
            (id(&found.session), (found.clone(), rest))
        });
        self.sessions.extend(read);
    }
}

type Id = (Agent, String);

fn id(session: &Session) -> Id {
    (session.agent, session.id.clone())
}

struct Item {
    session: Session,
    /// Your messages, oldest first. `None` until they are read.
    prompts: Option<Vec<String>>,
    /// Everything the search looks at, folded.
    text: Vec<u8>,
    project: String,
    /// The folder in a form that can be compared.
    folder: String,
    /// It is a chat whose session has no log yet.
    is_new_chat: bool,
}

impl Item {
    fn new(session: Session, prompts: Option<Vec<String>>) -> Self {
        let project = match session.cwd.file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            // A drive like `D:\` or no folder at all.
            None if session.cwd.as_os_str().is_empty() => "(no folder)".to_owned(),
            None => session.cwd.display().to_string(),
        };
        let mut text = format!("{}\n{project}", session.title);
        for prompt in prompts.iter().flatten() {
            text.push('\n');
            text.push_str(prompt);
        }
        Self {
            text: search::fold(&text),
            folder: comparable(&session.cwd),
            project,
            prompts,
            session,
            is_new_chat: false,
        }
    }

    fn new_chat(chat: &Chat) -> Self {
        let session = Session {
            agent: chat.agent,
            id: chat.id.clone(),
            title: "new chat".to_owned(),
            cwd: chat.folder.clone(),
            branch: None,
            updated: chat.opened,
            logs: Vec::new(),
        };
        Self {
            is_new_chat: true,
            ..Self::new(session, None)
        }
    }

    fn id(&self) -> Id {
        id(&self.session)
    }
}

enum Row {
    /// The name of a group and a remark next to it.
    Project(String, String),
    /// A position in `App::shown`.
    Session(usize),
}

enum Action {
    Stay,
    Quit,
    Show(Choice),
    /// Asks this agent at once which sessions are open.
    Ask(Agent),
    /// The files of a session, see `sources::files`.
    Delete(Id, Vec<PathBuf>),
}

/// A chat that you want to see.
enum Choice {
    New(Box<New>),
    /// One that is open here, see `Chat::key`.
    Open(usize),
    /// The same with a hot key: after it you can type at once.
    Switch(usize),
}

/// What a key is for while a chat is on the screen.
enum Meaning<'a> {
    Nothing,
    Agent(&'a str),
    /// Returns to the list or goes to another chat.
    Leave(Option<usize>),
}

/// What you want to do with a session.
#[derive(Clone, Copy)]
enum Wish {
    Open,
    Delete,
    /// The same after you have confirmed it. Whether the agent has said once more what is open.
    DeleteNow(bool),
    /// Only the chat, its session stays.
    Close,
}

/// The line in which a new chat is prepared. It takes the place of the search.
struct NewChat {
    /// The path of the folder.
    typed: String,
    /// The place in the path where you type, in bytes.
    cursor: usize,
    /// The installed agents and their programs.
    agents: Vec<(Agent, PathBuf)>,
    /// A position in `agents`.
    agent: usize,
    /// The message asks whether to create the folder.
    asked: bool,
}

struct App {
    /// The folder the picker was started in.
    here: PathBuf,
    roots: Roots,
    theme: &'static Theme,
    color_mode: theme::ColorMode,
    /// Where the name of the theme is kept.
    theme_file: Option<PathBuf>,
    /// What is behind the list, if the theme has something.
    picture: Option<Picture>,
    items: Vec<Item>,
    /// The sessions are still being read.
    reading: bool,
    /// How many times the picker has appeared on the screen. Statuses from an earlier time
    /// are shown until there are new ones, but nothing is decided by them.
    round: usize,
    /// What the agents have said last and in which round.
    reports: HashMap<Agent, (usize, Report)>,

    query: String,
    agent: usize,
    only_here: bool,
    tab: usize,
    grouped: bool,

    // All of this follows from the fields above, see `refresh`.
    words: Vec<Vec<u8>>,
    other_layout: Option<String>,
    counts: [usize; TABS.len()],
    shown: Vec<usize>,
    rows: Vec<Row>,

    /// A position in `shown`.
    selected: usize,
    /// The first visible row.
    top: usize,
    message: Option<String>,
    /// The message asks whether to do this.
    asked: Option<(Wish, Id)>,
    /// It asks only because the agent has not said yet which sessions are open.
    checking: bool,
    enter_is_down: bool,
    new_chat: Option<NewChat>,
    /// When a session was deleted last.
    deleted: Option<Instant>,
    /// The version that starts next time, if it is not this one.
    update: Option<Version>,

    /// The chats that are open here, oldest first.
    chats: Vec<Chat>,
    /// How many there have been.
    opened: usize,
    /// The one that was on the screen last, see `Chat::key`.
    last_chat: Option<usize>,
    /// When the last chat left the screen for the list.
    left: Option<Instant>,
    /// It is still there for the terminal, and the list can push it away.
    slides: bool,
    held: Held,
    /// The Codex sessions that were open only here, after they were closed, and when it was.
    closed: HashMap<String, Instant>,
    /// The chats with these sessions, their last ones may be not known yet.
    ended: Vec<Visits>,
}

impl App {
    fn new(here: PathBuf, roots: Roots) -> Self {
        Self {
            here,
            roots,
            theme: &theme::THEMES[0],
            color_mode: theme::ColorMode::TrueColor,
            theme_file: None,
            picture: None,
            items: Vec::new(),
            reading: true,
            round: 0,
            reports: HashMap::new(),
            query: String::new(),
            agent: 0,
            only_here: false,
            tab: 0,
            grouped: true,
            words: Vec::new(),
            other_layout: None,
            counts: [0; TABS.len()],
            shown: Vec::new(),
            rows: Vec::new(),
            selected: 0,
            top: 0,
            message: None,
            asked: None,
            checking: false,
            enter_is_down: false,
            new_chat: None,
            deleted: None,
            update: None,
            chats: Vec::new(),
            opened: 0,
            last_chat: None,
            left: None,
            slides: false,
            held: Held::default(),
            closed: HashMap::new(),
            ended: Vec::new(),
        }
    }

    /// Shows the list until you quit or choose a chat.
    fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
        news: &Receiver<News>,
        bell: &Bell,
        ask: impl Fn(Agent),
    ) -> io::Result<Option<Choice>> {
        loop {
            terminal.draw(|frame| self.draw(frame.buffer_mut()))?;
            // The age of sessions changes even if nothing else does.
            let redraw = Instant::now() + Duration::from_secs(20);
            while !self.hear(news) && bell.is_empty()? {
                let left = redraw.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                bell.wait(left)?;
            }
            let mut action = self.go_on();
            // All keys at once: a held key must not lag behind.
            while matches!(action, Action::Stay)
                && let Some(press) = bell.next()?
            {
                action = match (self.hot_key(press), press.key) {
                    (Some(action), _) => action,
                    (None, Some(key)) if !self.is_late(press) => self.key(key),
                    _ => Action::Stay,
                };
            }
            match action {
                Action::Stay => {}
                Action::Quit => return Ok(None),
                Action::Show(choice) => {
                    // Nobody answers the question any more.
                    (self.message, self.asked) = (None, None);
                    if let Some(chat) = &mut self.new_chat {
                        chat.asked = false;
                    }
                    return Ok(Some(choice));
                }
                Action::Ask(agent) => ask(agent),
                Action::Delete(id, files) => {
                    self.forget(&id, files.len(), trash::recycle(&files));
                }
            }
        }
    }

    /// What a hot key does in the list. `None` if this is another key.
    fn hot_key(&mut self, press: Press) -> Option<Action> {
        let Press {
            place, modifiers, ..
        } = press;
        if press.is_down {
            let is_ctrl = modifiers == KeyModifiers::CONTROL;
            if let (true, Some(HotKey::Chat(number))) = (is_ctrl, hot_key(place, true, false)) {
                self.give_number(number);
                return Some(Action::Stay);
            }
            let alt = modifiers.contains(KeyModifiers::ALT);
            let others = modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SHIFT);
            let key = hot_key(place, alt, others)?;
            let is_new = self.held.press(place, Instant::now());
            let chat = is_new.then(|| self.chat_for(key)).flatten();
            let show = |chat| Action::Show(Choice::Switch(chat));
            return Some(chat.map_or(Action::Stay, show));
        }
        self.held.release(place);
        None
    }

    /// Whether this was meant for the last chat, but has come right after it: an answer of the
    /// terminal to the agent. Or, if the agent has ended, any key: the last of several quick Ctrl+C
    /// must not close the picker.
    fn is_late(&self, press: Press) -> bool {
        let has_ended = self.chat_for(HotKey::List).is_none();
        self.left.is_some_and(|at| at.elapsed() < QUIET) && (press.is_sent || has_ended)
    }

    /// The same for what has come before the list is back.
    fn leave_out(&mut self, text: &str) {
        self.left = Some(Instant::now());
        self.let_go(chat::parts(text));
    }

    /// Nobody gets these keys. But one that was held down may be let go of.
    fn let_go<'a>(&mut self, parts: impl Iterator<Item = Input<'a>>) {
        for part in parts {
            if let Input::Key(key, _) = part
                && !key.is_down
            {
                self.held.release(key.place);
            }
        }
    }

    /// The chat that this key brings to the screen from the list.
    fn chat_for(&self, key: HotKey) -> Option<usize> {
        let mut chats = self.chats.iter();
        let chat = chats.find(|chat| match key {
            HotKey::Chat(number) => chat.number == Some(number),
            HotKey::List => self.last_chat == Some(chat.key),
        });
        chat.map(|chat| chat.key)
    }

    /// Starts an agent. Returns the key of its chat.
    fn begin(
        &mut self,
        new: New,
        tell: &(impl Fn(News) + Clone + Send + 'static),
    ) -> io::Result<Option<usize>> {
        let (key, tell) = (self.opened, tell.clone());
        self.opened += 1;
        let tell = move |event| tell(News::Chat(key, event));
        let agent = new.agent.name();
        match Chat::open(key, new, terminal::size()?, tell) {
            Ok(chat) => {
                self.add_chat(chat);
                Ok(Some(key))
            }
            Err(e) => {
                self.message = Some(format!("cannot start {agent}: {e}"));
                Ok(None)
            }
        }
    }

    fn add_chat(&mut self, chat: Chat) {
        self.closed.remove(&chat.id);
        self.last_chat = Some(chat.key);
        self.chats.push(chat);
        self.number_chats();
    }

    /// Each chat keeps its number until it is closed.
    fn number_chats(&mut self) {
        let taken: Vec<_> = self.chats.iter().filter_map(|chat| chat.number).collect();
        let free = (1..=NUMBERS).filter(|number| !taken.contains(number));
        let without = self.chats.iter_mut().filter(|chat| chat.number.is_none());
        for (chat, number) in without.zip(free) {
            chat.number = Some(number);
        }
    }

    /// The selected chat gets this number. The one that has had it gets the number of this one.
    fn give_number(&mut self, number: u8) {
        (self.message, self.asked) = (None, None);
        let id = self.current().map(Item::id);
        let is_it = |chat: &Chat| Some((chat.agent, chat.id.clone())) == id;
        let Some(n) = self.chats.iter().position(is_it) else {
            let reason = "Only open chats have numbers. Enter opens this one.";
            self.message = Some(reason.to_owned());
            return;
        };
        let mut chats = self.chats.iter();
        let last = chats.position(|chat| chat.number == Some(number));
        let own = self.chats[n].number;
        if let Some(last) = last {
            self.chats[last].number = own;
        }
        self.chats[n].number = Some(number);
        self.number_chats();
    }

    /// Calls a chat to the screen before `on_screen`, if it is still there.
    fn show(&mut self, key: usize) -> io::Result<()> {
        let mut chats = self.chats.iter_mut();
        if let Some(chat) = chats.find(|chat| chat.key == key) {
            chat.show(terminal::size()?);
        }
        Ok(())
    }

    /// Gives the terminal to a chat until it ends or you leave it. Returns the chat that you have
    /// chosen instead of the list.
    fn on_screen(
        &mut self,
        key: usize,
        mut quiet: Option<Quiet>,
        news: &Receiver<News>,
        bell: &Bell,
    ) -> io::Result<Option<usize>> {
        const LONG: Duration = Duration::from_secs(60 * 60);
        self.last_chat = Some(key);
        // It stays selected in the list even if it ends now.
        self.select_last_chat();
        let mut size = terminal::size()?;
        let mut typed = Typed::default();
        let mut last_typed = Instant::now();
        loop {
            self.hear(news);
            let Some(n) = self.chats.iter().position(|chat| chat.key == key) else {
                // The agent has ended.
                return Ok(None);
            };
            // One that has just been opened is there from the beginning.
            if !self.chats[n].is_shown() {
                self.chats[n].show(size);
            }
            let taken = bell.take()?;
            if taken.is_size {
                size = terminal::size()?;
                self.chats[n].resize(size);
            }
            let now = Instant::now();
            if !taken.text.is_empty() {
                last_typed = now;
                typed.add(&taken.text);
            }
            let text = typed.take(now - last_typed >= AT_ONCE);
            let mut input = Vec::new();
            let mut parts = chat::parts(&text);
            while let Some(part) = parts.next() {
                match self.meaning(&part, key, &mut quiet, now) {
                    Meaning::Agent(text) => {
                        self.chats[n].draft.see(&part);
                        input.push(text);
                    }
                    Meaning::Nothing => {}
                    Meaning::Leave(next) => {
                        self.let_go(parts);
                        self.chats[n].type_in(&input);
                        self.chats[n].hide(bell)?;
                        self.slides = next.is_none() && self.chats[n].is_alternate();
                        return Ok(next);
                    }
                }
            }
            self.chats[n].type_in(&input);
            bell.wait(if typed.is_empty() { LONG } else { AT_ONCE })?;
        }
    }

    /// What to do with something that has come from the terminal while this chat is there.
    fn meaning<'a>(
        &mut self,
        part: &Input<'a>,
        chat: usize,
        quiet: &mut Option<Quiet>,
        now: Instant,
    ) -> Meaning<'a> {
        if quiet.as_ref().is_some_and(|quiet| quiet.is_over(now)) {
            *quiet = None;
        }
        let (key, text) = match *part {
            Input::Key(key, text) => (key, text),
            // Without its beginning it is a text and not an answer to the agent.
            Input::Other(text) if quiet.is_some() && !text.starts_with('\x1b') => {
                return Meaning::Nothing;
            }
            Input::Other(text) => return Meaning::Agent(text),
        };
        if !key.is_down {
            self.held.release(key.place);
        }
        if let Some(hot) = key.hot {
            if !key.is_down || !self.held.press(key.place, now) {
                return Meaning::Nothing;
            }
            return match (hot, self.chat_for(hot)) {
                (HotKey::List, _) => Meaning::Leave(None),
                (_, Some(next)) if next != chat => Meaning::Leave(Some(next)),
                _ => Meaning::Nothing,
            };
        }
        match quiet {
            Some(quiet) => {
                quiet.see(key, now);
                Meaning::Nothing
            }
            None => Meaning::Agent(text),
        }
    }

    /// Takes in what the background threads have found. Returns whether anything changed.
    fn hear(&mut self, news: &Receiver<News>) -> bool {
        let mut current = self.current().map(Item::id);
        let chat = current.as_ref().and_then(|id| self.chat(id));
        let chat = chat.map(|chat| chat.key);
        let was_reading = self.reading;
        let mut changed = false;
        for news in news.try_iter() {
            match news {
                News::Statuses(round, agent, mut report) => {
                    if round != self.round {
                        continue;
                    }
                    if agent == Agent::Codex && report.answered {
                        self.leave_out_closed(&mut report);
                    }
                    let same_report = self
                        .reports
                        .get(&agent)
                        .map_or(!report.answered && report.open.is_empty(), |(_, old)| {
                            *old == report
                        });
                    let new = (round, report);
                    if self.reports.get(&agent) == Some(&new) {
                        continue;
                    }
                    self.reports.insert(agent, new);
                    let recognized = self.recognize(agent);
                    let waiting =
                        self.checking && self.asked.as_ref().is_some_and(|(_, (a, _))| *a == agent);
                    let visible = !same_report
                        && (self.items.iter().any(|item| item.session.agent == agent)
                            || self.chats.iter().any(|chat| chat.agent == agent));
                    if !visible && !recognized && !waiting {
                        continue;
                    }
                }
                News::Asked(round, agent) => {
                    if round == self.round
                        && let Some((Wish::DeleteNow(is_checked), (asked, _))) = &mut self.asked
                        && *asked == agent
                    {
                        *is_checked = true;
                    }
                }
                News::List(items) => {
                    // The first session of all may be the one of a new chat.
                    items.iter().for_each(|item| self.see_new(&item.session));
                    self.items = items;
                }
                News::Read(item) => {
                    let id = item.id();
                    match self.items.iter_mut().find(|old| old.id() == id) {
                        Some(old) => *old = *item,
                        // Of those that are equally new it is the first.
                        None => {
                            self.see_new(&item.session);
                            self.items.insert(0, *item);
                        }
                    }
                }
                News::Gone(id) => self.items.retain(|item| item.id() != id),
                News::End => self.reading = false,
                News::Chat(key, event) => self.follow_chat(key, event),
                News::Update(version) => self.update = Some(version),
                News::Failed(reason) => {
                    self.reading = false;
                    // The first failure is the cause of the others.
                    self.message.get_or_insert(reason);
                }
            }
            changed = true;
        }
        if changed {
            self.place_chats();
            self.sort(was_reading);
            self.refresh();
            // The selection stays on its session even if the session has moved, and on its chat
            // even if that has got another session.
            if let Some(chat) = self.chats.iter().find(|open| Some(open.key) == chat) {
                current = Some((chat.agent, chat.id.clone()));
            }
            self.select_session(current.as_ref());
        }
        changed
    }

    /// If it is not in the list, the selection stays where it is.
    fn select_session(&mut self, id: Option<&Id>) {
        let is_it = |&i: &usize| Some(self.items[i].id()).as_ref() == id;
        let place = self.shown.iter().position(is_it);
        self.select(place.unwrap_or(self.selected));
    }

    /// The newest sessions go first. If it is not `exact`, those that are active now stay where
    /// they are: otherwise two working agents would change places all the time.
    fn sort(&mut self, exact: bool) {
        let now = SystemTime::now();
        self.items.sort_by_key(|item| {
            let updated = item.session.updated;
            let passed = now.duration_since(updated).unwrap_or_default();
            Reverse(match passed < CALM && !exact {
                true => now,
                false => updated,
            })
        });
    }

    /// The list is back on the screen, and the last chat is selected in it.
    fn came_back(&mut self) {
        // The agent had the keyboard when the key was let go of.
        self.enter_is_down = false;
        self.place_chats();
        self.refresh();
        self.select_last_chat();
    }

    fn select_last_chat(&mut self) {
        let mut chats = self.chats.iter();
        let last = chats.find(|chat| self.last_chat == Some(chat.key));
        let last = last.map(|chat| (chat.agent, chat.id.clone()));
        self.select_session(last.as_ref());
    }

    /// The chat with this session if it is open here.
    fn chat(&self, (agent, id): &Id) -> Option<&Chat> {
        let mut chats = self.chats.iter();
        chats.find(|chat| chat.agent == *agent && chat.id == *id)
    }

    fn follow_chat(&mut self, key: usize, event: chat::Event) {
        let Some(n) = self.chats.iter().position(|chat| chat.key == key) else {
            return;
        };
        match event {
            chat::Event::Started(host) => {
                self.chats[n].host = Some(host);
                self.recognize(self.chats[n].agent);
            }
            chat::Event::Hidden => {}
            chat::Event::Ended(message) => {
                let mut chat = self.chats.remove(n);
                chat.visits.end();
                self.number_chats();
                if !message.is_empty() {
                    // But a question that you are reading stays.
                    self.message.get_or_insert(message);
                }
                if chat.is_only_here {
                    self.close(chat.agent, &chat.id);
                    self.ended.push(chat.visits);
                }
            }
        }
    }

    /// A session that was open only here is closed.
    fn close(&mut self, agent: Agent, id: &str) {
        if agent == Agent::Codex {
            self.closed.insert(id.to_owned(), Instant::now());
        }
        // The last report still has it. But Codex may go on working without a window.
        if let Some((_, report)) = self.reports.get_mut(&agent)
            && (agent != Agent::Codex || report.status(id) == Some(Status::Ready))
        {
            report.open.remove(id);
        }
    }

    /// Finds out which sessions the chats have if the agent tells what process has them open.
    /// Returns whether any chat was updated.
    fn recognize(&mut self, agent: Agent) -> bool {
        let is_open = self.chats.iter().any(|chat| chat.agent == agent);
        let Some((_, report)) = self.reports.get(&agent).filter(|_| is_open) else {
            return false;
        };
        let mut changed = false;
        for (id, open) in &report.open {
            let host = open.process.and_then(console::host);
            let mut chats = self.chats.iter_mut().filter(|chat| chat.agent == agent);
            if let Some(chat) = chats.find(|chat| host.is_some() && chat.host == host)
                && (chat.id != *id || chat.is_new)
            {
                chat.id.clone_from(id);
                chat.is_new = false;
                changed = true;
            }
        }
        changed
    }

    /// Other agents do not tell it. But a session that has just appeared may have been started in
    /// one of the chats: a new one, or some commands start another session.
    fn see_new(&mut self, session: &Session) {
        let agent = session.agent;
        let report = self.reports.get(&agent).map(|(_, report)| report);
        let mut open = report.into_iter().flat_map(|report| report.open.values());
        if open.any(|open| open.process.is_some()) {
            return;
        }
        // You may have switched between two chats just then. One without a session goes first, then
        // the one that came to the screen last.
        let chats = self.chats.iter_mut().filter_map(|chat| {
            let start = chat.visits.start_of(session)?;
            Some(((chat.is_new, start), chat))
        });
        let mut chats: Vec<_> = chats.collect();
        if session.cwd.as_os_str().is_empty() {
            // Without a folder it may be from anywhere, so there must be no doubt about the chat.
            chats.retain(|((is_new, _), _)| *is_new);
            if chats.len() > 1 {
                return;
            }
        }
        if let Some((_, chat)) = chats.into_iter().max_by_key(|(key, _)| *key) {
            let last = chat.id.clone();
            chat.set_session(&session.id);
            if mem::replace(&mut chat.is_only_here, true) {
                self.close(agent, &last);
            }
        } else if self
            .ended
            .iter()
            .any(|visits| visits.start_of(session).is_some())
        {
            // Codex may have answered before the log was read.
            self.close(agent, &session.id);
        }
    }

    /// Chats are in the list even if their sessions have no logs yet.
    fn place_chats(&mut self) {
        let Self { chats, items, .. } = self;
        let is_it = |item: &Item, chat: &Chat| {
            chat.agent == item.session.agent && chat.id == item.session.id
        };
        items.retain(|item| !item.is_new_chat || chats.iter().any(|chat| is_it(item, chat)));
        for chat in chats {
            if !items.iter().any(|item| is_it(item, chat)) {
                items.insert(0, Item::new_chat(chat));
            }
        }
    }

    /// Codex still reports the sessions you have just left here as ready. They are closed, unless
    /// something happens in them.
    fn leave_out_closed(&mut self, report: &mut Report) {
        self.closed.retain(|id, at| {
            let open = report.open.get(id);
            let is_ready = open.is_some_and(|open| open.status == Some(Status::Ready));
            let is_left = is_ready && at.elapsed() < CODEX_KEEPS;
            if is_left {
                report.open.remove(id);
            }
            is_left
        });
    }

    /// `None` if the status is not known.
    fn status(&self, session: &Session) -> Option<Status> {
        let (_, report) = self.reports.get(&session.agent)?;
        match report.status(&session.id) {
            // The agent does not know about it yet, but it is open here.
            Some(Status::Inactive) if self.chat(&id(session)).is_some() => Some(Status::Ready),
            status => status,
        }
    }

    /// Whether the agent has been asked in this round which sessions are open.
    /// Agents without live status support answer immediately so `Enter` never waits.
    fn heard(&self, agent: Agent) -> bool {
        if !status::AGENTS.contains(&agent) {
            return true;
        }
        let last = self.reports.get(&agent);
        last.is_some_and(|(round, _)| *round == self.round)
    }

    /// Whether no window has the session open.
    fn is_closed(&self, session: &Session) -> bool {
        self.heard(session.agent) && self.status(session) == Some(Status::Inactive)
    }

    /// Rebuilds the list from the sessions and the filters.
    fn refresh(&mut self) {
        let agent = AGENTS[self.agent];
        let found = |words: &[Vec<u8>]| -> Vec<usize> {
            let fits = |item: &Item| {
                agent.is_none_or(|agent| agent == item.session.agent)
                    && words.iter().all(|word| search::has(&item.text, word))
            };
            (0..self.items.len())
                .filter(|&i| fits(&self.items[i]))
                .collect()
        };
        self.words = search::words(&self.query);
        self.other_layout = None;
        let mut shown = found(&self.words);
        if shown.is_empty() {
            for query in search::other_layouts(&self.query) {
                let words = search::words(&query);
                shown = found(&words);
                if !shown.is_empty() {
                    self.words = words;
                    self.other_layout = Some(query);
                    break;
                }
            }
        }

        let here = comparable(&self.here);
        let items = &self.items;
        shown.retain(|&i| !self.only_here || items[i].folder == here);
        let is_in = |tab: usize, i: usize| {
            let status = TABS[tab].1;
            status.is_none() || self.status(&items[i].session) == status
        };
        let counts = array::from_fn(|tab| shown.iter().filter(|&&i| is_in(tab, i)).count());
        shown.retain(|&i| is_in(self.tab, i));
        self.counts = counts;

        self.rows.clear();
        if self.grouped {
            // The current folder goes first, the others by their newest session.
            let mut folders = vec![&here];
            for &i in &shown {
                if !folders.contains(&&items[i].folder) {
                    folders.push(&items[i].folder);
                }
            }
            shown.sort_by_key(|&i| folders.iter().position(|f| **f == items[i].folder));
        }
        for (n, &i) in shown.iter().enumerate() {
            let item = &items[i];
            let new_group = n == 0 || items[shown[n - 1]].folder != item.folder;
            if self.grouped && new_group {
                let same_name = |&other: &usize| {
                    items[other].project == item.project && items[other].folder != item.folder
                };
                let remark = if item.folder == here {
                    "(current)".to_owned()
                } else if shown.iter().any(same_name) {
                    short(&item.session.cwd)
                } else {
                    String::new()
                };
                self.rows.push(Row::Project(item.project.clone(), remark));
            }
            self.rows.push(Row::Session(n));
        }
        self.shown = shown;
    }

    /// After a change of filters the selection starts from the top.
    fn filter(&mut self) {
        self.refresh();
        self.selected = 0;
        self.top = 0;
    }

    fn select(&mut self, n: usize) {
        self.selected = n.min(self.shown.len().saturating_sub(1));
    }

    fn current(&self) -> Option<&Item> {
        self.shown.get(self.selected).map(|&i| &self.items[i])
    }

    fn key(&mut self, key: KeyEvent) -> Action {
        if key.code == KeyCode::Enter {
            // Terminals on Linux seldom tell when it is let go of. There `Bell` finds out which
            // ones are repeated.
            let is_down = cfg!(windows) && key.kind != KeyEventKind::Release;
            let was_down = mem::replace(&mut self.enter_is_down, is_down);
            let is_held = was_down || key.kind == KeyEventKind::Repeat;
            // A held key is one Enter: it does not answer the question that it has caused. And
            // the second of two quick ones does not open the session next to a deleted one.
            if is_held || self.deleted.is_some_and(|at| at.elapsed() < QUIET) {
                return Action::Stay;
            }
        }
        if key.kind == KeyEventKind::Release {
            return Action::Stay;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shortcut = match key.code {
            // AltGr is reported as Ctrl+Alt, but it types characters.
            KeyCode::Char(c) if ctrl && !alt => Some(search::latin_key(c)),
            _ => None,
        };
        let asked = self.asked.take();
        let had_message = self.message.take().is_some();
        if shortcut == Some('c') {
            return Action::Quit;
        }
        if let Some(chat) = &mut self.new_chat {
            let asked = mem::take(&mut chat.asked);
            match key.code {
                KeyCode::Enter => return self.start(asked),
                KeyCode::Esc if had_message => {}
                KeyCode::Esc => self.new_chat = None,
                KeyCode::Up => {
                    chat.agent = (chat.agent + chat.agents.len() - 1) % chat.agents.len()
                }
                KeyCode::Down => chat.agent = (chat.agent + 1) % chat.agents.len(),
                KeyCode::Char(_) if ctrl != alt => {}
                code => chat.edit(code, ctrl),
            }
            return Action::Stay;
        }
        // After Copilot has set up Windows Terminal, Shift+Enter arrives as Alt+Enter.
        let is_new = key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT);
        match (key.code, shortcut) {
            (KeyCode::Enter, _) if is_new => self.prepare(installed()),
            (KeyCode::Enter, _) => {
                return match asked {
                    Some((Wish::Delete, id)) => self.delete(Some(&id), false),
                    // Another Enter does not hurry it.
                    Some(asked @ (Wish::DeleteNow(_), _)) => {
                        self.message = Some(CHECKING_AGAIN.to_owned());
                        self.asked = Some(asked);
                        Action::Stay
                    }
                    Some((Wish::Open, id)) => self.open(Some(id)),
                    Some((Wish::Close, id)) => self.end_chat(Some(id)),
                    None => self.open(None),
                };
            }
            (KeyCode::Delete, _) => return self.delete(None, false),
            (_, Some('w')) => return self.end_chat(None),
            (KeyCode::Up, _) | (_, Some('p')) => self.select(self.selected.saturating_sub(1)),
            (KeyCode::Down, _) | (_, Some('n')) => self.select(self.selected + 1),
            (KeyCode::PageUp, _) => self.select(self.selected.saturating_sub(PAGE)),
            (KeyCode::PageDown, _) => self.select(self.selected + PAGE),
            (KeyCode::Left, _) => {
                self.tab = (self.tab + TABS.len() - 1) % TABS.len();
                self.filter();
            }
            (KeyCode::Right, _) => {
                self.tab = (self.tab + 1) % TABS.len();
                self.filter();
            }
            (KeyCode::Tab, _) => {
                self.only_here = !self.only_here;
                self.filter();
            }
            (KeyCode::BackTab, _) => {
                // Agents without sessions are left out.
                let has_sessions = |&n: &usize| {
                    AGENTS[n].is_none_or(|agent| {
                        self.items.iter().any(|item| item.session.agent == agent)
                    })
                };
                let next = (self.agent + 1..AGENTS.len()).find(has_sessions);
                self.agent = next.unwrap_or(0);
                self.filter();
            }
            (_, Some('g')) => {
                self.grouped = !self.grouped;
                self.filter();
            }
            (_, Some('t')) => {
                if self.color_mode != theme::ColorMode::TrueColor {
                    self.message = Some("Themes are disabled in basic/no-color mode.".to_owned());
                } else {
                    self.theme = self.theme.next();
                    if let Some(file) = &self.theme_file
                        && let Err(e) = theme::save(file, self.theme)
                    {
                        self.message = Some(format!("cannot save the theme: {e}"));
                    }
                }
            }
            // Esc undoes one thing at a time: the message, the search, the picker itself.
            (KeyCode::Esc, _) if had_message => {}
            (KeyCode::Esc, _) if self.query.is_empty() => return Action::Quit,
            (KeyCode::Esc, _) => {
                self.query.clear();
                self.filter();
            }
            (KeyCode::Backspace, _) => {
                if self.query.pop().is_some() {
                    self.filter();
                }
            }
            (KeyCode::Char(c), None) if ctrl == alt => {
                self.query.push(c);
                self.filter();
            }
            _ => {}
        }
        Action::Stay
    }

    fn open(&mut self, asked: Option<Id>) -> Action {
        let Some(&i) = self.shown.get(self.selected) else {
            return Action::Stay;
        };
        let id = self.items[i].id();
        if let Some(chat) = self.chat(&id) {
            return Action::Show(Choice::Open(chat.key));
        }
        if asked.as_ref() != Some(&id)
            && let Some(question) = self.question(&id)
        {
            self.message = Some(question);
            self.checking = !self.heard(id.0);
            self.asked = Some((Wish::Open, id));
            return Action::Stay;
        }
        let is_only_here = self.is_closed(&self.items[i].session);
        let item = &mut self.items[i];
        if item.prompts.is_none() {
            // The quick list may not know the last folder of the session.
            let details = sources::load(&item.session);
            item.session.refine(&details);
        }
        match launch::command(&item.session) {
            Ok(command) => Action::Show(Choice::New(Box::new(New {
                agent: id.0,
                id: Some(id.1),
                command,
                is_only_here,
            }))),
            Err(message) => {
                self.message = Some(message);
                Action::Stay
            }
        }
    }

    /// Deletes the selected session if it is the one you have `confirmed`. Before that it asks you,
    /// and then the agent, unless that `is_checked`: its last report can be some seconds old.
    fn delete(&mut self, confirmed: Option<&Id>, is_checked: bool) -> Action {
        let Some(item) = self.current() else {
            return Action::Stay;
        };
        let id = item.id();
        // The list can change while you are reading the question.
        if confirmed.is_some_and(|confirmed| *confirmed != id) {
            return Action::Stay;
        }
        if self.chat(&id).is_some() {
            let reason = "This session is open here. Close it with Ctrl+W before deleting it.";
            self.message = Some(reason.to_owned());
            return Action::Stay;
        }
        let is_known = self.status(&item.session).is_some();
        let files = sources::files(&item.session, &self.roots);
        let files = files.and_then(|files| match self.obstacle(&id, &files) {
            Some(reason) => Err(reason),
            None => Ok(files),
        });
        let files = match files {
            Ok(files) => files,
            Err(reason) => {
                self.message = Some(reason);
                return Action::Stay;
            }
        };
        self.checking = !self.heard(id.0);
        if confirmed.is_some() && !self.checking {
            if is_checked || !status::AGENTS.contains(&id.0) {
                return Action::Delete(id, files);
            }
            let agent = id.0;
            self.message = Some(CHECKING_AGAIN.to_owned());
            self.asked = Some((Wish::DeleteNow(false), id));
            return Action::Ask(agent);
        }
        let choice = format!("Enter: move it to the {}   Esc: cancel", trash::NAME);
        self.message = Some(match (self.checking, is_known) {
            (true, _) => "Checking whether this session is open…\nEsc: cancel".to_owned(),
            (_, true) => format!("Delete this session?\n{choice}"),
            (_, false) => {
                format!("Delete this session? Make sure that it is not open anywhere.\n{choice}")
            }
        });
        self.asked = Some((Wish::Delete, id));
        Action::Stay
    }

    /// Why a session cannot be deleted, if it is already known.
    fn obstacle(&self, id: &Id, files: &[PathBuf]) -> Option<String> {
        // A branch of a Codex session goes on from its log.
        let needs = |item: &&Item| {
            let mut logs = item.session.logs.iter();
            let is_in = |log: &Log| files.iter().any(|file| log.path.starts_with(file));
            item.id() != *id && logs.any(is_in)
        };
        if let Some(other) = self.items.iter().find(needs) {
            let title = &other.session.title;
            return Some(format!(
                "This session cannot be deleted, another one goes on from it:\n{title}"
            ));
        }
        let (agent, id) = id;
        if !self.heard(*agent) {
            return None;
        }
        let closed = self.closed.get(id).filter(|_| *agent == Agent::Codex);
        if closed.is_some_and(|at| at.elapsed() < CODEX_KEEPS) {
            let reason = "Codex has not let go of this session yet. Try again in a minute.";
            return Some(reason.to_owned());
        }
        let (_, report) = self.reports.get(agent)?;
        // The files of subagents have their IDs in their names.
        let is_in = |id: &String| {
            let mut names = files.iter().filter_map(|file| file.file_name()?.to_str());
            names.any(|name| name.contains(id.as_str()))
        };
        if report.open.keys().any(|other| other != id && is_in(other)) {
            let reason = "A subagent of this session is still open. Try again in a minute.";
            return Some(reason.to_owned());
        }
        let open = report.open.get(id).filter(|open| !open.asleep)?;
        let state = state(open);
        let mut reason = format!("This session is open {state}. Close it before deleting it.");
        if *agent == Agent::Claude {
            reason += "\nIf it is in the background: Ctrl+X in `claude agents`.";
        }
        Some(reason)
    }

    /// The files of a session have been moved to the trash, or not. Each of them is there on its
    /// own.
    fn forget(&mut self, id: &Id, files: usize, result: Result<(), String>) {
        self.deleted = Some(Instant::now());
        self.message = Some(match result {
            Ok(()) => {
                self.items.retain(|item| item.id() != *id);
                self.refresh();
                // The next session takes its place.
                self.select(self.selected);
                let trash = trash::NAME;
                match files {
                    1 => format!("Deleted. You can restore it from the {trash}."),
                    _ => {
                        format!(
                            "Deleted. To restore it, take all {files} items back from the {trash}."
                        )
                    }
                }
            }
            Err(reason) => reason,
        });
    }

    /// Opens the line for a new chat: at first in the folder and with the agent of the selected
    /// session.
    fn prepare(&mut self, agents: Vec<(Agent, PathBuf)>) {
        if agents.is_empty() {
            self.message = Some("no agent found in PATH".to_owned());
            return;
        }
        let session = self.current().map(|item| &item.session);
        let folder = session.map(|session| session.cwd.as_path());
        let folder = folder.filter(|folder| !folder.as_os_str().is_empty());
        let agent = session.map(|session| session.agent).or(AGENTS[self.agent]);
        let typed = short(folder.unwrap_or(&self.here));
        self.new_chat = Some(NewChat {
            cursor: typed.len(),
            typed,
            agent: agents
                .iter()
                .position(|(a, _)| Some(*a) == agent)
                .unwrap_or(0),
            agents,
            asked: false,
        });
    }

    /// Starts the new chat. Whether to create its folder is `asked` first.
    fn start(&mut self, asked: bool) -> Action {
        let Some(chat) = &mut self.new_chat else {
            return Action::Stay;
        };
        let folder = match chat.folder(&self.here, asked) {
            Ok(folder) => folder,
            Err(message) => {
                self.message = Some(message);
                return Action::Stay;
            }
        };
        let (agent, program) = &chat.agents[chat.agent];
        let new = New {
            agent: *agent,
            id: None,
            command: launch::new_chat_for(*agent, program, &folder),
            is_only_here: true,
        };
        self.new_chat = None;
        Action::Show(Choice::New(Box::new(new)))
    }

    /// What to ask before a session is opened, if anything.
    fn question(&self, (agent, id): &Id) -> Option<String> {
        if !self.heard(*agent) {
            let question = "Checking whether this session is already open…\n\
                Enter: open without checking   Esc: cancel";
            return Some(question.to_owned());
        }
        let (_, report) = self.reports.get(agent)?;
        let open = report.open.get(id)?;
        if open.asleep {
            return None;
        }
        let state = state(open);
        Some(format!(
            "This session is already open {state}.\nEnter: open anyway   Esc: cancel"
        ))
    }

    /// Goes on with the session that was waiting for the answer of its agent.
    fn go_on(&mut self) -> Action {
        let asked = self.asked.clone();
        let is_heard = |(wish, id): &(Wish, Id)| match wish {
            Wish::DeleteNow(is_checked) => *is_checked,
            _ => self.checking && self.heard(id.0),
        };
        let Some((wish, id)) = asked.filter(is_heard) else {
            return Action::Stay;
        };
        self.message = None;
        self.asked = None;
        // With its new status the session may have left the tab.
        if self.current().map(Item::id).as_ref() != Some(&id) {
            if matches!(wish, Wish::DeleteNow(_)) {
                self.message = self.obstacle(&id, &[]);
            }
            return Action::Stay;
        }
        match wish {
            Wish::Open => self.open(None),
            Wish::Delete => self.delete(None, false),
            Wish::DeleteNow(_) => self.delete(Some(&id), true),
            Wish::Close => self.end_chat(None),
        }
    }

    /// Closes the selected chat. If something would be lost, it asks before that.
    fn end_chat(&mut self, asked: Option<Id>) -> Action {
        let Some(item) = self.current() else {
            return Action::Stay;
        };
        let (id, status) = (item.id(), self.status(&item.session));
        let is_it = |chat: &Chat| chat.agent == id.0 && chat.id == id.1;
        let Some(n) = self.chats.iter().position(is_it) else {
            self.message = Some("This session is not open here.".to_owned());
            return Action::Stay;
        };
        self.checking = !self.heard(id.0);
        let question = match status {
            _ if self.checking => "Checking what the agent is doing…",
            Some(Status::Working) => "The agent is still working in this chat.",
            Some(Status::NeedsYou) => "The agent is waiting for you in this chat.",
            _ if self.chats[n].draft.said() == Said::Unsent => {
                "You have not sent what you typed in this chat."
            }
            _ => "",
        };
        if question.is_empty() || asked.as_ref() == Some(&id) {
            self.chats[n].close();
        } else {
            let answers = "Enter: close it anyway   Esc: cancel";
            self.message = Some(format!("{question}\n{answers}"));
            self.asked = Some((Wish::Close, id));
        }
        Action::Stay
    }

    fn draw(&mut self, buf: &mut Buffer) {
        let theme = self.theme;
        buf.set_style(buf.area, theme.base);
        let Rect { width, height, .. } = buf.area;
        let wide = width >= PREVIEW_FROM;
        // The width of the list and of the preview, without the frame.
        let (left, right) = if wide {
            let left = width * 3 / 5;
            (left, width - 3 - left)
        } else {
            (width.saturating_sub(2), 0)
        };
        let rows = height.saturating_sub(OTHER_ROWS);

        put(buf, 0, 0, width, self.header(width.into()));
        put(buf, 0, 1, width, self.tabs(wide));
        for (y, [start, middle, end]) in [
            (2, ["┌", "┬", "┐"]),
            (4, ["├", "┼", "┤"]),
            (5 + rows, ["└", "┴", "┘"]),
        ] {
            let mut rule = format!("{start}{}", "─".repeat(left.into()));
            if wide {
                rule = rule + middle + &"─".repeat(right.into());
            }
            put(buf, 0, y, width, Line::styled(rule + end, theme.frame));
        }
        for y in (3..4).chain(5..5 + rows) {
            for x in [0, left + 1, width.saturating_sub(1)] {
                put(buf, x, y, 1, Line::styled("│", theme.frame));
            }
        }
        let line = match &self.new_chat {
            Some(chat) => chat.line(left.into(), theme),
            None => self.search_line(left.into()),
        };
        put(buf, 1, 3, left, line);

        self.scroll(rows.into());
        for (y, row) in (5..5 + rows).zip(self.rows.iter().skip(self.top)) {
            let line = match row {
                Row::Project(name, remark) => {
                    let mut line = vec![Span::raw(" ")];
                    line.extend(self.marked(name, Style::new().bold()));
                    if !remark.is_empty() {
                        line.push(Span::styled(format!("  {remark}"), theme.dim));
                    }
                    let mut line = Line::from(line);
                    // To the end of the column with the ages.
                    let rest = usize::from(left).saturating_sub(line.width() + 2);
                    let rule = format!(" {}", "─".repeat(rest));
                    line.push_span(Span::styled(rule, theme.frame));
                    line
                }
                Row::Session(n) => self.session_line(*n, left.into()),
            };
            put(buf, 1, y, left, line);
        }
        if self.rows.is_empty() && rows > 0 {
            let text = if self.reading {
                " reading sessions…"
            } else {
                " nothing found"
            };
            put(buf, 1, 5, left, Line::styled(text, theme.dim));
        }

        if let (true, Some(item)) = (wide, self.current()) {
            let lines = self.preview(item, usize::from(right - 2), rows.into());
            for (y, line) in (5..5 + rows).zip(lines) {
                put(buf, left + 3, y, right - 2, line);
            }
        }
        if let (Some(art), Some(back)) = (theme.art, theme.base.bg) {
            art.paint(&mut self.picture, buf, Rect::new(1, 5, left, rows), back);
        } else {
            self.picture = None;
        }
        for (y, line) in (6 + rows..height).zip(self.footer(width.into())) {
            put(buf, 0, y, width, line);
        }
    }

    /// Keeps the selected session on the screen, together with the project above it.
    fn scroll(&mut self, height: usize) {
        let selected = |row: &Row| matches!(row, Row::Session(n) if *n == self.selected);
        let row = self.rows.iter().position(selected).unwrap_or(0);
        if row < self.top + 1 {
            self.top = row.saturating_sub(1);
        }
        if row >= self.top + height {
            self.top = row + 1 - height.min(row + 1);
        }
        self.top = self.top.min(self.rows.len().saturating_sub(height));
    }

    fn header(&self, width: usize) -> Line<'static> {
        let scope = if self.only_here {
            "this folder"
        } else {
            "all projects"
        };
        let agent = AGENTS[self.agent].map_or("all", Agent::name);
        let name = " simplePicker  ";
        let filters = format!("  {scope} · agent: {agent} ");
        let room = width.saturating_sub(text_width(name) + text_width(&filters));
        let update = self.update.map(|v| format!("  next start: version {v}"));
        // A narrow window has no place for both, and the folder is what you need.
        let update = update.filter(|text| text_width(text) + 10 <= room);
        let update = update.unwrap_or_default();
        let room = room - text_width(&update);
        let here = fit_end(&short(&self.here), room);
        let gap = " ".repeat(room.saturating_sub(text_width(&here)));
        let dim = self.theme.dim;
        Line::from(vec![
            name.bold(),
            Span::styled(here + &gap, dim),
            Span::styled(update, self.theme.message),
            Span::styled(filters, dim),
        ])
    }

    fn tabs(&self, wide: bool) -> Line<'static> {
        let mut line = Vec::new();
        for (n, (name, _)) in TABS.iter().enumerate() {
            let name = match *name {
                "Needs you" if !wide => "Needs",
                name => name,
            };
            let tab = Span::raw(format!(" {name} {} ", self.counts[n]));
            line.push(" ".into());
            line.push(if n == self.tab {
                tab.bold().reversed()
            } else {
                tab.fg(self.theme.dim)
            });
        }
        Line::from(line)
    }

    fn search_line(&self, width: usize) -> Line<'static> {
        let theme = self.theme;
        let query = fit_end(&self.query, width.saturating_sub(4));
        let mut line = vec![
            Span::styled(" › ", theme.status(Status::Working)),
            query.bold(),
            Span::styled("█", theme.dim),
        ];
        if self.query.is_empty() {
            let hint = " search: title, project, your messages";
            line.push(Span::styled(hint, theme.dim));
        }
        if let Some(query) = &self.other_layout {
            let layout = format!("  layout: {query}");
            line.push(Span::styled(layout, theme.message));
        }
        Line::from(line)
    }

    /// The circle before a session. Without a known status there is none.
    fn circle(&self, status: Option<Status>) -> Span<'static> {
        let circle = match status {
            None => return Span::raw(" "),
            Some(Status::Inactive) => "○",
            Some(_) => "●",
        };
        Span::styled(
            circle,
            status.map_or(Color::Reset, |s| self.theme.status(s)),
        )
    }

    fn session_line(&self, n: usize, width: usize) -> Line<'static> {
        let theme = self.theme;
        let item = &self.items[self.shown[n]];
        let (base, faint, marker) = if n == self.selected {
            (theme.selected, theme.selected, "▎")
        } else {
            (Style::new(), Style::new().fg(theme.dim), " ")
        };
        // The column with the numbers of chats is there only if there are chats.
        let number = match self.chat(&item.id()).map(|chat| chat.number) {
            _ if self.chats.is_empty() => String::new(),
            None => " ".to_owned(),
            Some(None) => "+".to_owned(),
            Some(Some(number)) => (number % NUMBERS).to_string(),
        };
        let agent = item.session.agent;
        let mut line = vec![
            Span::styled(marker, base),
            Span::styled(format!("{number} "), base.bold()),
            self.circle(self.status(&item.session)),
            Span::raw(" "),
            Span::styled(format!("{:<9}", agent.name()), theme.agent(agent)),
        ];
        // Then the title, the project if there are no groups, and the age.
        let project = if self.grouped { 0 } else { 13 };
        let room = width.saturating_sub(13 + number.len() + project + 5);
        line.extend(self.cell(&item.session.title, room, base));
        if !self.grouped {
            line.push(Span::raw(" "));
            line.extend(self.cell(&item.project, 12, faint));
        }
        let age = age(item.session.updated);
        line.push(Span::styled(format!("{age:>4} "), faint));
        Line::from(line).style(base)
    }

    /// A text of exactly this width: cut or followed by spaces.
    fn cell(&self, text: &str, width: usize, style: Style) -> Vec<Span<'static>> {
        let text = fit(text, width);
        let gap = width.saturating_sub(text_width(&text));
        let mut cell = self.marked(&text, style);
        cell.push(Span::raw(" ".repeat(gap)));
        cell
    }

    fn preview(&self, item: &Item, width: usize, rows: usize) -> Vec<Line<'static>> {
        let (session, theme) = (&item.session, self.theme);
        let mut about = Vec::new();
        if let Some(status) = self.status(session) {
            let name = format!(" {}", status.name());
            about.push(self.circle(Some(status)));
            about.push(Span::styled(name, theme.status(status)));
            about.push(Span::styled(" · ", theme.dim));
        }
        let agent = session.agent;
        about.push(Span::styled(agent.name(), theme.agent(agent)));

        let field = |name: &'static str, value: String| {
            let name = Span::styled(format!("{name:<8}"), theme.dim);
            Line::from(vec![name, value.into()])
        };
        let report = self.reports.get(&session.agent);
        let open = report.and_then(|(_, report)| report.open.get(&session.id));
        let reason = open.and_then(|open| open.reason.as_deref());
        let room = width.saturating_sub(8);
        let branch = session.branch.as_deref().unwrap_or("-");
        let updated = match age(session.updated) {
            now if now == "now" => now,
            age => format!("{age} ago"),
        };
        let mut lines = self.excerpt(&session.title, width, usize::MAX, Style::new().bold());
        lines.extend([Line::from(about), Line::default()]);
        let urgent = theme.status(Status::NeedsYou);
        lines.extend(reason.map(|reason| field("reason", fit(reason, room)).fg(urgent)));
        lines.extend([
            field("folder", fit_end(&short(&session.cwd), room)),
            field("branch", fit(branch, room)),
            field("updated", updated),
            Line::default(),
        ]);
        if let Some((prompt, last)) = self.prompt(item) {
            let name = match (session.agent, last) {
                // Your messages are not read there, only these.
                (Agent::Grok, _) => "summary",
                (Agent::Vibe, _) => "first prompt",
                (_, true) => "last prompt",
                (_, false) => "earlier prompt",
            };
            lines.push(Line::styled(name, theme.dim));
            let rows = rows.saturating_sub(lines.len());
            lines.extend(self.excerpt(prompt, width, rows, Style::new()));
        }
        lines
    }

    /// As much of a text as fits, with the first match in it.
    fn excerpt(&self, text: &str, width: usize, rows: usize, style: Style) -> Vec<Line<'static>> {
        let text = text.replace('\t', "    ");
        let lines = wrap(&text, width);
        if self.words.is_empty() {
            return lines
                .into_iter()
                .take(rows)
                .map(|line| Line::styled(text[line].to_owned(), style))
                .collect();
        }
        let found = search::matches(&text, &self.words);
        let mut starts = lines.iter().cloned();
        let skip = match starts.position(|line| found[line].contains(&true)) {
            // The match is too far down: start a little above it.
            Some(first) if first >= rows => first - rows / 3,
            _ => 0,
        };
        let lines = lines.into_iter().skip(skip).take(rows);
        lines
            .map(|line| {
                let mark = self.theme.found;
                Line::from(highlight(&text[line.clone()], &found[line], style, mark))
            })
            .collect()
    }

    /// The message to show and whether it is the last one. An earlier one is shown
    /// if only it has the words that are not in the title or the project.
    fn prompt<'a>(&self, item: &'a Item) -> Option<(&'a str, bool)> {
        let prompts = item.prompts.as_ref()?;
        if self.words.is_empty() {
            return prompts.last().map(|prompt| (prompt.as_str(), true));
        }
        let title = search::fold(&format!("{}\n{}", item.session.title, item.project));
        let mut words = self.words.clone();
        words.retain(|word| !search::has(&title, word));
        if words.is_empty() {
            return prompts.last().map(|prompt| (prompt.as_str(), true));
        }
        let score = |prompt: &str| {
            let folded = search::fold(prompt);
            words
                .iter()
                .filter(|word| search::has(&folded, word))
                .count()
        };
        let prompts = prompts.iter().enumerate();
        let last = prompts.len();
        // Of equal ones this takes the last.
        let (n, prompt) = prompts.max_by_key(|(_, prompt)| score(prompt))?;
        Some((prompt, n + 1 == last))
    }

    fn marked(&self, text: &str, style: Style) -> Vec<Span<'static>> {
        if self.words.is_empty() {
            return vec![Span::styled(text.to_owned(), style)];
        }
        let found = search::matches(text, &self.words);
        highlight(text, &found, style, self.theme.found)
    }

    fn footer(&self, width: usize) -> Vec<Line<'static>> {
        let theme = self.theme;
        if let Some(message) = &self.message {
            return wrap(message, width.saturating_sub(2))
                .into_iter()
                .map(|line| Line::styled(format!(" {}", &message[line]), theme.message))
                .collect();
        }
        let keys = |keys: &[(&'static str, &str)]| {
            let mut line = vec![Span::raw(" ")];
            for (key, name) in keys {
                line.push(key.bold());
                line.push(Span::styled(format!(" {name}  "), theme.dim));
            }
            Line::from(line)
        };
        if self.new_chat.is_some() {
            return vec![keys(&[
                ("Enter", "start"),
                ("↑↓", "agent"),
                ("^Backspace", "parent folder"),
                ("Esc", "cancel"),
            ])];
        }
        let esc = if self.query.is_empty() {
            "quit"
        } else {
            "clear"
        };
        let group = if self.grouped {
            "group: project"
        } else {
            "group: none"
        };
        let chat = self.current().and_then(|item| self.chat(&item.id()));
        let (enter, [first, second]) = match chat {
            Some(_) => ("return", [("^W", "close"), ("^1…^9", "set number")]),
            None => ("resume", [("Shift+Enter", "new chat"), ("Del", "delete")]),
        };
        vec![
            keys(&[
                ("↑↓", "move"),
                ("Enter", enter),
                ("Tab", "scope"),
                ("Shift+Tab", "agent"),
                ("Esc", esc),
                ("Alt+`", "list ↔ chat"),
            ]),
            keys(&[
                first,
                second,
                ("←→", "status"),
                ("^G", group),
                ("^T", &format!("theme: {}", theme.name)),
            ]),
        ]
    }
}

impl NewChat {
    /// A key that changes the path or moves the cursor in it.
    fn edit(&mut self, code: KeyCode, ctrl: bool) {
        let (before, after) = self.typed.split_at(self.cursor);
        let previous = self.cursor - before.chars().next_back().map_or(0, char::len_utf8);
        let next = self.cursor + after.chars().next().map_or(0, char::len_utf8);
        match code {
            KeyCode::Left => self.cursor = previous,
            KeyCode::Right => self.cursor = next,
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.typed.len(),
            KeyCode::Delete => drop(self.typed.drain(self.cursor..next)),
            KeyCode::Backspace => {
                let start = if ctrl { last_name(before) } else { previous };
                self.typed.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Char(c) => {
                self.typed.insert(self.cursor, c);
                self.cursor += c.len_utf8();
            }
            _ => {}
        }
    }

    /// The folder to start in. If there is none, it is created when you have been `asked`.
    /// An error is a message or a question for you.
    fn folder(&mut self, here: &Path, asked: bool) -> Result<PathBuf, String> {
        let folder = full(here, &self.typed)?;
        // Now you see what is meant.
        self.typed = short(&folder);
        self.cursor = self.typed.len();
        if folder.is_dir() {
            return Ok(folder);
        }
        if folder.exists() {
            return Err("this is not a folder".to_owned());
        }
        if !asked {
            self.asked = true;
            let question = "This folder does not exist.\n\
                Enter: create it and start the chat   Esc: cancel";
            return Err(question.to_owned());
        }
        match fs::create_dir_all(&folder) {
            Ok(()) => Ok(folder),
            Err(e) => Err(format!("cannot create the folder: {e}")),
        }
    }

    fn line(&self, width: usize, theme: &Theme) -> Line<'static> {
        let (agent, _) = self.agents[self.agent];
        let name = " new chat › ";
        // The arrows and the spaces around the agent, and the cursor.
        let room = width.saturating_sub(text_width(name) + agent.name().len() + 7);
        // A long path is cut on both sides of the cursor, but more of it is before.
        let (before, after) = self.typed.split_at(self.cursor);
        let before = fit_end(before, room - text_width(after).min(room / 2));
        let after = fit(after, room.saturating_sub(text_width(&before)));
        let mut line = Line::from(vec![
            Span::styled(name, theme.status(Status::Working)),
            before.bold(),
        ]);
        let mut rest = after.chars();
        match rest.next() {
            Some(c) => line.extend([
                c.to_string().bold().reversed(),
                rest.as_str().to_owned().bold(),
            ]),
            None => line.push_span(Span::styled("█", theme.dim)),
        }
        if self.typed.is_empty() {
            line.push_span(Span::styled(" path of a folder", theme.dim));
        }
        let gap = width.saturating_sub(line.width() + agent.name().len() + 5);
        line.push_span(Span::styled(" ".repeat(gap) + "‹ ", theme.dim));
        line.push_span(Span::styled(agent.name(), theme.agent(agent)));
        line.push_span(Span::styled(" › ", theme.dim));
        line
    }
}

/// Where a session is open or what it is doing there.
fn state(open: &Open) -> String {
    match open.status {
        Some(status) => format!("({})", status.name()),
        None => "in another program".to_owned(),
    }
}

/// The agents a new chat can be started with.
fn installed() -> Vec<(Agent, PathBuf)> {
    let agents = AGENTS.into_iter().flatten();
    agents
        .filter_map(|agent| Some((agent, launch::program(agent)?)))
        .collect()
}

/// Draws one line, whatever does not fit is cut.
fn put(buf: &mut Buffer, x: u16, y: u16, width: u16, line: Line) {
    line.render(Rect::new(x, y, width, 1).intersection(buf.area), buf);
}

fn text_width(text: &str) -> usize {
    Span::raw(text).width()
}

/// Marks the matches in a text. `found` tells for every byte whether it belongs to one.
fn highlight(text: &str, found: &[bool], style: Style, mark: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut start = 0;
    for end in 1..=text.len() {
        if end == text.len() || found[end] != found[start] {
            let style = if found[start] {
                style.patch(mark)
            } else {
                style
            };
            spans.push(Span::styled(text[start..end].to_owned(), style));
            start = end;
        }
    }
    spans
}

/// Breaks a text into lines of limited width, between words if possible.
fn wrap(text: &str, width: usize) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut used = 0;
    // Where the line can be broken: after a space, but not after the ones it starts with.
    let mut space = None;
    let mut blank = true;
    for (i, c) in text.char_indices() {
        if c == '\n' {
            lines.push(start..i);
            (start, used, space, blank) = (i + 1, 0, None, true);
            continue;
        }
        let cells = text_width(&text[i..i + c.len_utf8()]);
        if c == ' ' {
            // Spaces may stick out at the end of a line: they are not visible there.
            if !blank {
                space = Some(i + 1);
            }
        } else {
            if used + cells > width {
                let end = space.take().unwrap_or(i);
                lines.push(start..end);
                start = end;
                used = text_width(&text[start..i]);
            }
            blank = false;
        }
        used += cells;
    }
    lines.push(start..text.len());
    lines
}

/// Cuts a text to the width.
fn fit(text: &str, width: usize) -> String {
    if text_width(text) <= width {
        return text.to_owned();
    }
    let mut cut = String::new();
    let mut left = width.saturating_sub(1);
    for character in Span::raw(text).styled_graphemes(Style::new()) {
        let cells = text_width(character.symbol);
        if cells > left {
            break;
        }
        left -= cells;
        cut.push_str(character.symbol);
    }
    cut + "…"
}

/// The same, but cuts the beginning: the end of a path says more.
fn fit_end(text: &str, width: usize) -> String {
    let backwards: String = text.chars().rev().collect();
    fit(&backwards, width).chars().rev().collect()
}

/// `C:\Users\me\dev` → `~\dev`.
fn short(path: &Path) -> String {
    let in_home = env::home_dir().and_then(|home| {
        let rest = path.strip_prefix(home).ok()?;
        let path: PathBuf = Path::new("~").iter().chain(rest).collect();
        Some(path.display().to_string())
    });
    in_home.unwrap_or_else(|| path.display().to_string())
}

/// The folder that is meant by what is typed. A path that is not full starts in `here`.
fn full(here: &Path, typed: &str) -> Result<PathBuf, String> {
    // Explorer copies a path with quotes.
    let typed = typed.trim().trim_matches('"');
    if typed.is_empty() {
        return Err("type the path of a folder".to_owned());
    }
    let path = match (Path::new(typed).strip_prefix("~"), env::home_dir()) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => here.join(typed),
    };
    let path = path::absolute(path).map_err(|e| format!("wrong path: {e}"))?;
    // Without a slash at the end.
    Ok(path.components().collect())
}

/// Where the last name of a path starts.
fn last_name(typed: &str) -> usize {
    let typed = typed.trim_end_matches(path::is_separator);
    let slash = typed.rfind(path::is_separator);
    slash.map_or(0, |slash| slash + 1)
}

fn age(time: SystemTime) -> String {
    let passed = SystemTime::now().duration_since(time).unwrap_or_default();
    let minutes = passed.as_secs() / 60;
    let (hours, days) = (minutes / 60, minutes / 60 / 24);
    match (days, hours, minutes) {
        (0, 0, 0) => "now".to_owned(),
        (0, 0, _) => format!("{minutes}m"),
        (0, _, _) => format!("{hours}h"),
        (1..7, _, _) => format!("{days}d"),
        _ => format!("{}w", days / 7),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ratatui::buffer::Cell;
    use ratatui::style::Modifier;
    use rusqlite::Connection;
    use serde_json::json;

    use super::*;
    use crate::hold::Message;
    use crate::sources::{TempDir, fixture};
    use crate::theme::THEMES;

    const HERE: &str = if cfg!(windows) {
        r"C:\dev\simplePicker"
    } else {
        "/c/dev/simplePicker"
    };

    /// An Enter that is held down. On Windows it looks like a new one.
    const HELD: KeyEventKind = if cfg!(windows) {
        KeyEventKind::Press
    } else {
        KeyEventKind::Repeat
    };

    /// A text with paths as they are on this system. It is as long as before.
    fn local(text: &str) -> String {
        match cfg!(windows) {
            true => text.to_owned(),
            false => text.replace(r"C:\", "/c/").replace('\\', "/"),
        }
    }
    const DAY: u64 = 24 * 60;

    /// A made-up session, last active some minutes ago.
    fn item(agent: Agent, folder: &str, minutes: u64, title: &str, prompts: &[&str]) -> Item {
        let session = Session {
            agent,
            id: format!("{title}-{minutes}"),
            title: title.to_owned(),
            cwd: PathBuf::from(local(folder)),
            branch: None,
            updated: SystemTime::now() - Duration::from_secs(minutes * 60 + 5),
            logs: Vec::new(),
        };
        Item::new(
            session,
            Some(prompts.iter().map(|p| (*p).to_owned()).collect()),
        )
    }

    /// Before anything is read. There are no folders of agents.
    fn new_app() -> App {
        App::new(PathBuf::from(HERE), sources::roots(&fixture("nowhere")))
    }

    /// No session of Claude Code and Codex is open, nothing is known about the others.
    fn app(items: Vec<Item>) -> App {
        let mut app = new_app();
        app.reading = false;
        app.items = items;
        app.items.sort_by_key(|i| Reverse(i.session.updated));
        app.filter();
        tell(&mut app, Agent::Claude, &[]);
        tell(&mut app, Agent::Codex, &[]);
        for agent in [Agent::Agy, Agent::Kimi, Agent::Copilot, Agent::OpenCode] {
            hear(&mut app, News::Statuses(0, agent, Report::default()));
        }
        app
    }

    /// The agent says which sessions are open. Without a status it does not know what they do.
    fn tell(app: &mut App, agent: Agent, open: &[(&str, Option<Status>)]) -> bool {
        let open = open.iter().map(|&(id, status)| {
            let reason = (status == Some(Status::NeedsYou)).then(|| "permission prompt".to_owned());
            let open = Open {
                status,
                reason,
                ..Open::default()
            };
            (id.to_owned(), open)
        });
        let report = Report {
            answered: true,
            open: open.collect(),
        };
        hear(app, News::Statuses(app.round, agent, report))
    }

    fn hear(app: &mut App, report: News) -> bool {
        let (sender, news) = mpsc::channel();
        sender.send(report).unwrap();
        app.hear(&news)
    }

    /// Starts a chat without an agent and leaves it. Returns its key.
    fn start(app: &mut App, new: New) -> usize {
        let key = app.opened;
        app.opened += 1;
        let nowhere = ["/dev/null", "NUL"][usize::from(cfg!(windows))];
        let nowhere = fs::File::options().write(true).open(nowhere).unwrap();
        app.add_chat(Chat::new(key, new, nowhere));
        app.chats.last_mut().unwrap().visits.end();
        app.came_back();
        app.round += 1;
        key
    }

    /// The same with the selected session.
    fn open(app: &mut App) -> usize {
        let session = app.current().unwrap().session.clone();
        let is_only_here = app.is_closed(&session);
        let new = New {
            agent: session.agent,
            id: Some(session.id),
            command: launch::new_chat(Path::new("agent"), &session.cwd),
            is_only_here,
        };
        start(app, new)
    }

    /// The agent in this chat ends.
    fn end(app: &mut App, key: usize, message: &str) {
        let event = chat::Event::Ended(message.to_owned());
        hear(app, News::Chat(key, event));
    }

    /// The sessions from the mock-up.
    fn mock_up() -> App {
        use Agent::{Agy, Claude, Codex};
        use Status::{Inactive, NeedsYou, Ready, Working};
        #[rustfmt::skip]
        let sessions = [
            (Claude, Some(Working), "simplePicker", 4, "Ядра на asm!: find_byte и find_substr", "напиши find_byte на AVX2 и тест на границе страницы, потом поиск подстроки"),
            (Codex, Some(Ready), "simplePicker", 2 * 60, "Parser for rollout files", "разбери session_meta и достань cwd из первой строки"),
            (Agy, None, "simplePicker", DAY, "TUI layout: две панели", "сделай превью справа, а в узком окне прячь его"),
            (Claude, Some(Inactive), "simplePicker", 2 * DAY, "Запуск .cmd на Windows", "codex стоит через npm, Command::new его не находит, ещё проверь Ctrl+C"),
            (Claude, Some(NeedsYou), "shop-api", 35, "Fix auth middleware", "auth падает с 401 после обновления токена, найди почему"),
            (Codex, Some(Inactive), "shop-api", DAY + 1, "Миграция таблицы orders", "добавь индекс и проверь, что миграция откатывается"),
            (Agy, None, "labs", 3 * DAY, "Лабораторна: комп’ютерні мережі", "поясни маршрутизацію і комп'ютерні підмережі на прикладі"),
            (Claude, Some(Inactive), "labs", 5 * DAY, "Симплекс-метод, звіт", "перевір опорний план і ще раз перерахуй оцінки"),
            (Codex, Some(Inactive), "dotfiles", 6 * DAY, "PowerShell profile cleanup", "профиль грузится две секунды, ускорь"),
            (Claude, Some(Inactive), "bot", 7 * DAY, "Телеграм-бот: очередь задач", "сообщения теряются при перезапуске, нужна очередь"),
            (Agy, None, "bot", 14 * DAY, "Поиск по логам", "сделай поиск по логам без регулярок, asm не нужен"),
            (Codex, Some(Working), "game", 8, "Sprite batching", "fps проседает при 2000 спрайтах"),
        ];
        let items = sessions.map(|(agent, _, project, minutes, title, prompt)| {
            let folder = format!(r"C:\dev\{project}");
            let mut item = item(agent, &folder, minutes, title, &[prompt]);
            item.session.branch = (project != "labs").then(|| "main".to_owned());
            item
        });
        let ids = items.each_ref().map(|item| item.session.id.clone());
        let mut app = app(items.into());
        for agent in [Claude, Codex] {
            let open = sessions.iter().zip(&ids);
            let open = open.filter(|((a, status, ..), _)| *a == agent && *status != Some(Inactive));
            let open: Vec<_> = open
                .map(|((_, status, ..), id)| (id.as_str(), *status))
                .collect();
            tell(&mut app, agent, &open);
        }
        app
    }

    fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        app.draw(&mut buf);
        buf
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let buf = draw(app, width, height);
        let row = |row: &[Cell]| {
            let row: String = row.iter().map(Cell::symbol).collect();
            row.trim_end().to_owned()
        };
        let rows = buf.content().chunks(width.max(1).into());
        rows.map(row).collect::<Vec<_>>().join("\n")
    }

    /// The first cell of a text on the screen.
    fn cell<'a>(buf: &'a Buffer, text: &str) -> &'a Cell {
        for row in buf.content().chunks(buf.area.width.into()) {
            for x in 0..row.len() {
                let rest: String = row[x..].iter().map(Cell::symbol).collect();
                if rest.starts_with(text) {
                    return &row[x];
                }
            }
        }
        panic!("{text:?} is not on the screen");
    }

    /// Everything on the screen that is highlighted as a match.
    fn highlighted(app: &mut App) -> String {
        let buf = draw(app, 100, 30);
        let mark = app.theme.found.bg;
        let cells = buf.content().iter().filter(|c| Some(c.bg) == mark);
        cells.map(Cell::symbol).collect()
    }

    fn press(app: &mut App, code: KeyCode) -> Action {
        press_with(app, code, KeyModifiers::NONE)
    }

    fn press_with(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Action {
        let action = app.key(KeyEvent::new(code, modifiers));
        let release = KeyEventKind::Release;
        app.key(KeyEvent::new_with_kind(code, modifiers, release));
        action
    }

    fn ctrl(app: &mut App, c: char) -> Action {
        app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
    }

    fn write(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    fn selected(app: &App) -> &str {
        app.current().map_or("", |item| &item.session.title)
    }

    /// The names of the groups and the first words of the titles.
    fn listed(app: &App) -> Vec<String> {
        let row = |row: &Row| match row {
            Row::Project(name, remark) => format!("# {name} {remark}").trim_end().to_owned(),
            Row::Session(n) => {
                let title = &app.items[app.shown[*n]].session.title;
                title.split(' ').next().unwrap().to_owned()
            }
        };
        app.rows.iter().map(row).collect()
    }

    #[test]
    fn looks_like_the_mock_up() {
        let wide = r"
 simplePicker  C:\dev\simplePicker                                        all projects · agent: all
  All 12   Needs you 1   Working 2   Ready 1   Inactive 5
┌────────────────────────────────────────────────────────────┬─────────────────────────────────────┐
│ › █ search: title, project, your messages                  │                                     │
├────────────────────────────────────────────────────────────┼─────────────────────────────────────┤
│ simplePicker  (current) ────────────────────────────────── │ Ядра на asm!: find_byte и           │
│▎ ● claude   Ядра на asm!: find_byte и find_substr       4m │ find_substr                         │
│  ● codex    Parser for rollout files                    2h │ ● working · claude                  │
│    agy      TUI layout: две панели                      1d │                                     │
│  ○ claude   Запуск .cmd на Windows                      2d │ folder  C:\dev\simplePicker         │
│ game ───────────────────────────────────────────────────── │ branch  main                        │
│  ● codex    Sprite batching                             8m │ updated 4m ago                      │
│ shop-api ───────────────────────────────────────────────── │                                     │
│  ● claude   Fix auth middleware                        35m │ last prompt                         │
│  ○ codex    Миграция таблицы orders                     1d │ напиши find_byte на AVX2 и тест на  │
│ labs ───────────────────────────────────────────────────── │ границе страницы, потом поиск       │
│    agy      Лабораторна: комп’ютерні мережі             3d │ подстроки                           │
│  ○ claude   Симплекс-метод, звіт                        5d │                                     │
└────────────────────────────────────────────────────────────┴─────────────────────────────────────┘
 ↑↓ move  Enter resume  Tab scope  Shift+Tab agent  Esc quit  Alt+` list ↔ chat
 Shift+Enter new chat  Del delete  ←→ status  ^G group: project  ^T theme: dark";
        assert_eq!(
            screen(&mut mock_up(), 100, 21),
            local(wide).trim_start_matches('\n')
        );

        // A narrow window has no preview. Without groups each session has its project.
        let mut app = mock_up();
        ctrl(&mut app, 'g');
        let narrow = r"
 simplePicker  C:\dev\simplePicker  all projects · agent: all
  All 12   Needs 1   Working 2   Ready 1   Inactive 5
┌────────────────────────────────────────────────────────────┐
│ › █ search: title, project, your messages                  │
├────────────────────────────────────────────────────────────┤
│▎ ● claude   Ядра на asm!: find_byte и fi… simplePicker  4m │
│  ● codex    Sprite batching               game          8m │
│  ● claude   Fix auth middleware           shop-api     35m │
│  ● codex    Parser for rollout files      simplePicker  2h │
│    agy      TUI layout: две панели        simplePicker  1d │
└────────────────────────────────────────────────────────────┘
 ↑↓ move  Enter resume  Tab scope  Shift+Tab agent  Esc quit
 Shift+Enter new chat  Del delete  ←→ status  ^G group: none";
        assert_eq!(
            screen(&mut app, 62, 13),
            local(narrow).trim_start_matches('\n')
        );
    }

    #[test]
    fn tells_about_a_new_version() {
        let mut app = mock_up();
        let before = screen(&mut app, 62, 13);
        assert!(hear(&mut app, News::Update("2.1.0".parse().unwrap())));
        let screen_now = screen(&mut app, 100, 13);
        let expected = local(r" simplePicker  C:\dev\simplePicker") + &" ".repeat(11);
        let expected = expected + "  next start: version 2.1.0  all projects · agent: all";
        assert_eq!(screen_now.lines().next(), Some(&*expected));
        let buf = draw(&mut app, 100, 13);
        assert_eq!(cell(&buf, "next start").fg, app.theme.message);
        assert_eq!(screen(&mut app, 62, 13), before);
    }

    #[test]
    fn has_the_colors_of_the_mock_up() {
        let mut app = mock_up();
        write(&mut app, "и");
        let buf = draw(&mut app, 100, 28);
        let theme = app.theme;
        let color = |text| cell(&buf, text).fg;
        assert_eq!(color("● claude   Ядра"), theme.status(Status::Working));
        assert_eq!(color("● claude   Fix"), theme.status(Status::NeedsYou));
        assert_eq!(color("● codex    Parser"), theme.status(Status::Ready));
        assert_eq!(color("○ codex    Миграция"), theme.status(Status::Inactive));
        assert_eq!(color("● working"), theme.status(Status::Working));
        assert_eq!(color("claude   Fix"), theme.agent(Agent::Claude));
        assert_eq!(color("codex    Parser"), theme.agent(Agent::Codex));
        assert_eq!(color("agy      TUI"), theme.agent(Agent::Agy));
        assert_eq!(color("35m"), theme.dim);

        let background = |text| Some(cell(&buf, text).bg);
        for text in [
            "▎ ●",
            "● claude   Ядра",
            "Ядра на asm!: find_byte и find",
            " 4m ",
        ] {
            assert_eq!(background(text), theme.selected.bg, "{text}");
        }
        assert_eq!(background("и find_substr"), theme.found.bg);
        assert_eq!(background("Fix"), Some(Color::Reset));

        let active = |text| cell(&buf, text).modifier.contains(Modifier::REVERSED);
        assert!(active("All "));
        assert!(!active("Working "));
    }

    #[test]
    fn moves_through_the_list() {
        let mut app = mock_up();
        press(&mut app, KeyCode::Up);
        assert_eq!(app.selected, 0);
        press(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), "Parser for rollout files");
        ctrl(&mut app, 'n');
        assert_eq!(app.selected, 2);
        ctrl(&mut app, 'p');
        assert_eq!(app.selected, 1);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.selected, 11);
        press(&mut app, KeyCode::PageDown);
        press(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), "Поиск по логам");
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.selected, 1);
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn keeps_the_selection_on_the_screen() {
        let mut app = mock_up();
        let is_marked = |app: &mut App| {
            let screen = screen(app, 62, 13);
            screen.lines().any(|line| line.starts_with("│▎"))
        };
        let down = std::iter::repeat_n(KeyCode::Down, 14);
        for key in down {
            press(&mut app, key);
            assert!(is_marked(&mut app));
        }
        // A window that has become larger is filled.
        assert!(!screen(&mut app, 62, 13).contains("(current)"));
        assert!(screen(&mut app, 62, 40).contains("(current)"));
        for key in std::iter::repeat_n(KeyCode::Up, 14) {
            press(&mut app, key);
            assert!(is_marked(&mut app));
        }
        // The name of the first group is visible again.
        assert!(screen(&mut app, 62, 13).contains("(current)"));
    }

    #[test]
    fn filters_by_status_folder_and_agent() {
        let mut app = mock_up();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Right);
        assert_eq!(listed(&app), ["# shop-api", "Fix"]);
        assert_eq!(app.selected, 0);
        press(&mut app, KeyCode::Right);
        assert_eq!(
            listed(&app),
            ["# simplePicker (current)", "Ядра", "# game", "Sprite"]
        );
        press(&mut app, KeyCode::Tab);
        assert_eq!(listed(&app), ["# simplePicker (current)", "Ядра"]);
        assert_eq!(app.counts, [4, 0, 1, 1, 1]);
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        assert_eq!((app.tab, app.shown.len()), (0, 12));
        press(&mut app, KeyCode::Left);
        assert_eq!((app.tab, app.shown.len()), (4, 5));
        press(&mut app, KeyCode::Right);

        for (agent, sessions) in [("claude", 5), ("codex", 4), ("agy", 3), ("all", 12)] {
            press(&mut app, KeyCode::BackTab);
            assert_eq!(app.shown.len(), sessions);
            assert!(screen(&mut app, 100, 28).contains(&format!("agent: {agent}")));
        }
    }

    #[test]
    fn groups_by_folder() {
        // Windows does not distinguish letter case and slashes.
        let (drive, here, name, api) = match cfg!(windows) {
            true => (
                r"D:\",
                r"c:/DEV/simplepicker/",
                "simplepicker",
                r"c:\dev\API",
            ),
            false => ("/", "/c/dev/simplePicker/", "simplePicker", "/c/dev/api/"),
        };
        let mut app = app(vec![
            item(Agent::Agy, r"C:\dev\api", 1, "newest", &[]),
            item(Agent::Agy, r"C:\work\api", 2, "namesake", &[]),
            item(Agent::Agy, drive, 3, "drive", &[]),
            item(Agent::Agy, "", 4, "nowhere", &[]),
            item(Agent::Agy, here, 5, "here", &[]),
            item(Agent::Agy, HERE, 6, "here-too", &[]),
            item(Agent::Agy, api, 7, "older", &[]),
        ]);
        #[rustfmt::skip]
        assert_eq!(listed(&app), [
            &*format!("# {name} (current)"), "here", "here-too",
            &*local(r"# api C:\dev\api"), "newest", "older",
            &*local(r"# api C:\work\api"), "namesake",
            &*format!("# {drive}"), "drive",
            "# (no folder)", "nowhere",
        ]);
        press(&mut app, KeyCode::Down);
        ctrl(&mut app, 'g');
        assert_eq!(selected(&app), "newest");
        #[rustfmt::skip]
        assert_eq!(listed(&app), [
            "newest", "namesake", "drive", "nowhere", "here", "here-too", "older",
        ]);
    }

    #[test]
    fn searches_titles_projects_and_messages() {
        let mut app = mock_up();
        press(&mut app, KeyCode::Down);
        write(&mut app, "ORDERS shopx");
        assert_eq!(app.shown.len(), 0);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.query, "ORDERS shop");
        assert_eq!(listed(&app), ["# shop-api", "Миграция"]);
        assert_eq!(app.selected, 0);
        // In the name of the group, in the title and in the preview.
        assert_eq!(highlighted(&mut app), "shopordersorders");

        // Only in a message, with another kind of apostrophe in the title.
        press(&mut app, KeyCode::Esc);
        assert_eq!((app.query.as_str(), app.shown.len()), ("", 12));
        write(&mut app, "комп'ютер підмереж");
        assert_eq!(listed(&app), ["# labs", "Лабораторна:"]);
        assert_eq!(highlighted(&mut app), "комп’ютеркомп’ютеркомп'ютерпідмереж");

        press(&mut app, KeyCode::Esc);
        write(&mut app, "no such words");
        assert!(screen(&mut app, 100, 28).contains("│ nothing found "));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn searches_in_another_layout() {
        let mut app = mock_up();
        for (typed, meant, found) in [
            ("фгер", "auth", "Fix"),
            ("ntktuhfv", "телеграм", "Телеграм-бот:"),
            ("pdsn", "звіт", "Симплекс-метод,"),
        ] {
            write(&mut app, typed);
            assert_eq!(listed(&app).last().unwrap(), found);
            assert!(screen(&mut app, 100, 28).contains(&format!("› {typed}█  layout: {meant}")));
            assert!(highlighted(&mut app).to_lowercase().starts_with(meant));
            press(&mut app, KeyCode::Esc);
        }
        // Words that are found as they are typed stay as they are.
        write(&mut app, "asm");
        assert_eq!(app.other_layout, None);
    }

    #[test]
    fn shows_the_message_with_the_match() {
        let prompts = [
            "first title about parsers",
            "second about launching",
            "third\tone",
        ];
        let mut app = app(vec![item(Agent::Agy, HERE, 1, "Some title", &prompts)]);
        let mut preview = |query: &str| {
            press(&mut app, KeyCode::Esc);
            write(&mut app, query);
            let screen = screen(&mut app, 100, 28);
            let mut lines = screen.lines().skip_while(|line| !line.contains(" prompt "));
            let mut line = || {
                let line = lines.next().unwrap().trim_end_matches('│');
                line.rsplit('│').next().unwrap().trim().to_owned()
            };
            (line(), line())
        };
        let last = ("last prompt".to_owned(), "third    one".to_owned());
        assert_eq!(preview("title"), last);
        assert_eq!(preview("simplepicker"), last);
        let earlier = |text: &str| ("earlier prompt".to_owned(), text.to_owned());
        assert_eq!(preview("parsers"), earlier(prompts[0]));
        assert_eq!(preview("title about"), earlier(prompts[1]));
        assert_eq!(preview("first some"), earlier(prompts[0]));
        // The words are in different messages: any of them will do, the newest is better.
        assert_eq!(preview("parsers third"), last);
    }

    #[test]
    fn says_what_is_not_your_last_message() {
        for (agent, name) in [
            (Agent::Grok, "summary"),
            (Agent::Vibe, "first prompt"),
            (Agent::Qwen, "last prompt"),
        ] {
            let mut app = app(vec![item(agent, HERE, 1, "title", &["text"])]);
            let screen = screen(&mut app, 100, 28);
            assert!(screen.contains(&format!("│ {name} ")), "{screen}");
        }
    }

    #[test]
    fn shows_the_match_in_a_long_message() {
        for words in (0..40).chain([500]) {
            let filler = "много разных слов\nи строк ".repeat(words);
            let prompt = format!(r"{filler}C:\a\very\long\path\with\the\needle\in\it {filler}");
            let mut app = app(vec![item(Agent::Agy, HERE, 1, "Title", &[&prompt])]);
            write(&mut app, "needle");
            assert_eq!(highlighted(&mut app), "needle", "{words}");
        }
    }

    /// This folder cannot exist, so nothing is started.
    const GONE: &str = r"C:\dev\<gone>";
    const OPENED: &str = if cfg!(windows) {
        r"folder not found: C:\dev\<gone>"
    } else {
        "folder not found: /c/dev/<gone>"
    };

    #[test]
    fn asks_before_opening_an_open_session() {
        let mut app = app(vec![
            item(Agent::Claude, GONE, 1, "open", &[]),
            item(Agent::Claude, GONE, 2, "closed", &[]),
        ]);
        tell(
            &mut app,
            Agent::Claude,
            &[("open-1", Some(Status::Working))],
        );
        let question =
            "\n This session is already open (working).\n Enter: open anyway   Esc: cancel";
        let error = format!("\n {OPENED}");

        press(&mut app, KeyCode::Enter);
        let buf = draw(&mut app, 100, 28);
        assert_eq!(cell(&buf, "This session is").fg, app.theme.message);
        assert!(screen(&mut app, 100, 28).ends_with(question));
        press(&mut app, KeyCode::Enter);
        assert!(screen(&mut app, 100, 28).trim_end().ends_with(&error));

        // Any other key takes the question back.
        for key in [KeyCode::Esc, KeyCode::Up, KeyCode::Backspace] {
            press(&mut app, KeyCode::Enter);
            press(&mut app, key);
            assert!(screen(&mut app, 100, 28).ends_with("theme: dark"));
            press(&mut app, KeyCode::Enter);
            assert!(screen(&mut app, 100, 28).ends_with(question));
        }
        // The answer is about the session that was asked about.
        let both = ["open-1", "closed-2"].map(|id| (id, Some(Status::Working)));
        tell(&mut app, Agent::Claude, &both);
        app.selected = 1;
        press(&mut app, KeyCode::Enter);
        assert!(screen(&mut app, 100, 28).ends_with(question));

        // A closed one is opened at once.
        tell(&mut app, Agent::Claude, &both[..1]);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(screen(&mut app, 100, 28).trim_end().ends_with(&error));
    }

    #[test]
    fn opens_a_sleeping_session_at_once() {
        let mut app = app(vec![item(Agent::Claude, GONE, 1, "one", &[])]);
        let asleep = Open {
            status: Some(Status::Ready),
            asleep: true,
            ..Open::default()
        };
        let report = Report {
            answered: true,
            open: HashMap::from([("one-1".to_owned(), asleep)]),
        };
        hear(&mut app, News::Statuses(0, Agent::Claude, report));
        // It waits for you, so it is ready, but it is not open anywhere.
        assert_eq!(app.counts, [1, 0, 0, 1, 0]);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.message.as_deref(), Some(OPENED));
    }

    #[test]
    fn follows_the_statuses() {
        let mut app = app(vec![
            item(Agent::Claude, HERE, 1, "one", &["message"]),
            item(Agent::Claude, HERE, 2, "two", &["message"]),
            item(Agent::Codex, HERE, 3, "three", &["message"]),
            item(Agent::Agy, HERE, 4, "four", &["message"]),
        ]);
        let circles = |app: &mut App| -> String {
            let buf = draw(app, 100, 28);
            let circle = |y| buf[(3, y)].symbol().to_owned();
            (6..10).map(circle).collect()
        };
        // All are closed. Agy does not answer.
        assert_eq!(circles(&mut app), "○○○ ");
        assert_eq!(app.counts, [4, 0, 0, 0, 3]);

        // Nothing has to be drawn again if nothing has changed.
        let working = [("two-2", Some(Status::Working))];
        assert!(tell(&mut app, Agent::Claude, &working));
        assert!(!tell(&mut app, Agent::Claude, &working));
        assert_eq!(circles(&mut app), "○●○ ");
        assert_eq!(app.counts, [4, 0, 1, 0, 2]);

        press(&mut app, KeyCode::Down);
        assert!(!screen(&mut app, 100, 28).contains("reason"));
        tell(
            &mut app,
            Agent::Claude,
            &[("two-2", Some(Status::NeedsYou))],
        );
        let text = screen(&mut app, 100, 28);
        assert!(text.contains("│ ● needs you · claude "), "{text}");
        assert!(text.contains("│ reason  permission prompt "), "{text}");
        let buf = draw(&mut app, 100, 28);
        assert_eq!(
            cell(&buf, "● needs you").fg,
            app.theme.status(Status::NeedsYou)
        );
        assert_eq!(
            cell(&buf, "permission prompt").fg,
            app.theme.status(Status::NeedsYou)
        );
        assert_eq!(cell(&buf, "reason").fg, app.theme.dim);

        // The agent does not answer any more: its circles are gone, the others stay.
        hear(
            &mut app,
            News::Statuses(0, Agent::Claude, Report::default()),
        );
        assert_eq!(circles(&mut app), "  ○ ");
        assert_eq!(app.counts, [4, 0, 0, 0, 1]);
        assert!(screen(&mut app, 100, 28).contains("│ claude "));
    }

    #[test]
    fn ignores_empty_and_unchanged_status_reports_without_redraw() {
        let mut app = app(vec![item(Agent::Claude, GONE, 1, "one", &[])]);
        // Empty unanswered report for an agent with no sessions records heard() without redraw.
        let empty = News::Statuses(app.round, Agent::Kimi, Report::default());
        assert!(!hear(&mut app, empty));
        assert!(app.heard(Agent::Kimi));

        // Same report on a new round updates heard() without redraw when nothing is waiting.
        app.round += 1;
        assert!(!app.heard(Agent::Claude));
        assert!(!tell(&mut app, Agent::Claude, &[]));
        assert!(app.heard(Agent::Claude));

        // Same report on a new round triggers redraw while checking a pending question for it.
        app.round += 1;
        press(&mut app, KeyCode::Enter);
        assert!(app.checking);
        assert!(tell(&mut app, Agent::Claude, &[]));

        // Changing a report for an agent with visible sessions triggers redraw.
        assert!(tell(
            &mut app,
            Agent::Claude,
            &[("one-1", Some(Status::Working))]
        ));
    }

    #[test]
    fn keeps_the_selection_when_statuses_change() {
        let mut app = mock_up();
        for _ in 0..2 {
            press(&mut app, KeyCode::Right);
        }
        press(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), "Sprite batching");
        // The other one in this tab is done.
        tell(&mut app, Agent::Claude, &[]);
        assert_eq!(listed(&app), ["# game", "Sprite"]);
        assert_eq!(selected(&app), "Sprite batching");
        tell(&mut app, Agent::Codex, &[]);
        assert_eq!(selected(&app), "");
        assert!(screen(&mut app, 100, 28).contains("nothing found"));
    }

    #[test]
    fn waits_for_the_agent_before_opening() {
        let mut app = app(vec![
            item(Agent::Claude, GONE, 1, "one", &[]),
            item(Agent::Claude, GONE, 2, "two", &[]),
            item(Agent::Agy, GONE, 3, "three", &[]),
        ]);
        let checking = "\n Checking whether this session is already open…\n \
            Enter: open without checking   Esc: cancel";
        // The picker is back on the screen: what was said before is still shown…
        app.round += 1;
        assert!(!tell_late(&mut app));
        assert_eq!(app.counts, [3, 0, 0, 0, 2]);
        // …but the session could have been opened since then.
        press(&mut app, KeyCode::Enter);
        assert!(screen(&mut app, 100, 28).ends_with(checking));
        assert!(matches!(app.go_on(), Action::Stay));
        assert!(screen(&mut app, 100, 28).ends_with(checking));
        // It has not.
        assert!(tell(&mut app, Agent::Claude, &[]));
        app.go_on();
        assert_eq!(app.message.as_deref(), Some(OPENED));

        // It has.
        app.round += 1;
        press(&mut app, KeyCode::Enter);
        tell(&mut app, Agent::Claude, &[("one-1", Some(Status::Ready))]);
        app.go_on();
        assert!(app.message.as_ref().unwrap().contains("open (ready)"));
        // This question is not taken back by the next report.
        tell(&mut app, Agent::Claude, &[]);
        app.go_on();
        assert!(app.message.as_ref().unwrap().contains("open (ready)"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.message.as_deref(), Some(OPENED));

        // Any other key cancels, a second Enter does not wait.
        app.round += 1;
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);
        tell(&mut app, Agent::Claude, &[]);
        app.go_on();
        assert_eq!(app.message, None);
        app.round += 1;
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.message.as_deref(), Some(OPENED));

        // Only the session that was chosen is opened.
        app.tab = 4;
        app.filter();
        press(&mut app, KeyCode::Enter);
        tell(&mut app, Agent::Claude, &[("one-1", Some(Status::Working))]);
        assert_eq!(selected(&app), "two");
        app.go_on();
        assert_eq!(app.message, None);

        // Agy does not know, so there is nothing to wait for.
        app.tab = 0;
        app.filter();
        app.round += 1;
        press(&mut app, KeyCode::PageDown);
        press(&mut app, KeyCode::Enter);
        assert!(app.checking);
        let report = News::Statuses(app.round, Agent::Agy, Report::default());
        hear(&mut app, report);
        app.go_on();
        assert_eq!(app.message.as_deref(), Some(OPENED));
    }

    /// An answer to a question from the time before.
    fn tell_late(app: &mut App) -> bool {
        let report = Report::default();
        hear(app, News::Statuses(app.round - 1, Agent::Claude, report))
    }

    #[test]
    fn codex_sessions_closed_here_are_not_ready() {
        let ready = [("one-1", Some(Status::Ready))];
        let codex = || {
            let mut app = app(vec![item(Agent::Codex, GONE, 1, "one", &[])]);
            // It was not open anywhere. You open it and close it again.
            let chat = open(&mut app);
            end(&mut app, chat, "");
            app
        };
        let mut app = codex();
        for _ in 0..2 {
            tell(&mut app, Agent::Codex, &ready);
            assert_eq!(app.counts, [1, 0, 0, 0, 1]);
        }
        // It can be opened again without a question, and it is still known where it was open.
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.message.as_deref(), Some(OPENED));
        let chat = open(&mut app);
        tell(&mut app, Agent::Codex, &ready);
        assert_eq!(app.counts, [1, 0, 0, 1, 0]);
        end(&mut app, chat, "");
        assert_eq!(app.counts, [1, 0, 0, 0, 1]);
        tell(&mut app, Agent::Codex, &ready);
        assert_eq!(app.counts, [1, 0, 0, 0, 1]);
        // It is gone and then open again: this is another window.
        tell(&mut app, Agent::Codex, &[]);
        tell(&mut app, Agent::Codex, &ready);
        assert_eq!(app.counts, [1, 0, 0, 1, 0]);

        // The work goes on without a window, and there is an answer.
        let mut app = codex();
        tell(&mut app, Agent::Codex, &[("one-1", Some(Status::Working))]);
        assert_eq!(app.counts, [1, 0, 1, 0, 0]);
        tell(&mut app, Agent::Codex, &ready);
        assert_eq!(app.counts, [1, 0, 0, 1, 0]);

        // Codex would have closed it by now.
        let mut app = codex();
        for at in app.closed.values_mut() {
            *at -= CODEX_KEEPS;
        }
        tell(&mut app, Agent::Codex, &ready);
        assert_eq!(app.counts, [1, 0, 0, 1, 0]);
    }

    fn pressed(place: u32, modifiers: KeyModifiers, is_down: bool) -> Press {
        Press {
            place,
            modifiers,
            is_down,
            is_sent: false,
            key: None,
        }
    }

    fn record(place: u32, is_alt: bool, is_down: bool) -> Press {
        let alt = [KeyModifiers::NONE, KeyModifiers::ALT][usize::from(is_alt)];
        pressed(place, alt, is_down)
    }

    /// Where a hot key leads. The key is let go of afterwards.
    fn hot(app: &mut App, place: u32) -> Option<usize> {
        let action = app.hot_key(record(place, place != 88, true)).unwrap();
        assert!(app.hot_key(record(place, false, false)).is_none());
        match action {
            Action::Show(Choice::Switch(key)) => Some(key),
            _ => None,
        }
    }

    #[test]
    fn switches_between_chats() {
        let titles: Vec<_> = (0..12).map(|n| format!("chat{n}")).collect();
        let items = titles
            .iter()
            .map(|title| item(Agent::Agy, GONE, 1, title, &[]));
        let mut app = app(items.collect());
        assert_eq!((hot(&mut app, 2), hot(&mut app, 41)), (None, None));
        for (n, title) in titles.iter().enumerate() {
            let place = app
                .items
                .iter()
                .position(|item| item.session.title == *title);
            app.selected = app.shown.iter().position(|&i| Some(i) == place).unwrap();
            assert_eq!(open(&mut app), n);
            assert_eq!(selected(&app), title);
        }
        // The digits from 1 to 0, there is nothing for the last two.
        for n in 0..10 {
            assert_eq!(hot(&mut app, n as u32 + 2), Some(n));
        }
        let numbers = |app: &App| -> Vec<_> { app.chats.iter().map(|chat| chat.number).collect() };
        assert_eq!(numbers(&app)[9..], [Some(10), None, None]);
        // The key before 1 and F12 lead to the last one.
        assert_eq!((hot(&mut app, 41), hot(&mut app, 88)), (Some(11), Some(11)));
        // The others keep their numbers, and the next chat gets the one that is free.
        end(&mut app, 2, "");
        end(&mut app, 11, "agy ended with exit code: 1.");
        assert_eq!(app.message.as_deref(), Some("agy ended with exit code: 1."));
        assert_eq!(hot(&mut app, 41), None);
        assert_eq!(numbers(&app)[..3], [Some(1), Some(2), Some(4)]);
        assert_eq!(numbers(&app)[9..], [Some(3)]);
        assert_eq!(hot(&mut app, 4), Some(10));

        // Other keys are not hot, a held one is one press.
        assert!(app.hot_key(record(2, false, true)).is_none());
        assert!(app.hot_key(record(12, true, true)).is_none());
        for expected in [true, false, false] {
            let action = app.hot_key(record(2, true, true)).unwrap();
            assert_eq!(matches!(action, Action::Show(Choice::Switch(0))), expected);
        }

        // The chat that was on the screen stays selected, also if it has ended there.
        app.last_chat = Some(5);
        app.select_last_chat();
        assert_eq!(selected(&app), "chat5");
        end(&mut app, 5, "");
        app.came_back();
        assert_eq!(selected(&app), "chat5");
    }

    /// The first chat with this agent, its session has this status. Returns what comes from there.
    fn chat_with(app: &mut App, status: Status) -> io::PipeReader {
        let (from_here, orders) = io::pipe().unwrap();
        let new = New {
            agent: Agent::Agy,
            id: Some("one-0".to_owned()),
            command: launch::new_chat(Path::new("agent"), Path::new("folder")),
            is_only_here: true,
        };
        let orders = crate::system::Handle::from(orders);
        app.add_chat(Chat::new(7, new, orders.into()));
        app.came_back();
        let open = Open {
            status: Some(status),
            ..Open::default()
        };
        let report = Report {
            answered: true,
            open: HashMap::from([("one-0".to_owned(), open)]),
        };
        hear(app, News::Statuses(app.round, Agent::Agy, report));
        from_here
    }

    #[test]
    fn closes_a_chat() {
        let is_closed = |app: &mut App, orders: &mut io::PipeReader| {
            app.chats.clear();
            matches!(Message::receive(orders), Ok(Message::Close))
        };
        for (status, question) in [
            (Status::Ready, ""),
            (Status::Working, "still working"),
            (Status::NeedsYou, "waiting for you"),
        ] {
            let new = || app(vec![item(Agent::Agy, GONE, 1, "one", &[])]);
            let mut app = new();
            let mut orders = chat_with(&mut app, status);
            ctrl(&mut app, 'ц');
            if !question.is_empty() {
                let message = app.message.clone().unwrap();
                assert!(message.contains(question), "{message}");
                press(&mut app, KeyCode::Esc);
                assert!(app.message.is_none());
                ctrl(&mut app, 'w');
                press(&mut app, KeyCode::Enter);
            }
            assert!(app.message.is_none());
            assert!(is_closed(&mut app, &mut orders), "{status:?}");

            let mut app = new();
            let mut orders = chat_with(&mut app, status);
            ctrl(&mut app, 'w');
            press(&mut app, KeyCode::Esc);
            assert_eq!(is_closed(&mut app, &mut orders), question.is_empty());
        }
        // Something is typed in it.
        let mut app = app(vec![item(Agent::Agy, GONE, 1, "one", &[])]);
        let mut orders = chat_with(&mut app, Status::Ready);
        app.chats[0].draft.see(&Input::Other("not sent"));
        ctrl(&mut app, 'w');
        assert!(app.message.as_ref().unwrap().contains("have not sent"));
        assert!(!is_closed(&mut app, &mut orders));
        // There is no chat any more.
        ctrl(&mut app, 'w');
        assert_eq!(
            app.message.as_deref(),
            Some("This session is not open here.")
        );
    }

    #[test]
    fn closes_a_chat_when_the_agent_has_answered() {
        for (status, is_closed) in [(Status::Ready, true), (Status::Working, false)] {
            let mut app = app(vec![item(Agent::Agy, GONE, 1, "one", &[])]);
            let mut orders = chat_with(&mut app, status);
            let (_, report) = app.reports.remove(&Agent::Agy).unwrap();
            app.round += 1;
            ctrl(&mut app, 'w');
            assert!(app.message.as_ref().unwrap().starts_with("Checking"));
            let report = News::Statuses(app.round, Agent::Agy, report);
            hear(&mut app, report);
            assert!(matches!(app.go_on(), Action::Stay));
            assert_eq!(app.message.is_none(), is_closed);
            app.chats.clear();
            assert_eq!(Message::receive(&mut orders).is_ok(), is_closed);
        }
    }

    #[test]
    fn gives_numbers_to_chats() {
        let titles: Vec<_> = (0..12).map(|n| format!("chat{n}")).collect();
        let new = |title: &String| item(Agent::Agy, GONE, 1, title, &[]);
        let mut app = app(titles.iter().map(new).collect());
        let select = |app: &mut App, title: &str| {
            let mut shown = app.shown.iter();
            let place = shown.position(|&i| app.items[i].session.title == title);
            app.selected = place.unwrap();
        };
        let give = |app: &mut App, title: &str, place: u32| {
            select(app, title);
            let action = app.hot_key(pressed(place, KeyModifiers::CONTROL, true));
            assert!(matches!(action, Some(Action::Stay)));
        };
        for title in &titles[..11] {
            select(&mut app, title);
            open(&mut app);
        }
        let numbers = |app: &App| -> Vec<_> { app.chats.iter().map(|chat| chat.number).collect() };
        // They change places, also with one that has no number.
        give(&mut app, "chat0", 4);
        assert_eq!(numbers(&app)[..3], [Some(3), Some(2), Some(1)]);
        give(&mut app, "chat10", 11);
        assert_eq!(numbers(&app)[9..], [None, Some(10)]);
        give(&mut app, "chat10", 11);
        assert_eq!(numbers(&app)[9..], [None, Some(10)]);
        // Nobody has this number, and the one that is left goes to the next chat.
        end(&mut app, 9, "");
        end(&mut app, 4, "");
        give(&mut app, "chat0", 6);
        assert_eq!(numbers(&app)[..3], [Some(5), Some(2), Some(1)]);
        give(&mut app, "chat11", 2);
        assert!(app.message.take().unwrap().starts_with("Only open chats"));
        // With other keys it means something else.
        const CONTROL: KeyModifiers = KeyModifiers::CONTROL;
        for modifiers in [
            KeyModifiers::NONE,
            KeyModifiers::ALT,
            CONTROL | KeyModifiers::SHIFT,
            CONTROL | KeyModifiers::ALT,
        ] {
            assert!(app.hot_key(pressed(12, modifiers, true)).is_none());
        }
        assert_eq!(numbers(&app)[..3], [Some(5), Some(2), Some(1)]);
    }

    #[test]
    fn keys_in_a_chat_are_for_the_agent() {
        let items = ["one", "two"].map(|title| item(Agent::Agy, GONE, 1, title, &[]));
        let mut app = app(items.into());
        assert_eq!((open(&mut app), open(&mut app)), (0, 1));
        let now = Instant::now();
        // What the first chat gets, and where it leads.
        let mut typed = |text: &str, quiet: &mut Option<Quiet>, now| {
            let mut left = None;
            let mut input = String::new();
            for part in chat::parts(text) {
                match app.meaning(&part, 0, quiet, now) {
                    Meaning::Agent(text) => input += text,
                    Meaning::Leave(next) => left = Some(next),
                    Meaning::Nothing => {}
                }
            }
            (input, left)
        };
        let press =
            |(code, place, state): (u32, u32, u32)| format!("\x1b[{code};{place};0;1;{state};1_");
        let release =
            |(code, place, state): (u32, u32, u32)| format!("\x1b[{code};{place};0;0;{state};1_");
        let tap = |key| press(key) + &release(key);
        let (one, two, list) = ((49, 2, 2), (50, 3, 2), (192, 41, 2));

        // Everything but the hot keys goes on, also text and answers of the terminal.
        let text = tap((65, 30, 0)) + "text\x1b[1;1R\x1b[200~";
        assert_eq!(typed(&text, &mut None, now), (text.clone(), None));
        // Its own number does nothing, and neither does one that no chat has.
        let nothing = (String::new(), None);
        assert_eq!(typed(&tap(one), &mut None, now), nothing);
        assert_eq!(typed(&tap((51, 4, 2)), &mut None, now), nothing);
        let to_other = (String::new(), Some(Some(1)));
        assert_eq!(typed(&tap(two), &mut None, now), to_other);
        let to_list = (String::new(), Some(None));
        assert_eq!(typed(&press(list), &mut None, now), to_list);
        // It is held down until it is let go of, even if that is told without Alt.
        assert_eq!(typed(&press(list), &mut None, now), nothing);
        typed(&release((192, 41, 0)), &mut None, now);
        assert_eq!(typed(&press(list), &mut None, now), to_list);

        // Right after an Enter only the answers go on, and the hot keys work.
        let mut quiet = Some(Quiet::new(false, now));
        let (enter, answer) = ((13, 28, 0), "\x1b[1;1R");
        let text = tap(enter) + "\r" + answer;
        assert_eq!(typed(&text, &mut quiet, now), (answer.to_owned(), None));
        assert_eq!(typed(&tap(two), &mut quiet, now), to_other);
        let later = now + QUIET;
        assert_eq!(typed(&tap(enter), &mut quiet, later), (tap(enter), None));
        assert!(quiet.is_none());
    }

    #[test]
    fn late_input_of_a_chat_is_not_for_the_list() {
        let mut app = app(vec![item(Agent::Agy, GONE, 1, "one", &[])]);
        let key = pressed(46, KeyModifiers::CONTROL, true);
        let answer = Press {
            is_sent: true,
            ..pressed(0, KeyModifiers::NONE, true)
        };
        assert!(!app.is_late(key) && !app.is_late(answer));
        let chat = open(&mut app);
        app.held.press(41, Instant::now());
        app.leave_out("\x1b[192;41;96;0;2;1_");
        assert!(app.held.press(41, Instant::now()), "it was let go of");
        assert!(!app.is_late(key) && app.is_late(answer));
        // The agent has ended instead.
        end(&mut app, chat, "");
        assert!(app.is_late(key) && app.is_late(answer));
        app.left = Instant::now().checked_sub(QUIET);
        assert!(!app.is_late(key) && !app.is_late(answer));
    }

    #[test]
    fn shows_the_numbers_of_chats() {
        let mut app = mock_up();
        press(&mut app, KeyCode::Down);
        let chat = open(&mut app);
        app.chats[0].number = Some(10);
        let text = screen(&mut app, 100, 28);
        for row in [
            "\n│   ● claude   Ядра на asm!: find_byte и find_substr      4m │",
            "\n│▎0 ● codex    Parser for rollout files                   2h │",
        ] {
            assert!(text.contains(row), "{text}");
        }
        app.chats[0].number = None;
        assert!(screen(&mut app, 100, 28).contains("\n│▎+ ● codex    Parser"));
        // Enter returns to it without a question.
        let action = press(&mut app, KeyCode::Enter);
        assert!(matches!(action, Action::Show(Choice::Open(key)) if key == chat));
        end(&mut app, chat, "");
        assert!(
            screen(&mut app, 100, 28).contains("\n│▎ ● codex    Parser") || app.chats.is_empty()
        );
    }

    #[test]
    fn a_new_chat_is_in_the_list_before_it_has_a_log() {
        let mut app = app(vec![item(Agent::Kimi, HERE, 1, "old", &["message"])]);
        let new = |agent| New {
            agent,
            id: None,
            command: launch::new_chat(Path::new("agent"), Path::new(HERE)),
            is_only_here: true,
        };
        for agent in [Agent::Claude, Agent::Codex] {
            start(&mut app, new(agent));
            tell(&mut app, agent, &[]);
        }
        assert_eq!(
            listed(&app),
            ["# simplePicker (current)", "new", "new", "old"]
        );
        // The last one is selected. Nobody else has them, and they wait for you.
        assert_eq!(app.current().unwrap().session.agent, Agent::Codex);
        assert_eq!(app.counts, [3, 0, 0, 2, 0]);
        assert!(matches!(press(&mut app, KeyCode::Delete), Action::Stay));
        assert!(app.message.take().unwrap().contains("is open here"));

        // The log of Codex appears, and the selection stays on the chat.
        let read = |app: &mut App, agent, title| {
            let mut item = item(agent, HERE, 0, title, &["message"]);
            item.session.updated = SystemTime::now();
            hear(app, News::Read(Box::new(item)));
        };
        app.chats[1].visits.start();
        read(&mut app, Agent::Codex, "begun");
        assert_eq!(selected(&app), "begun");
        assert_eq!(app.chats[1].id, "begun-0");
        assert_eq!(listed(&app).len(), 4);
        // Another agent, or the same one in another folder.
        read(&mut app, Agent::Agy, "other");
        assert_eq!(app.chats[0].id, "new chat 0");
        // A command of the agent has started one more session.
        read(&mut app, Agent::Codex, "after /new");
        assert_eq!(app.chats[1].id, "after /new-0");
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Action::Show(Choice::Open(1))
        ));
        // You have switched to another chat right after the first message in a new one.
        app.chats[1].visits.end();
        start(&mut app, new(Agent::Codex));
        app.chats[1].visits.start();
        read(&mut app, Agent::Codex, "first");
        assert_eq!(app.chats[2].id, "first-0");
        read(&mut app, Agent::Codex, "second");
        let ids = [&app.chats[1].id, &app.chats[2].id];
        assert_eq!(ids, ["second-0", "first-0"]);
        end(&mut app, 2, "");

        end(&mut app, 1, "");
        end(&mut app, 0, "");
        assert_eq!(app.items.iter().filter(|item| item.is_new_chat).count(), 0);
    }

    /// Reads the made-up sessions in the folders of the agents.
    fn read_all(app: &mut App) {
        let (sender, news) = mpsc::channel();
        let tell = |report| sender.send(report).unwrap();
        Told::default().look(&app.roots, true, &tell);
        app.hear(&news);
    }

    #[test]
    fn finds_the_session_of_a_new_chat_in_a_shared_database() {
        let dir = TempDir::new("tui-shared");
        let mut app = App::new(dir.0.clone(), sources::roots(&dir.0));
        let kiro = app.roots.kiro_data.join("data.sqlite3");
        let hermes = app.roots.hermes.clone();
        let database = |file: &Path, sql: &str| {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            Connection::open(file).unwrap().execute_batch(sql).unwrap();
        };
        // Both are older than the chats.
        database(
            &kiro,
            "CREATE TABLE conversations_v2
                (key TEXT, conversation_id TEXT, value TEXT, updated_at INTEGER)",
        );
        let sql = "CREATE TABLE sessions (id TEXT, source TEXT, started_at REAL)";
        database(&hermes, sql);
        thread::sleep(Duration::from_millis(50));

        let new = |agent, folder: &str| New {
            agent,
            id: None,
            command: launch::new_chat(Path::new("agent"), &dir.0.join(folder)),
            is_only_here: true,
        };
        let now = || {
            // The databases have milliseconds.
            thread::sleep(Duration::from_millis(5));
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
            now.unwrap()
        };
        let chat = start(&mut app, new(Agent::Kiro, "here"));
        let here = dir.0.join("here").display().to_string();
        let updated = now().as_millis();
        let row = format!("('{here}', 'kiro-1', '{{}}', {updated})");
        database(&kiro, &format!("INSERT INTO conversations_v2 VALUES {row}"));
        read_all(&mut app);
        assert_eq!((app.items.len(), &*app.chats[0].id), (1, "kiro-1"));
        assert!(
            matches!(press(&mut app, KeyCode::Enter), Action::Show(Choice::Open(key)) if key == chat)
        );

        // Hermes does not tell the folder. With one new chat there is no doubt.
        let begin = |id: &str| {
            let row = format!("('{id}', 'cli', {})", now().as_secs_f64());
            database(&hermes, &format!("INSERT INTO sessions VALUES {row}"));
        };
        start(&mut app, new(Agent::Hermes, "one"));
        begin("20261229_174500_first");
        read_all(&mut app);
        assert_eq!(app.items.len(), 2);
        assert_eq!(app.chats[1].id, "20261229_174500_first");
        // This one may be from another window: the chat has its own session already.
        begin("20261229_174501_other");
        read_all(&mut app);
        assert_eq!(app.chats[1].id, "20261229_174500_first");
        // And with two new chats nobody knows whose it is.
        for folder in ["two", "three"] {
            start(&mut app, new(Agent::Hermes, folder));
        }
        begin("20261229_174502_either");
        read_all(&mut app);
        assert!(app.chats[2..].iter().all(|chat| chat.is_new));
        assert_eq!(app.items.len(), 6);
    }

    #[test]
    fn finds_the_session_of_a_chat_by_its_process() {
        let me = std::process::id();
        let host = console::host(me);
        let mut app = app(vec![
            item(Agent::Claude, HERE, 1, "one", &[]),
            item(Agent::Claude, HERE, 2, "two", &[]),
        ]);
        let chat = open(&mut app);
        hear(
            &mut app,
            News::Chat(chat, chat::Event::Started(host.unwrap_or_default())),
        );
        let mut tell = |id: &str, process| {
            let open = Open {
                status: Some(Status::Working),
                process: Some(process),
                ..Open::default()
            };
            let report = Report {
                answered: true,
                open: HashMap::from([(id.to_owned(), open)]),
            };
            hear(&mut app, News::Statuses(1, Agent::Claude, report));
            (app.chats[0].id.clone(), selected(&app).to_owned())
        };
        let expect = |id: &str, title: &str| (id.to_owned(), title.to_owned());
        assert_eq!(tell("one-1", me), expect("one-1", "one"));
        // Another window.
        assert_eq!(tell("two-2", 4), expect("one-1", "one"));
        if host.is_some() {
            // You have chosen another session in the agent itself.
            assert_eq!(tell("two-2", me), expect("two-2", "two"));
            // It has no log yet.
            assert_eq!(tell("three", me), expect("three", "new chat"));
        }
    }

    #[test]
    fn sessions_open_elsewhere_stay_ready() {
        for agent in [Agent::Codex, Agent::Claude] {
            let mut app = app(vec![item(agent, GONE, 1, "one", &[])]);
            // It is open in another window, or it is not known whether it is.
            let ready = [("one-1", Some(Status::Ready))];
            for is_known in [true, false] {
                if is_known {
                    tell(&mut app, agent, &ready);
                }
                press(&mut app, KeyCode::Enter);
                press(&mut app, KeyCode::Enter);
                assert_eq!(app.message.as_deref(), Some(OPENED));
                let chat = open(&mut app);
                end(&mut app, chat, "");
                tell(&mut app, agent, &ready);
                assert_eq!(app.counts, [1, 0, 0, 1, 0]);
                app.round += 1;
            }
        }
        // A session of Claude Code that goes on in the background is really open.
        let mut app = app(vec![item(Agent::Claude, GONE, 1, "one", &[])]);
        let chat = open(&mut app);
        end(&mut app, chat, "");
        assert_eq!(app.counts, [1, 0, 0, 0, 1]);
        tell(&mut app, Agent::Claude, &[("one-1", Some(Status::Ready))]);
        assert_eq!(app.counts, [1, 0, 0, 1, 0]);
    }

    #[test]
    fn opens_without_a_question_if_nothing_is_known() {
        let mut app = app(vec![item(Agent::Claude, GONE, 1, "one", &[])]);
        hear(
            &mut app,
            News::Statuses(0, Agent::Claude, Report::default()),
        );
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.message.as_deref(), Some(OPENED));

        // Open somewhere, but nobody says what it is doing.
        tell(&mut app, Agent::Claude, &[("one-1", None)]);
        assert_eq!(app.counts, [1, 0, 0, 0, 0]);
        press(&mut app, KeyCode::Enter);
        let question = "\n This session is already open in another program.\n Enter: open anyway   Esc: cancel";
        assert!(screen(&mut app, 100, 28).ends_with(question));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.message.as_deref(), Some(OPENED));
    }

    #[test]
    fn opens_an_unread_session_in_its_last_folder() {
        let dir = TempDir::new("tui-unread");
        let log = dir.0.join("rollout.jsonl");
        let moved = json!({"cwd": local(r"C:\dev\<moved>")});
        let line = json!({"type": "turn_context", "payload": moved}).to_string();
        fs::write(&log, line).unwrap();
        let mut unread = item(Agent::Codex, r"C:\dev\<old>", 1, "unread", &[]);
        unread.prompts = None;
        unread.session.logs = vec![Log {
            path: log,
            until: None,
        }];
        let mut app = app(vec![unread]);
        press(&mut app, KeyCode::Enter);
        let message = app.message.as_deref();
        assert_eq!(message, Some(&*local(r"folder not found: C:\dev\<moved>")));
    }

    /// Two sessions of each of these agents, the first one is selected. Their logs exist.
    fn with_logs(dir: &TempDir, agents: &[Agent]) -> App {
        let mut items = Vec::new();
        for (n, &agent) in agents.iter().enumerate() {
            for (title, minutes) in [("one", n as u64), ("two", 50 + n as u64)] {
                let mut item = item(agent, GONE, minutes, title, &[]);
                let path = match agent {
                    Agent::Codex => {
                        item.session.id = codex_id(minutes);
                        let name =
                            format!("rollout-2026-12-27T00-00-00-{}.jsonl", codex_id(minutes));
                        dir.0.join(".codex").join("sessions").join(name)
                    }
                    _ => dir.0.join(&item.session.id).join("log.jsonl"),
                };
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, "").unwrap();
                item.session.logs = vec![Log { path, until: None }];
                items.push(item);
            }
        }
        let mut app = app(items);
        app.roots = sources::roots(&dir.0);
        app
    }

    /// The agent has said once more what is open, in this round or a `later` one.
    fn answer(app: &mut App, later: usize, agent: Agent) {
        let round = app.round + later;
        hear(app, News::Asked(round, agent));
    }

    /// Confirms the question. The agent says once more what is open, and that is the same.
    fn confirm(app: &mut App) -> Action {
        let agent = app.current().unwrap().session.agent;
        assert!(matches!(press(app, KeyCode::Enter), Action::Ask(asked) if asked == agent));
        assert!(matches!(app.go_on(), Action::Stay));
        answer(app, 0, agent);
        app.go_on()
    }

    fn codex_id(n: u64) -> String {
        format!("01a20000-0000-7000-8000-0000000000{n:02}")
    }

    const DELETE: &str = if cfg!(windows) {
        "Delete this session?\nEnter: move it to the Recycle Bin   Esc: cancel"
    } else {
        "Delete this session?\nEnter: move it to the Trash   Esc: cancel"
    };

    #[test]
    fn deletes_a_session_after_a_question() {
        let dir = TempDir::new("tui-delete");
        let mut app = with_logs(&dir, &[Agent::Claude]);
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.message.as_deref(), Some(DELETE));
        // Any other key takes the question back, and Enter means again what it always does.
        for key in [KeyCode::Esc, KeyCode::Up, KeyCode::Left, KeyCode::Right] {
            press(&mut app, KeyCode::Delete);
            press(&mut app, key);
            assert!(app.message.is_none() && app.asked.is_none());
            app.tab = 0;
            app.filter();
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.message.as_deref(), Some(OPENED));
        }

        press(&mut app, KeyCode::Delete);
        let Action::Delete(id, files) = confirm(&mut app) else {
            panic!("nothing is deleted");
        };
        assert_eq!(id, (Agent::Claude, "one-0".to_owned()));
        assert_eq!(files, [dir.0.join("one-0").join("log.jsonl")]);

        // It did not work, so the session is still there.
        app.forget(&id, 1, Err("Nothing is deleted: why".to_owned()));
        assert_eq!((app.shown.len(), selected(&app)), (2, "one"));
        assert_eq!(app.message.as_deref(), Some("Nothing is deleted: why"));
        app.forget(&id, 1, Ok(()));
        assert_eq!((app.shown.len(), selected(&app)), (1, "two"));
        let trash = trash::NAME;
        let done = &format!("\n Deleted. You can restore it from the {trash}.");
        assert!(screen(&mut app, 100, 28).trim_end().ends_with(done));

        // The second of two quick Enters is not for the session that is selected now.
        press(&mut app, KeyCode::Enter);
        assert!(screen(&mut app, 100, 28).trim_end().ends_with(done));
        app.deleted = Some(Instant::now() - QUIET);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.message.as_deref(), Some(OPENED));

        app.forget(&(Agent::Claude, "two-50".to_owned()), 7, Ok(()));
        let done = format!("Deleted. To restore it, take all 7 items back from the {trash}.");
        assert_eq!(app.message, Some(done));
        assert_eq!((app.shown.len(), app.selected), (0, 0));
        assert!(matches!(press(&mut app, KeyCode::Delete), Action::Stay));
        assert_eq!(app.message, None);
    }

    #[test]
    fn a_held_enter_does_not_confirm() {
        let dir = TempDir::new("tui-delete-held");
        let mut app = with_logs(&dir, &[Agent::Claude]);
        tell(&mut app, Agent::Claude, &[("one-0", Some(Status::Ready))]);
        let enter = |kind| KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, kind);
        for kind in [KeyEventKind::Press, HELD, HELD] {
            app.key(enter(kind));
            let message = app.message.as_deref().unwrap();
            assert!(message.starts_with("This session is already open (ready)."));
        }
        // An agent has been started with this Enter, and it was let go of there.
        app.came_back();
        app.key(enter(KeyEventKind::Press));
        assert_eq!(app.message.as_deref(), Some(OPENED));
    }

    #[test]
    fn does_not_delete_an_open_session() {
        let dir = TempDir::new("tui-delete-open");
        let mut app = with_logs(&dir, &[Agent::Claude, Agent::Codex]);
        let refused = |app: &mut App, reason: &str| {
            for _ in 0..2 {
                assert!(matches!(press(app, KeyCode::Delete), Action::Stay));
                let message = app.message.as_deref().unwrap();
                assert!(message.starts_with(reason), "{message}");
                assert!(app.asked.is_none());
            }
        };
        for (status, state) in [
            (Some(Status::NeedsYou), "(needs you)"),
            (Some(Status::Working), "(working)"),
            (Some(Status::Ready), "(ready)"),
            (None, "in another program"),
        ] {
            tell(&mut app, Agent::Claude, &[("one-0", status)]);
            refused(&mut app, &format!("This session is open {state}. Close"));
        }
        // It is opened while you are reading the question.
        tell(&mut app, Agent::Claude, &[]);
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.message.as_deref(), Some(DELETE));
        tell(&mut app, Agent::Claude, &[("one-0", Some(Status::Ready))]);
        assert!(matches!(press(&mut app, KeyCode::Enter), Action::Stay));
        assert!(app.message.as_ref().unwrap().contains("is open (ready)"));
        // The selected session leaves the tab instead: the question was not about the next one.
        tell(&mut app, Agent::Claude, &[]);
        app.tab = 4;
        app.filter();
        press(&mut app, KeyCode::Delete);
        tell(&mut app, Agent::Claude, &[("one-0", Some(Status::Ready))]);
        assert_eq!(selected(&app), "one");
        assert_eq!(app.current().unwrap().session.agent, Agent::Codex);
        assert!(matches!(press(&mut app, KeyCode::Enter), Action::Stay));
        assert_eq!(app.message, None);

        // You have just closed this one, and Codex still has it.
        app.tab = 0;
        let chat = open(&mut app);
        tell(&mut app, Agent::Codex, &[]);
        refused(&mut app, "This session is open here. Close it");
        end(&mut app, chat, "");
        let ready = [(&*codex_id(1), Some(Status::Ready))];
        tell(&mut app, Agent::Codex, &ready);
        refused(&mut app, "Codex has not let go of this session yet.");
        tell(&mut app, Agent::Codex, &[]);
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.message.as_deref(), Some(DELETE));

        // Codex goes on with a subagent of a session that you have closed.
        let path = &app.current().unwrap().session.logs[0].path;
        let name = format!("rollout-2026-12-27T00-00-00-{}.jsonl", codex_id(99));
        let source = json!({"subagent": {"thread_spawn": {"parent_thread_id": codex_id(1)}}});
        let row = json!({"type": "session_meta", "payload": {"source": source}});
        fs::write(path.with_file_name(name), row.to_string()).unwrap();
        tell(&mut app, Agent::Codex, &[(&codex_id(99), None)]);
        refused(&mut app, "A subagent of this session is still open.");
        tell(&mut app, Agent::Codex, &[(&codex_id(98), None)]);
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.message.as_deref(), Some(DELETE));
        let action = confirm(&mut app);
        assert!(matches!(action, Action::Delete(_, files) if files.len() == 2));

        // A session of Claude Code that no program has open can be deleted.
        let asleep = Open {
            status: Some(Status::Ready),
            asleep: true,
            ..Open::default()
        };
        let report = Report {
            answered: true,
            open: HashMap::from([("one-0".to_owned(), asleep)]),
        };
        let round = app.round;
        hear(&mut app, News::Statuses(round, Agent::Claude, report));
        app.tab = 0;
        app.filter();
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.message.as_deref(), Some(DELETE));
    }

    #[test]
    fn waits_for_the_agent_before_deleting() {
        let dir = TempDir::new("tui-delete-wait");
        let mut app = with_logs(&dir, &[Agent::Claude]);
        let checking = Some("Checking whether this session is open…\nEsc: cancel");
        app.round += 1;
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.message.as_deref(), checking);
        // Enter does not hurry it, and it does not open the session.
        assert!(matches!(press(&mut app, KeyCode::Enter), Action::Stay));
        assert_eq!(app.message.as_deref(), checking);
        assert!(matches!(app.go_on(), Action::Stay));
        assert_eq!(app.message.as_deref(), checking);
        tell(&mut app, Agent::Claude, &[]);
        assert!(matches!(app.go_on(), Action::Stay));
        assert_eq!(app.message.as_deref(), Some(DELETE));
        // The next report does not answer the question.
        tell(&mut app, Agent::Claude, &[("two-50", Some(Status::Ready))]);
        assert!(matches!(app.go_on(), Action::Stay));
        assert_eq!(app.message.as_deref(), Some(DELETE));
        let action = confirm(&mut app);
        assert!(matches!(action, Action::Delete(..)));

        app.round += 1;
        press(&mut app, KeyCode::Delete);
        tell(&mut app, Agent::Claude, &[("one-0", Some(Status::Working))]);
        app.go_on();
        assert!(app.message.as_ref().unwrap().contains("open (working)"));
        press(&mut app, KeyCode::Esc);

        // The agent does not answer. OpenCode never tells about a window that is only open.
        app.round += 1;
        press(&mut app, KeyCode::Delete);
        let report = News::Statuses(app.round, Agent::Claude, Report::default());
        hear(&mut app, report);
        app.go_on();
        let question = format!(
            "\n Delete this session? Make sure that it is not open anywhere.\n \
            Enter: move it to the {}   Esc: cancel",
            trash::NAME
        );
        assert!(screen(&mut app, 62, 28).ends_with(&question));
        let action = confirm(&mut app);
        assert!(matches!(action, Action::Delete(..)));
    }

    #[test]
    fn asks_the_agent_once_more_before_deleting() {
        let dir = TempDir::new("tui-delete-again");
        let mut app = with_logs(&dir, &[Agent::Claude]);
        let again = Some(CHECKING_AGAIN);
        let sure = |app: &mut App| {
            press(app, KeyCode::Delete);
            assert_eq!(app.message.as_deref(), Some(DELETE));
            let action = press(app, KeyCode::Enter);
            assert!(matches!(action, Action::Ask(Agent::Claude)));
            assert_eq!(app.message.as_deref(), again);
        };
        // Another Enter does not hurry it. Other answers and usual reports do not count.
        sure(&mut app);
        assert!(matches!(press(&mut app, KeyCode::Enter), Action::Stay));
        tell(&mut app, Agent::Claude, &[("two-50", Some(Status::Ready))]);
        answer(&mut app, 0, Agent::Codex);
        answer(&mut app, 1, Agent::Claude);
        assert!(matches!(app.go_on(), Action::Stay));
        assert_eq!(app.message.as_deref(), again);
        // You have changed your mind.
        press(&mut app, KeyCode::Esc);
        answer(&mut app, 0, Agent::Claude);
        assert!(matches!(app.go_on(), Action::Stay));
        assert!(app.message.is_none() && app.asked.is_none());

        // It has been opened in the last moment. In its tab it is not there any more.
        for tab in [0, 4] {
            tell(&mut app, Agent::Claude, &[]);
            app.tab = tab;
            app.filter();
            sure(&mut app);
            tell(&mut app, Agent::Claude, &[("one-0", Some(Status::Working))]);
            answer(&mut app, 0, Agent::Claude);
            assert!(matches!(app.go_on(), Action::Stay));
            assert!(app.asked.is_none());
            let message = app.message.as_deref().unwrap();
            assert!(message.contains("is open (working)"), "{message}");
        }

        // Nobody can be asked about the sessions of the others.
        let mut app = with_logs(&dir, &[Agent::Qwen]);
        press(&mut app, KeyCode::Delete);
        let action = press(&mut app, KeyCode::Enter);
        assert!(matches!(action, Action::Delete(..)));
    }

    #[test]
    fn does_not_delete_what_a_branch_in_the_database_of_codex_needs() {
        let dir = TempDir::new("tui-delete-fork");
        let mut app = with_logs(&dir, &[Agent::Codex]);
        let logs = app.roots.codex.join("sessions");
        let database = Connection::open(app.roots.codex.join("state_5.sqlite")).unwrap();
        let sql = "CREATE TABLE threads (id TEXT, cwd TEXT, title TEXT)";
        database.execute(sql, []).unwrap();
        for (n, title) in [(0, "one"), (50, "two")] {
            let id = codex_id(n);
            let mut about = json!({"id": id, "source": "cli"});
            if n > 0 {
                let base = json!({"thread_id": codex_id(0), "end_ordinal_exclusive": 5});
                about["history_base"] = base;
            }
            let row = json!({"type": "session_meta", "payload": about}).to_string();
            let name = format!("rollout-2026-12-27T00-00-00-{id}.jsonl");
            fs::write(logs.join(name), row).unwrap();
            let sql = "INSERT INTO threads VALUES (?1, '/work', ?2)";
            database.execute(sql, [&id, title]).unwrap();
        }
        drop(database);
        read_all(&mut app);
        let one = (Agent::Codex, codex_id(0));
        app.select_session(Some(&one));
        assert_eq!((app.shown.len(), selected(&app)), (2, "one"));
        press(&mut app, KeyCode::Delete);
        let reason = "This session cannot be deleted, another one goes on from it:\ntwo";
        assert_eq!(app.message.as_deref(), Some(reason));
        // The branch itself is not needed by anyone.
        press(&mut app, KeyCode::Esc);
        app.select_session(Some(&(Agent::Codex, codex_id(50))));
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.message.as_deref(), Some(DELETE));
    }

    #[test]
    fn does_not_delete_what_another_session_needs() {
        let dir = TempDir::new("tui-delete-branch");
        for agent in [Agent::Codex, Agent::Copilot] {
            let mut app = with_logs(&dir, &[agent]);
            let files = sources::files(&app.items[0].session, &app.roots).unwrap();
            let path = match files[0].is_dir() {
                true => files[0].join("log.jsonl"),
                false => files[0].clone(),
            };
            let until = Some(5);
            let base = Log { path, until };
            app.items[1].session.logs.insert(0, base);
            press(&mut app, KeyCode::Delete);
            let reason = "This session cannot be deleted, another one goes on from it:\ntwo";
            assert_eq!(app.message.as_deref(), Some(reason));
        }

        // There are no files, or they are not only of this session.
        let mut app = with_logs(&dir, &[Agent::Kimi, Agent::OpenCode]);
        fs::remove_dir_all(dir.0.join("one-0")).unwrap();
        press(&mut app, KeyCode::Delete);
        let reason = "the files of this session are already gone";
        assert_eq!(app.message.as_deref(), Some(reason));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Delete);
        let message = app.message.as_deref().unwrap();
        assert!(message.ends_with("\nTo delete it there: opencode session delete one-1"));
    }

    #[test]
    fn changes_the_theme() {
        let dir = TempDir::new("tui-theme");
        let file = dir.0.join("theme");
        let mut app = mock_up();
        app.theme_file = Some(file.clone());
        write(&mut app, "и");
        for theme in THEMES.iter().cycle().take(THEMES.len() + 1) {
            assert_eq!(app.theme.name, theme.name);
            let keys = screen(&mut app, 100, 28);
            assert!(keys.ends_with(&format!("^T theme: {}", theme.name)));
            // Every place on the screen has the colors of the theme.
            let mut known = vec![theme.dim, theme.frame, theme.message];
            known.extend(TABS.iter().filter_map(|tab| Some(theme.status(tab.1?))));
            known.extend(AGENTS.iter().flatten().map(|&agent| theme.agent(agent)));
            let usual = |color: Option<Color>| color.unwrap_or(Color::Reset);
            let styles = [theme.base, theme.selected, theme.found];
            known.extend(styles.map(|style| usual(style.fg)));
            let backs = styles.map(|style| usual(style.bg));
            for (n, cell) in draw(&mut app, 100, 28).content().iter().enumerate() {
                let (x, y) = (n % 100, n / 100);
                // Only behind the list there can be a picture.
                let has_art = theme.art.is_some() && (1..61).contains(&x) && (5..25).contains(&y);
                let is_art = has_art && matches!(cell.symbol(), "▀" | "·");
                assert!(
                    known.contains(&cell.fg) || is_art,
                    "{}: {x} {y}",
                    theme.name
                );
                assert!(
                    backs.contains(&cell.bg) || has_art,
                    "{}: {x} {y}",
                    theme.name
                );
            }
            // The key is the same in any layout.
            ctrl(&mut app, 'е');
            assert_eq!(theme::load(&file).name, app.theme.name);
        }
        assert_eq!((app.query.as_str(), app.message.is_none()), ("и", true));

        app.theme_file = Some(file.join("not a folder"));
        ctrl(&mut app, 't');
        assert!(app.message.unwrap().starts_with("cannot save the theme: "));
    }

    /// Agents that seem to be installed.
    fn agents(agents: &[Agent]) -> Vec<(Agent, PathBuf)> {
        let program = |agent: &Agent| (*agent, PathBuf::from(format!("{}.exe", agent.name())));
        agents.iter().map(program).collect()
    }

    /// The folder and the agent in the line of the new chat.
    fn prepared(app: &App) -> (&str, Agent) {
        let chat = app.new_chat.as_ref().unwrap();
        (&chat.typed, chat.agents[chat.agent].0)
    }

    #[test]
    fn prepares_a_new_chat() {
        let mut app = mock_up();
        write(&mut app, "shop");
        press(&mut app, KeyCode::Down);
        app.prepare(agents(&[Agent::Claude, Agent::Codex, Agent::Kimi]));
        // Where and with whom the selected session goes on.
        let expected = r"
 simplePicker  C:\dev\simplePicker  all projects · agent: all
  All 2   Needs 1   Working 0   Ready 0   Inactive 1
┌────────────────────────────────────────────────────────────┐
│ new chat › C:\dev\shop-api█                      ‹ codex › │
├────────────────────────────────────────────────────────────┤
│ shop-api ───────────────────────────────────────────────── │
│  ● claude   Fix auth middleware                        35m │
│▎ ○ codex    Миграция таблицы orders                     1d │
└────────────────────────────────────────────────────────────┘
 Enter start  ↑↓ agent  ^Backspace parent folder  Esc cancel";
        let text = screen(&mut app, 62, 11);
        assert_eq!(text.trim_end(), local(expected).trim_start_matches('\n'));
        let buf = draw(&mut app, 62, 11);
        assert_eq!(cell(&buf, "codex ›").fg, app.theme.agent(Agent::Codex));

        for (key, agent) in [
            (KeyCode::Down, Agent::Kimi),
            (KeyCode::Down, Agent::Claude),
            (KeyCode::Up, Agent::Kimi),
        ] {
            press(&mut app, key);
            assert_eq!(prepared(&app), (&*local(r"C:\dev\shop-api"), agent));
        }
        // What is typed goes into the path.
        press(&mut app, KeyCode::Backspace);
        assert_eq!(prepared(&app).0, local(r"C:\dev\shop-ap"));
        press_with(&mut app, KeyCode::Backspace, KeyModifiers::CONTROL);
        write(&mut app, "нова");
        ctrl(&mut app, 'g');
        assert_eq!(prepared(&app).0, local(r"C:\dev\нова"));
        for _ in 0..4 {
            press_with(&mut app, KeyCode::Backspace, KeyModifiers::CONTROL);
        }
        assert_eq!(prepared(&app).0, "");
        assert!(screen(&mut app, 62, 11).contains("│ new chat › █ path of a folder "));
        assert!(matches!(press(&mut app, KeyCode::Enter), Action::Stay));
        assert!(screen(&mut app, 62, 11).contains("\n type the path of a folder"));

        // The message goes first, then the line. The list is as it was.
        press(&mut app, KeyCode::Esc);
        assert!(app.message.is_none() && app.new_chat.is_some());
        press(&mut app, KeyCode::Esc);
        assert!(app.new_chat.is_none());
        assert_eq!((app.query.as_str(), app.selected), ("shop", 1));
        app.prepare(agents(&[Agent::Claude]));
        assert!(matches!(ctrl(&mut app, 'c'), Action::Quit));
    }

    #[test]
    fn edits_the_path_at_the_cursor() {
        let mut app = app(Vec::new());
        app.prepare(agents(&[Agent::Claude]));
        let none = KeyModifiers::NONE;
        for (key, modifiers, times, expected) in [
            (KeyCode::Home, none, 1, r"|C:\dev\simplePicker"),
            (KeyCode::Left, none, 1, r"|C:\dev\simplePicker"),
            (KeyCode::Backspace, none, 1, r"|C:\dev\simplePicker"),
            (KeyCode::Right, none, 6, r"C:\dev|\simplePicker"),
            (KeyCode::Char('ї'), none, 2, r"C:\devїї|\simplePicker"),
            (KeyCode::Left, none, 1, r"C:\devї|ї\simplePicker"),
            (KeyCode::Delete, none, 1, r"C:\devї|\simplePicker"),
            (KeyCode::Backspace, none, 1, r"C:\dev|\simplePicker"),
            (
                KeyCode::Backspace,
                KeyModifiers::CONTROL,
                1,
                r"C:\|\simplePicker",
            ),
            (KeyCode::End, none, 1, r"C:\\simplePicker|"),
            (KeyCode::Right, none, 1, r"C:\\simplePicker|"),
            (KeyCode::Delete, none, 1, r"C:\\simplePicker|"),
        ] {
            for _ in 0..times {
                press_with(&mut app, key, modifiers);
            }
            let chat = app.new_chat.as_ref().unwrap();
            let (before, after) = chat.typed.split_at(chat.cursor);
            assert_eq!(format!("{before}|{after}"), local(expected));
        }

        // The cursor is always visible, whatever the length of the path.
        for name in ["folder", "довга назва", "漢字"] {
            let chat = app.new_chat.as_mut().unwrap();
            (chat.typed, chat.cursor) = (format!(r"C:\{name}").repeat(20), 0);
            loop {
                let chat = app.new_chat.as_ref().unwrap();
                let (cursor, end) = (chat.cursor, chat.typed.len());
                let under = chat.typed[cursor..].chars().next().unwrap_or('█');
                let line = chat.line(60, app.theme);
                assert_eq!(line.width(), 60);
                let reversed = |span: &&Span| span.style.add_modifier.contains(Modifier::REVERSED);
                let seen = line
                    .spans
                    .iter()
                    .find(reversed)
                    .map_or("█", |span| &span.content);
                assert_eq!(seen, under.to_string());
                if cursor == end {
                    break;
                }
                press(&mut app, KeyCode::Right);
            }
        }
    }

    #[test]
    fn prepares_a_new_chat_without_a_model() {
        let both = [Agent::Codex, Agent::Agy];
        // There is no session, then one without a folder and with an agent that is gone.
        let mut app = app(Vec::new());
        app.prepare(agents(&both));
        assert_eq!(prepared(&app), (HERE, Agent::Codex));
        app.items = vec![item(Agent::Kimi, "", 1, "one", &[])];
        app.refresh();
        app.prepare(agents(&both));
        assert_eq!(prepared(&app), (HERE, Agent::Codex));

        app.new_chat = None;
        app.prepare(Vec::new());
        assert!(app.new_chat.is_none());
        assert_eq!(app.message.as_deref(), Some("no agent found in PATH"));
    }

    #[test]
    fn shift_enter_prepares_a_new_chat() {
        let mut app = app(vec![item(Agent::Claude, GONE, 1, "one", &[])]);
        // It depends on the computer whether there are agents.
        let is_prepared = |app: &mut App| {
            let message = app.message.take();
            app.new_chat.take().is_some() || message.as_deref() == Some("no agent found in PATH")
        };
        for modifiers in [KeyModifiers::SHIFT, KeyModifiers::ALT] {
            let action = press_with(&mut app, KeyCode::Enter, modifiers);
            assert!(matches!(action, Action::Stay));
            assert!(is_prepared(&mut app));
        }
        press(&mut app, KeyCode::Enter);
        assert!(app.new_chat.is_none());
        assert_eq!(app.message.as_deref(), Some(OPENED));
    }

    #[test]
    fn starts_a_new_chat() {
        let dir = TempDir::new("tui-new-chat");
        let mut app = app(Vec::new());
        app.here = dir.0.clone();
        let mut start = |typed: &str, keys: &[KeyCode]| {
            app.prepare(agents(&[Agent::Claude, Agent::Codex]));
            press_with(&mut app, KeyCode::Home, KeyModifiers::NONE);
            while !prepared(&app).0.is_empty() {
                press(&mut app, KeyCode::Delete);
            }
            write(&mut app, typed);
            press(&mut app, KeyCode::Down);
            let mut last = Action::Stay;
            for key in keys {
                last = press(&mut app, *key);
            }
            let folder = match last {
                Action::Show(Choice::New(new)) => {
                    assert!(app.new_chat.is_none());
                    assert_eq!((new.agent, new.id), (Agent::Codex, None));
                    assert_eq!(new.command.program, Path::new("codex.exe"));
                    assert!(new.command.args.is_empty());
                    Some(new.command.folder)
                }
                _ => None,
            };
            (folder, app.message.take())
        };
        let enter = KeyCode::Enter;
        assert_eq!(start(".", &[enter]), (Some(dir.0.clone()), None));

        // A folder that does not exist is created, but not at once.
        let new = dir.0.join("new").join("project");
        let question = "This folder does not exist.\n\
            Enter: create it and start the chat   Esc: cancel";
        let asked = (None, Some(question.to_owned()));
        assert_eq!(start("new/project", &[enter]), asked);
        for other in [KeyCode::Esc, KeyCode::Left] {
            assert_eq!(start("new/project", &[enter, other, enter]), asked);
        }
        assert!(!dir.0.join("new").exists());
        assert_eq!(
            start("new/project", &[enter, enter]),
            (Some(new.clone()), None)
        );
        assert!(new.is_dir());
        let quoted = format!("\"{}{}\" ", new.display(), path::MAIN_SEPARATOR);
        assert_eq!(start(&quoted, &[enter]), (Some(new), None));

        fs::write(dir.0.join("file"), "").unwrap();
        let error = Some("this is not a folder".to_owned());
        assert_eq!(start("file", &[enter]), (None, error));
        let (folder, error) = start("file/in it", &[enter, enter]);
        let error = error.unwrap();
        assert!(folder.is_none() && error.starts_with("cannot create the folder: "));
    }

    #[test]
    fn a_held_key_starts_nothing() {
        let dir = TempDir::new("tui-held");
        let mut app = app(vec![item(
            Agent::Claude,
            dir.0.to_str().unwrap(),
            1,
            "one",
            &[],
        )]);
        let key = |kind| KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::SHIFT, kind);
        app.key(key(KeyEventKind::Press));
        app.prepare(agents(&[Agent::Claude]));
        for _ in 0..3 {
            assert!(matches!(app.key(key(HELD)), Action::Stay));
        }
        assert!(app.new_chat.is_some());
        app.key(key(KeyEventKind::Release));
        // Shift may still be down at the second Enter.
        assert!(matches!(
            app.key(key(KeyEventKind::Press)),
            Action::Show(Choice::New(_))
        ));
    }

    #[test]
    fn a_new_codex_chat_closed_here_is_not_ready() {
        let dir = TempDir::new("tui-new-codex");
        let folder = dir.0.to_str().unwrap();
        let ready = [
            ("new-0", Some(Status::Ready)),
            ("old-9", Some(Status::Ready)),
        ];
        let new = |folder: &str, later: u64| {
            let mut new = item(Agent::Codex, folder, 0, "new", &["message"]);
            new.session.updated = SystemTime::now() + Duration::from_secs(later);
            News::Read(Box::new(new))
        };
        // You have chatted and closed it. It does not matter whether Codex or the log is faster.
        let closed = |agent, codex_is_first: bool, folder: &str, later| {
            let mut app = app(vec![item(
                Agent::Codex,
                dir.0.to_str().unwrap(),
                9,
                "old",
                &[],
            )]);
            app.prepare(agents(&[agent]));
            let Action::Show(Choice::New(chat)) = press(&mut app, KeyCode::Enter) else {
                panic!("nothing is started");
            };
            let chat = start(&mut app, *chat);
            end(&mut app, chat, "");
            if codex_is_first {
                tell(&mut app, Agent::Codex, &ready);
            }
            hear(&mut app, new(folder, later));
            for _ in 0..2 {
                if !codex_is_first {
                    tell(&mut app, Agent::Codex, &ready);
                }
                let [all, .., ready, inactive] = app.counts;
                assert_eq!((all, ready + inactive), (2, 2));
            }
            tell(&mut app, Agent::Codex, &ready);
            app.counts[3]
        };
        for codex_is_first in [true, false] {
            // The old one is open in another window.
            let count = |agent, folder, later| closed(agent, codex_is_first, folder, later);
            assert_eq!(count(Agent::Codex, folder, 0), 1);
            // These have been started in other windows.
            assert_eq!(count(Agent::Codex, HERE, 0), 2);
            assert_eq!(count(Agent::Codex, folder, 60), 2);
            assert_eq!(count(Agent::Claude, folder, 0), 2);
        }
    }

    #[test]
    fn esc_undoes_one_thing_at_a_time() {
        let mut app = mock_up();
        write(&mut app, "Ядра");
        press(&mut app, KeyCode::Enter);
        assert!(app.message.is_some());
        assert!(screen(&mut app, 100, 28).contains("Esc: cancel"));
        press(&mut app, KeyCode::Esc);
        assert_eq!((app.message.as_deref(), app.query.as_str()), (None, "Ядра"));
        assert!(screen(&mut app, 100, 28).contains("Esc clear"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.query, "");
        assert!(screen(&mut app, 100, 28).contains("Esc quit"));
        assert!(matches!(press(&mut app, KeyCode::Esc), Action::Quit));
    }

    #[test]
    fn understands_any_layout() {
        let mut app = mock_up();
        ctrl(&mut app, 'т');
        assert_eq!(app.selected, 1);
        ctrl(&mut app, 'З');
        assert_eq!(app.selected, 0);
        ctrl(&mut app, 'п');
        assert!(!app.grouped);
        assert!(matches!(ctrl(&mut app, 'c'), Action::Quit));
        assert!(matches!(ctrl(&mut app, 'с'), Action::Quit));
        assert_eq!(app.query, "");

        let mut key = |code, modifiers, kind| {
            app.key(KeyEvent::new_with_kind(code, modifiers, kind));
            app.query.clone()
        };
        let (none, alt) = (KeyModifiers::NONE, KeyModifiers::ALT);
        let (press, release) = (KeyEventKind::Press, KeyEventKind::Release);
        assert_eq!(
            key(KeyCode::Char('ґ'), alt | KeyModifiers::CONTROL, press),
            "ґ"
        );
        assert_eq!(key(KeyCode::Char('x'), alt, press), "ґ");
        assert_eq!(key(KeyCode::Char('x'), KeyModifiers::CONTROL, press), "ґ");
        assert_eq!(key(KeyCode::Char('x'), none, release), "ґ");
        assert_eq!(key(KeyCode::Char('Ж'), KeyModifiers::SHIFT, press), "ґЖ");
        assert_eq!(key(KeyCode::Char('c'), none, press), "ґЖc");
    }

    #[test]
    fn takes_in_what_has_been_read() {
        let (sender, news) = mpsc::channel();
        let mut app = new_app();
        assert!(!app.hear(&news));
        assert!(screen(&mut app, 100, 28).contains("reading sessions…"));

        let unread = |minutes, title| {
            let mut item = item(Agent::Codex, HERE, minutes, title, &[]);
            item.session.id = title.to_owned();
            item.prompts = None;
            item
        };
        let list = vec![unread(1, "first"), unread(2, "second"), unread(3, "third")];
        sender.send(News::List(list)).unwrap();
        assert!(app.hear(&news));
        press(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), "second");

        // The third one turns out to be the newest.
        let mut read = item(Agent::Codex, HERE, 0, "third, renamed", &["message"]);
        read.session.id = "third".to_owned();
        sender.send(News::Read(Box::new(read))).unwrap();
        assert!(app.hear(&news));
        assert_eq!(selected(&app), "second");
        press(&mut app, KeyCode::PageUp);
        assert!(screen(&mut app, 100, 28).contains("│ message "));

        sender.send(News::End).unwrap();
        assert!(app.hear(&news));
        assert!(!app.reading);
        assert!(!app.hear(&news));
        assert_eq!(app.shown.len(), 3);
    }

    /// What is told about the logs: the kind of news and the title.
    fn look(told: &mut Told, roots: &Roots) -> Vec<(&'static str, String)> {
        let (sender, news) = mpsc::channel();
        told.look(roots, true, &|report| sender.send(report).unwrap());
        let title = |item: &Item| item.session.title.clone();
        let report = |news| match news {
            News::List(items) => {
                assert!(items.iter().all(|item| item.prompts.is_none()));
                ("list", items.len().to_string())
            }
            News::Read(item) => {
                assert!(item.prompts.is_some());
                ("read", title(&item))
            }
            News::Gone((_, id)) => ("gone", id),
            _ => panic!("not about the logs"),
        };
        news.try_iter().map(report).collect()
    }

    #[test]
    fn tells_only_what_is_new_in_the_logs() {
        let mut told = Told::default();
        let roots = sources::roots(&fixture(""));
        let first = look(&mut told, &roots);
        assert_eq!(first[0], ("list", "12".to_owned()));
        assert_eq!(first[1..].len(), 12);
        assert!(first[1..].iter().all(|(kind, _)| *kind == "read"));
        assert_eq!(look(&mut told, &roots), []);

        let dir = TempDir::new("tui-follow");
        let roots = sources::roots(&dir.0);
        let project = roots.claude.join("projects").join("C--dev");
        fs::create_dir_all(&project).unwrap();
        let ids = ["1", "2"].map(|n| format!("c1a0de00-0000-4000-8000-00000000000{n}"));
        let write = |id: &str, messages: &[&str]| {
            let row =
                |text| json!({"type": "user", "cwd": "C:\\dev", "message": {"content": text}});
            let rows: Vec<_> = messages.iter().map(|text| row(text).to_string()).collect();
            fs::write(project.join(format!("{id}.jsonl")), rows.join("\n")).unwrap();
        };
        let mut told = Told::default();
        let read = |title: &str| ("read", title.to_owned());
        assert_eq!(look(&mut told, &roots), []);
        write(&ids[0], &["one"]);
        assert_eq!(
            look(&mut told, &roots),
            [("list", "1".to_owned()), read("one")]
        );
        write(&ids[1], &["two"]);
        assert_eq!(look(&mut told, &roots), [read("two")]);
        // The title is the same, but there is a new message.
        let rest = |told: &mut Told, rest: Duration| {
            for (_, again) in told.sessions.values_mut() {
                *again = Instant::now() + rest;
            }
        };
        write(&ids[0], &["one", "more"]);
        rest(&mut told, Duration::from_secs(60));
        assert_eq!(look(&mut told, &roots), []);
        rest(&mut told, Duration::ZERO);
        assert_eq!(look(&mut told, &roots), [read("one")]);
        assert_eq!(look(&mut told, &roots), []);

        fs::remove_file(project.join(format!("{}.jsonl", ids[0]))).unwrap();
        assert_eq!(look(&mut told, &roots), [("gone", ids[0].clone())]);
        assert_eq!(look(&mut told, &roots), []);
    }

    #[test]
    fn follows_the_logs_until_it_is_dropped() {
        let dir = TempDir::new("tui-follow-stop");
        let roots = sources::roots(&dir.0.join("nowhere"));
        let (sender, news) = mpsc::channel();
        let tell = move |report| {
            let _ = sender.send(report);
        };
        let memory = Arc::default();
        // Each round ends its reading, even if there is nothing to read.
        for _ in 0..2 {
            let following = follow(&roots, &memory, &tell);
            let patience = Duration::from_secs(10);
            assert!(matches!(news.recv_timeout(patience), Ok(News::End)));
            drop(following);
        }
        drop(tell);
        // Now nobody can tell anything: the threads have ended.
        let patience = Duration::from_secs(10);
        let end = news.recv_timeout(patience).err();
        assert_eq!(end, Some(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn the_list_changes_while_you_look_at_it() {
        let mut app = app(vec![
            item(Agent::Claude, HERE, 1, "one", &["message"]),
            item(Agent::Claude, HERE, 3, "two", &["message"]),
            item(Agent::Claude, HERE, 60, "three", &["message"]),
            item(Agent::Claude, HERE, 90, "four", &["message"]),
        ]);
        ctrl(&mut app, 'g');
        write(&mut app, "message");
        press(&mut app, KeyCode::Down);
        let read = |app: &mut App, title: &str, was: u64, message: &str| {
            let mut item = item(Agent::Claude, HERE, 0, title, &[message]);
            item.session.id = format!("{title}-{was}");
            assert!(hear(app, News::Read(Box::new(item))));
        };
        // Both are active now, so they do not change places.
        read(&mut app, "two", 3, "message");
        assert_eq!(listed(&app), ["one", "two", "three", "four"]);
        // This one was not, and it does not push away the others.
        read(&mut app, "four", 90, "message");
        assert_eq!(listed(&app), ["one", "two", "four", "three"]);
        // A new one is the first. The search and the selection stay as they are.
        read(&mut app, "new", 0, "message");
        read(&mut app, "other", 0, "nothing");
        assert_eq!(listed(&app), ["new", "one", "two", "four", "three"]);
        assert_eq!((selected(&app), app.query.as_str()), ("two", "message"));
        read(&mut app, "other", 0, "the message");
        assert_eq!(app.shown.len(), 6);

        assert!(hear(&mut app, News::Gone((Agent::Claude, "one-1".into()))));
        assert_eq!(selected(&app), "two");
        assert!(hear(&mut app, News::Gone((Agent::Claude, "two-3".into()))));
        assert_eq!(listed(&app), ["other", "new", "four", "three"]);
        assert_eq!(selected(&app), "four");

        // After an agent the list is sorted anew.
        app.reading = true;
        app.items[0].session.updated -= Duration::from_secs(120);
        hear(&mut app, News::End);
        assert_eq!(listed(&app), ["new", "four", "other", "three"]);
    }

    #[test]
    fn waits_until_the_keys_are_quiet() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        // How long it still takes if nothing else is pressed.
        let left = |quiet: &Quiet, ms| (ms..).find(|ms| quiet.is_over(at(*ms))).unwrap() - ms;
        let see = |quiet: &mut Quiet, is_enter, is_down, ms| {
            let key = Key {
                hot: None,
                place: 0,
                is_enter,
                is_down,
                letter: None,
            };
            quiet.see(key, at(ms));
        };
        let (enter, press, release) = (true, true, false);

        // One Enter.
        let mut quiet = Quiet::new(true, start);
        assert_eq!(left(&quiet, 0), 1000);
        see(&mut quiet, enter, release, 80);
        assert_eq!(left(&quiet, 80), 220);
        assert_eq!(left(&quiet, 300), 0);
        // Two.
        see(&mut quiet, enter, press, 200);
        assert_eq!(left(&quiet, 200), 800);
        see(&mut quiet, enter, release, 280);
        assert_eq!(left(&quiet, 280), 220);
        // Something else is pressed. It does not matter when it is let go of.
        see(&mut quiet, false, press, 400);
        assert_eq!(left(&quiet, 400), 300);
        see(&mut quiet, false, release, 500);
        assert_eq!(left(&quiet, 500), 200);
        // Someone keeps pressing.
        see(&mut quiet, enter, press, 950);
        assert_eq!(left(&quiet, 960), 40);
        assert_eq!(left(&quiet, 1200), 0);

        // The question has been answered by the agent, Enter is up again.
        assert_eq!(left(&Quiet::new(false, start), 0), 300);
        let mut app = mock_up();
        for (kind, is_down) in [(KeyEventKind::Press, true), (KeyEventKind::Release, false)] {
            app.key(KeyEvent::new_with_kind(
                KeyCode::Enter,
                KeyModifiers::NONE,
                kind,
            ));
            assert_eq!(app.enter_is_down, is_down && cfg!(windows));
        }
    }

    #[test]
    fn goes_on_if_reading_fails() {
        let (sender, news) = mpsc::channel();
        let mut app = new_app();
        let list = vec![item(Agent::Agy, HERE, 1, "listed", &[])];
        sender.send(News::List(list)).unwrap();
        for reason in ["the cause", "a consequence"] {
            sender.send(News::Failed(reason.to_owned())).unwrap();
        }
        assert!(app.hear(&news));
        assert!(!app.reading);
        assert_eq!(selected(&app), "listed");
        assert!(screen(&mut app, 100, 28).contains("\n the cause\n"));
    }

    #[test]
    fn fits_any_window() {
        let emoji = "⚠️⚠️⚠️ ❤️ 👨‍👩‍👧 ".repeat(8);
        let mut app = app(vec![
            item(Agent::Agy, r"C:\⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️", 1, &emoji, &[&emoji]),
            item(Agent::Agy, HERE, 2, &"ｗｉｄｅ漢字".repeat(9), &["漢字"]),
            item(
                Agent::Agy,
                HERE,
                3,
                &"e\u{301}\u{302}".repeat(90),
                &["\u{301}"],
            ),
            item(Agent::Agy, HERE, 4, "", &["", "\n\n"]),
            item(Agent::Agy, HERE, 5, "last", &[&"word ".repeat(999)]),
        ]);
        app.update = Some(Version::own());
        let widths = [0, 1, 2, 3, 5, 9, 20, 40, 60, 89, 90, 91, 100, 300];
        for key in ["", "g", "漢", "漢g"] {
            for width in widths {
                for height in (0..15).chain([40]) {
                    for _ in 0..5 {
                        draw(&mut app, width, height);
                        press(&mut app, KeyCode::Down);
                    }
                    press(&mut app, KeyCode::PageUp);
                }
            }
            app.message = Some("folder not found: C:\\some\\long\\path".to_owned());
            draw(&mut app, 7, 9);
            press(&mut app, KeyCode::Esc);
            for c in key.chars() {
                match c {
                    'g' => drop(ctrl(&mut app, 'g')),
                    c => write(&mut app, &c.to_string()),
                }
            }
        }
        app.prepare(agents(&[Agent::OpenCode]));
        for width in widths {
            for height in 0..9 {
                draw(&mut app, width, height);
            }
        }
        press(&mut app, KeyCode::Esc);
        // The ages stay in one column whatever the titles are made of.
        app.query.clear();
        app.filter();
        let buf = draw(&mut app, 80, 20);
        for y in [6, 7, 8, 9, 11] {
            assert_eq!(buf[(77, y)].symbol(), "m", "row {y}");
        }
    }

    #[test]
    fn wraps_between_words() {
        let wrapped = |text: &'static str, width| -> Vec<&str> {
            wrap(text, width)
                .into_iter()
                .map(|line| &text[line])
                .collect()
        };
        assert_eq!(wrapped("one two three", 7), ["one two ", "three"]);
        assert_eq!(wrapped("one two three", 8), ["one two ", "three"]);
        assert_eq!(wrapped("one   two", 4), ["one   ", "two"]);
        assert_eq!(wrapped("abcdefgh ij", 3), ["abc", "def", "gh ", "ij"]);
        assert_eq!(wrapped("a\n\nb\n", 5), ["a", "", "b", ""]);
        assert_eq!(wrapped("    indented", 7), ["    ind", "ented"]);
        assert_eq!(wrapped("漢字漢字", 5), ["漢字", "漢字"]);
        assert_eq!(wrapped("", 5), [""]);

        // Nothing is lost and everything fits, whatever the text is.
        let pieces = ["a", "слово", "漢", " ", "  ", "\n", "long-long-word", "."];
        let mut random = 1_u32;
        for _ in 0..2000 {
            let mut text = String::new();
            for _ in 0..random % 23 {
                random = random.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                text.push_str(pieces[(random >> 16) as usize % pieces.len()]);
            }
            random = random.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let width = 2 + (random >> 16) as usize % 15;
            let mut end = 0;
            for line in wrap(&text, width) {
                assert!(
                    line.start == end || text[end..line.start] == *"\n",
                    "{text:?}"
                );
                assert!(
                    text_width(text[line.clone()].trim_end()) <= width,
                    "{text:?}"
                );
                end = line.end;
            }
            assert_eq!(end, text.len(), "{text:?}");
        }
    }

    #[test]
    fn shortens_texts_and_paths() {
        assert_eq!(fit("точно", 5), "точно");
        assert_eq!(fit("длиннее", 5), "длин…");
        assert_eq!(fit("漢字漢字", 6), "漢字…");
        assert_eq!(fit("⚠️⚠️⚠️", 5), "⚠️⚠️…");
        assert_eq!(fit_end(r"C:\dev\simplePicker", 13), r"…simplePicker");
        let home = env::home_dir().unwrap();
        assert_eq!(short(&home), "~");
        assert_eq!(short(&home.join("dev").join("x")), local(r"~\dev\x"));
        assert_eq!(short(Path::new(HERE)), HERE);
    }

    #[test]
    fn understands_typed_paths() {
        let home = env::home_dir().unwrap();
        let full = |typed| full(Path::new(HERE), typed);
        let own = match cfg!(windows) {
            true => [
                (r"D:\", r"D:\"),
                (r"c:/dev//x/", r"c:\dev\x"),
                (r"\dev", r"C:\dev"),
                (r"..\game", r"C:\dev\game"),
                (r#" "C:\my project" "#, r"C:\my project"),
            ],
            false => [
                ("/", "/"),
                ("/dev//x/", "/dev/x"),
                (r"back\slash", r"/c/dev/simplePicker/back\slash"),
                ("./x/.", "/c/dev/simplePicker/x"),
                (r#" "/my project" "#, "/my project"),
            ],
        };
        for (typed, meant) in own {
            assert_eq!(full(typed), Ok(PathBuf::from(meant)), "{typed}");
        }
        for (typed, meant) in [
            ("sub", Path::new(HERE).join("sub")),
            ("~", home.clone()),
            ("~/dev", home.join("dev")),
            ("~dev", Path::new(HERE).join("~dev")),
        ] {
            assert_eq!(full(typed), Ok(meant), "{typed}");
        }
        for typed in ["", "  ", "\"\""] {
            assert!(full(typed).is_err());
        }

        let mut path = &*local(r"C:\dev/my project\x\");
        for left in [r"C:\dev/my project\", r"C:\dev/", r"C:\"] {
            path = &path[..last_name(path)];
            assert_eq!(path, local(left));
        }
        for _ in 0..2 {
            path = &path[..last_name(path)];
        }
        assert_eq!(path, "");
    }

    #[test]
    fn tells_the_age() {
        let (minute, hour, day) = (60, 60 * 60, 24 * 60 * 60);
        for (seconds, expected) in [
            (0, "now"),
            (minute - 1, "now"),
            (minute, "1m"),
            (hour - 1, "59m"),
            (hour, "1h"),
            (day - 1, "23h"),
            (day, "1d"),
            (7 * day - 1, "6d"),
            (7 * day, "1w"),
            (400 * day, "57w"),
        ] {
            assert_eq!(
                age(SystemTime::now() - Duration::from_secs(seconds)),
                expected
            );
        }
        assert_eq!(age(SystemTime::now() + Duration::from_secs(100)), "now");
    }

    #[test]
    fn degraded_color_mode_disables_theme_cycling_without_overwriting_saved_theme() {
        let dir = TempDir::new("tui-color-mode");
        let file = dir.0.join("theme");
        theme::save(&file, &THEMES[2]).unwrap();
        for (mode, expected_theme) in [
            (theme::ColorMode::Basic, &theme::BASIC),
            (theme::ColorMode::Monochrome, &theme::MONOCHROME),
        ] {
            let mut app = mock_up();
            app.theme_file = Some(file.clone());
            app.color_mode = mode;
            app.theme = expected_theme;
            ctrl(&mut app, 't');
            assert_eq!(app.theme.name, expected_theme.name);
            assert_eq!(
                app.message.as_deref(),
                Some("Themes are disabled in basic/no-color mode.")
            );
            assert_eq!(theme::load(&file).name, THEMES[2].name);
            let _ = screen(&mut app, 100, 28);
        }
    }
}
