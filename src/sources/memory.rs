//! Remembers what the logs were like, so that the next look reads only what has changed.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

use super::{
    Roots, agy, at_once, claude, cline, codex, copilot, crush, cursor, droid, goose, grok, hermes,
    kimi, kiro, opencode, pi, qwen, vibe,
};
use crate::session::{Agent, Session};

/// A log that has changed within this time may be in use now, so it is checked every time.
const IN_USE: Duration = Duration::from_secs(60 * 60);

/// When a file was changed and its size, `None` if there is no file. The size is needed too: while
/// an agent keeps a log open, Windows may be late with the time.
pub type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let about = fs::metadata(path).ok()?;
    Some((about.modified().ok()?, about.len()))
}

/// The same for a log and the files next to it: the last change and the whole size.
fn stamp_all(files: &[PathBuf]) -> Stamp {
    let (log, others) = files.split_first()?;
    let others = others.iter().filter_map(|file| stamp(file));
    Some(others.fold(stamp(log)?, |a, b| (a.0.max(b.0), a.1 + b.1)))
}

/// A session and its current log at that moment. If it is equal to an earlier one,
/// nothing has happened in between. OpenCode has no logs, so these are the times of the session
/// and of its last message.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub session: Session,
    pub stamp: Stamp,
}

/// The titles from the last time by the ID and the time of the session. Finding the first message in
/// a database takes a query for each session, so it is only done if something has happened.
pub fn titles(known: &[Found]) -> HashMap<(&str, SystemTime), &str> {
    let sessions = known.iter().map(|found| &found.session);
    sessions
        .map(|session| {
            let id = (session.id.as_str(), session.updated);
            (id, session.title.as_str())
        })
        .collect()
}

/// What is known about the logs of all agents.
#[derive(Default)]
pub struct Memory {
    claude: Known,
    codex: Known,
    agy: Known,
    kimi: Known,
    copilot: Known,
    opencode: Vec<Found>,
    cursor: Known,
    qwen: Known,
    cline: Vec<Found>,
    goose: Vec<Found>,
    kilo: Vec<Found>,
    crush: Vec<Found>,
    kiro: Known,
    kiro_v2: Vec<Found>,
    pi: Known,
    omp: Known,
    grok: Known,
    droid: Known,
    vibe: Known,
    hermes: Vec<Found>,
}

impl Memory {
    /// All sessions in any order. If not `all` logs are to be checked, what happens in a log
    /// that was not in use for long may be missed, but not a new log.
    pub fn list(&mut self, roots: &Roots, all: bool) -> Vec<Found> {
        thread::scope(|scope| {
            let claude = scope.spawn(|| claude::list(&roots.claude, &mut self.claude, all));
            let codex = scope.spawn(|| codex::list(&roots.codex, &mut self.codex, all));
            let mut found = agy::list(&roots.agy, &mut self.agy, all);
            found.extend(kimi::list(&roots.kimi, &mut self.kimi, all));
            found.extend(copilot::list(&roots.copilot, &mut self.copilot, all));
            found.extend(opencode::list(&roots.opencode, &mut self.opencode));
            found.extend(cursor::list(&roots.cursor, &mut self.cursor, all));
            found.extend(qwen::list(&roots.qwen, &mut self.qwen, all));
            found.extend(cline::list(&roots.cline, &mut self.cline));
            found.extend(goose::list(&roots.goose, &mut self.goose));
            found.extend(opencode::list_for(&roots.kilo, &mut self.kilo, Agent::Kilo));
            found.extend(crush::list(&roots.crush, &mut self.crush));
            found.extend(kiro::list(
                &roots.kiro_data,
                &roots.kiro_sessions,
                &mut self.kiro,
                &mut self.kiro_v2,
                all,
            ));
            found.extend(pi::list(&roots.pi, &mut self.pi, all, Agent::Pi, None));
            found.extend(pi::list(
                &roots.omp,
                &mut self.omp,
                all,
                Agent::Omp,
                Some(2),
            ));
            found.extend(grok::list(&roots.grok, &mut self.grok, all));
            found.extend(droid::list(&roots.droid, &mut self.droid, all));
            found.extend(vibe::list(&roots.vibe, &mut self.vibe, all));
            found.extend(hermes::list(&roots.hermes, &mut self.hermes));
            found.extend(claude.join().expect("claude source"));
            found.extend(codex.join().expect("codex source"));
            found
        })
    }
}

/// What is known about the logs of one agent.
#[derive(Default)]
pub struct Known {
    logs: HashMap<PathBuf, Seen>,
    /// The files that tell something about all sessions.
    common: Vec<Stamp>,
    /// See `follow`.
    followed: Vec<Stamp>,
}

struct Seen {
    stamp: Stamp,
    /// `None` if the log is not to be shown.
    session: Option<Session>,
}

impl Seen {
    fn is_current(&self, files: &[PathBuf], all: bool, now: SystemTime) -> bool {
        let is_quiet = self.stamp.is_some_and(|(changed, _)| {
            let passed = now.duration_since(changed);
            passed.is_ok_and(|passed| passed > IN_USE)
        });
        // A session can go on from an older log, and that one can be packed or unpacked.
        let mut logs = self.session.iter().flat_map(|session| &session.logs);
        (is_quiet && !all || self.stamp == stamp_all(files))
            && logs.all(|log| files.contains(&log.path) || log.path.exists())
    }
}

impl Known {
    /// Everything will be read again if one of these files has changed since the last call. It is
    /// for those that change too often to be among the `common` ones.
    pub fn follow(&mut self, files: &[PathBuf]) {
        let now: Vec<_> = files.iter().map(|path| stamp(path)).collect();
        if now != self.followed {
            self.logs.clear();
            self.followed = now;
        }
    }

    /// The sessions in these logs. `files` gives a log and what else tells about its session.
    /// `read` is asked only about what is new or has changed.
    /// Everything is read again if one of the `common` files has changed.
    pub fn sessions<T: Sync>(
        &mut self,
        logs: &[T],
        files: impl Fn(&T) -> &[PathBuf] + Sync,
        common: &[PathBuf],
        all: bool,
        read: impl Fn(&T) -> Option<Session> + Sync,
    ) -> Vec<Found> {
        let mut old = std::mem::take(&mut self.logs);
        let common: Vec<_> = common.iter().map(|path| stamp(path)).collect();
        if common != self.common {
            old.clear();
            self.common = common;
        }
        let now = SystemTime::now();
        let mut changed = Vec::new();
        for log in logs {
            match old.remove_entry(&files(log)[0]) {
                Some((path, seen)) if seen.is_current(files(log), all, now) => {
                    self.logs.insert(path, seen);
                }
                _ => changed.push(log),
            }
        }
        self.logs.extend(at_once(&changed, |log| {
            let files = files(log);
            // What is written during the reading will be seen the next time.
            let stamp = stamp_all(files);
            let session = read(log);
            (files[0].clone(), Seen { stamp, session })
        }));
        let found = |seen: &Seen| {
            Some(Found {
                session: seen.session.clone()?,
                stamp: seen.stamp,
            })
        };
        self.logs.values().filter_map(found).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::slice;
    use std::sync::Mutex;

    use super::*;
    use crate::session::{Agent, Log};
    use crate::sources::TempDir;

    fn make_old(path: &Path) {
        let file = fs::File::options().write(true).open(path).unwrap();
        let old = SystemTime::now() - 2 * IN_USE;
        file.set_modified(old).unwrap();
    }

    #[test]
    fn reads_only_what_has_changed() {
        let dir = TempDir::new("memory");
        let file = |name: &str| dir.0.join(name);
        let common = [file("names")];
        let known = RefCell::new(Known::default());
        // The text of a log is the title of its session. Returns which logs were read and all titles.
        let look = |names: &[&str], all| {
            let logs: Vec<_> = names.iter().map(|name| file(name)).collect();
            let read = Mutex::new(Vec::new());
            let found = known
                .borrow_mut()
                .sessions(&logs, slice::from_ref, &common, all, |path| {
                    let name = path.file_name().unwrap().to_str().unwrap();
                    read.lock().unwrap().push(name.to_owned());
                    let title = fs::read_to_string(path).ok()?;
                    let logs = [path.clone(), file("older")];
                    Some(Session {
                        agent: Agent::Codex,
                        id: name.to_owned(),
                        title,
                        cwd: PathBuf::new(),
                        branch: None,
                        updated: SystemTime::UNIX_EPOCH,
                        logs: logs.map(|path| Log { path, until: None }).into(),
                    })
                });
            let mut read = read.into_inner().unwrap();
            read.sort();
            let mut titles: Vec<_> = found.into_iter().map(|f| f.session.title).collect();
            titles.sort();
            (read.join(" "), titles.join(" "))
        };
        let seen = |read: &str, titles: &str| (read.to_owned(), titles.to_owned());

        fs::write(file("older"), "").unwrap();
        fs::write(file("a"), "one").unwrap();
        fs::write(file("b"), "two").unwrap();
        // The third one does not exist yet.
        assert_eq!(look(&["a", "b", "c"], true), seen("a b c", "one two"));
        for all in [true, false] {
            assert_eq!(look(&["a", "b", "c"], all), seen("", "one two"));
        }
        fs::write(file("c"), "three").unwrap();
        assert_eq!(look(&["a", "b", "c"], false), seen("c", "one three two"));

        // The time stays the same, but not the size, as if Windows were late with the time.
        let time = fs::metadata(file("a")).unwrap().modified().unwrap();
        fs::write(file("a"), "longer").unwrap();
        let log = fs::File::options().write(true).open(file("a")).unwrap();
        log.set_modified(time).unwrap();
        drop(log);
        assert_eq!(look(&["a", "b", "c"], false), seen("a", "longer three two"));

        // What was quiet for long is checked only together with all.
        make_old(&file("b"));
        assert_eq!(look(&["a", "b", "c"], false).0, "b");
        fs::write(file("b"), "again").unwrap();
        assert_eq!(look(&["a", "b", "c"], false).0, "");
        assert_eq!(
            look(&["a", "b", "c"], true),
            seen("b", "again longer three")
        );

        // It is forgotten when it is gone.
        assert_eq!(look(&["a", "c"], false), seen("", "longer three"));
        assert_eq!(look(&["a", "b", "c"], false).0, "b");
        // Both of these are about all sessions.
        fs::write(file("names"), "new").unwrap();
        assert_eq!(look(&["a", "b", "c"], false).0, "a b c");
        fs::remove_file(file("older")).unwrap();
        assert_eq!(look(&["a", "b", "c"], false).0, "a b c");
    }
}
