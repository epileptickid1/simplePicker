//! Claude Code: `projects/<folder>/<id>.jsonl`.

use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fs, slice};

use serde_json::Value;

use super::memory::{Found, Known};
use super::{HEAD_LINES, Lines};
use crate::session::{Agent, Details, Log, Session};

pub fn list(root: &Path, known: &mut Known, all: bool) -> Vec<Found> {
    let logs: Vec<_> = super::entries(&root.join("projects"))
        .flat_map(|project| super::entries(&project))
        .filter(|path| id(path).is_some())
        .collect();
    known.sessions(&logs, slice::from_ref, &[], all, |path| session(path))
}

/// `None` if it is not the log of a session: subagents live in subfolders or in files with
/// other names.
fn id(path: &Path) -> Option<&str> {
    let id = super::file_name(path).strip_suffix(".jsonl")?;
    super::is_uuid(id).then_some(id)
}

fn session(path: &Path) -> Option<Session> {
    let id = id(path)?;

    // Claude Code repeats the title as the log grows, so the current one is near the end.
    let mut titles = Titles::default();
    let mut branch = None;
    let mut last_cwd = None;
    let tail = super::tail(path);
    for row in tail.split(|&b| b == b'\n').filter_map(super::parse) {
        titles.see(&row);
        if let Some(name) = row["gitBranch"].as_str() {
            // Outside a repository the branch is written as HEAD.
            branch = (!matches!(name, "" | "HEAD")).then(|| name.to_owned());
        }
        if let Some(dir) = row["cwd"].as_str() {
            last_cwd = Some(PathBuf::from(dir));
        }
    }

    // The session belongs to the folder it was started in, so the first one wins.
    let mut cwd = None;
    let mut first_prompt = None;
    let mut lines = Lines::open(path).ok()?;
    for _ in 0..HEAD_LINES {
        let Some(line) = lines.next_line() else { break };
        let Some(row) = super::parse(line) else {
            continue;
        };
        if row["entrypoint"]
            .as_str()
            .is_some_and(|e| e.starts_with("sdk"))
        {
            // `claude -p` and the SDK: Claude Code hides these too.
            return None;
        }
        titles.see_if_empty(&row);
        cwd = cwd.or_else(|| row["cwd"].as_str().map(PathBuf::from));
        first_prompt = first_prompt.or_else(|| prompt(&row));
        if cwd.is_some() && (titles.any() || first_prompt.is_some()) {
            break;
        }
    }

    Some(Session {
        agent: Agent::Claude,
        id: id.to_owned(),
        // No title and no messages: opened and closed again.
        title: titles.best().or_else(|| super::title(&first_prompt?))?,
        // No folder at all: a stub that holds only a title.
        cwd: cwd.or(last_cwd)?,
        branch,
        updated: super::modified(path),
        logs: vec![Log {
            path: path.to_owned(),
            until: None,
        }],
    })
}

pub fn load(session: &Session) -> Details {
    let mut titles = Titles::default();
    let mut prompts = Vec::new();
    for log in &session.logs {
        let Ok(mut lines) = Lines::open(&log.path) else {
            continue;
        };
        while let Some(line) = lines.next_line() {
            let wanted = [
                r#""type":"user""#,
                r#""queued_command""#,
                r#""custom-title""#,
                r#""ai-title""#,
                r#""type":"summary""#,
            ];
            // Tool results are also user rows, and the largest ones.
            if super::contains(line, r#""tool_result""#)
                || !wanted.iter().any(|w| super::contains(line, w))
            {
                continue;
            }
            if let Some(row) = super::parse(line) {
                titles.see(&row);
                prompts.extend(prompt(&row));
            }
        }
    }
    Details {
        prompts,
        title: titles.best(),
        ..Details::default()
    }
}

/// Whether something may be planned for later. Only the program that is running knows its plans, and
/// its log shows that there have been some.
pub fn is_waiting(session: &Session) -> bool {
    // A loop goes to sleep for an hour at most. Until then its log stays the same.
    const LONGEST_SLEEP: Duration = Duration::from_secs(65 * 60);
    session.logs.iter().any(|log| {
        let changed = fs::metadata(&log.path).and_then(|about| about.modified());
        let passed = changed.map(|at| at.elapsed().unwrap_or_default());
        let may_sleep = passed.is_ok_and(|passed| passed < LONGEST_SLEEP);
        let Ok(mut lines) = Lines::open(&log.path) else {
            return false;
        };
        while let Some(line) = lines.next_line() {
            // The names are also in the descriptions of all tools, those are no calls.
            let is_call = super::contains(line, r#""tool_use""#)
                && ["CronCreate", "ScheduleWakeup"]
                    .iter()
                    .any(|tool| super::contains(line, tool));
            let Some(row) = is_call.then(|| super::parse(line)).flatten() else {
                continue;
            };
            let mut parts = row["message"]["content"].as_array().into_iter().flatten();
            if parts.any(|part| match part["name"].as_str() {
                _ if part["type"] != "tool_use" => false,
                Some("CronCreate") => true,
                Some("ScheduleWakeup") => may_sleep,
                _ => false,
            }) {
                return true;
            }
        }
        false
    })
}

/// The log and the folder next to it, with subagents and long results of tools.
pub fn files(session: &Session) -> Vec<PathBuf> {
    let logs = session.logs.iter().map(|log| &log.path);
    logs.flat_map(|log| [log.clone(), log.with_extension("")])
        .collect()
}

/// Your name for the session, then the generated title, then the summary: the order Claude Code uses.
#[derive(Default)]
struct Titles {
    custom: Option<String>,
    generated: Option<String>,
    summary: Option<String>,
}

impl Titles {
    fn see(&mut self, row: &Value) {
        let (slot, key) = match row["type"].as_str() {
            Some("custom-title") => (&mut self.custom, "customTitle"),
            Some("ai-title") => (&mut self.generated, "aiTitle"),
            Some("summary") => (&mut self.summary, "summary"),
            _ => return,
        };
        // An empty name removes the old one.
        if let Some(text) = row[key].as_str() {
            *slot = super::title(text);
        }
    }

    /// Rows from the start of a log are older than those from its end.
    fn see_if_empty(&mut self, row: &Value) {
        if !self.any() {
            self.see(row);
        }
    }

    fn any(&self) -> bool {
        self.custom.is_some() || self.generated.is_some() || self.summary.is_some()
    }

    fn best(self) -> Option<String> {
        self.custom.or(self.generated).or(self.summary)
    }
}

/// Your message from a log row, if it is one.
fn prompt(row: &Value) -> Option<String> {
    let queued = &row["attachment"];
    let (info, content) = match row["type"].as_str()? {
        "user" => (row, &row["message"]["content"]),
        // Typed while the agent was busy.
        "attachment" if queued["type"] == "queued_command" && queued["commandMode"] == "prompt" => {
            (queued, &queued["prompt"])
        }
        _ => return None,
    };
    let service = ["isMeta", "isSidechain", "isCompactSummary"]
        .iter()
        .any(|key| info[key] == true);
    let from_others = info["origin"]["kind"]
        .as_str()
        .is_some_and(|k| k != "human");
    if service || from_others {
        return None;
    }
    typed(super::text_of(content).trim())
}

fn typed(text: &str) -> Option<String> {
    if text.starts_with("<command-message>") {
        // A command for the model, such as `/review src`.
        let name = super::between(text, "<command-name>", "</command-name>")?;
        let args = super::between(text, "<command-args>", "</command-args>").unwrap_or("");
        return super::clean(&format!("{name} {args}"));
    }
    let service = [
        "<command-name>", // a command for the program itself, such as `/model`
        "<local-command-",
        "<bash-",
        "<task-notification>",
        "[Request interrupted by user",
    ];
    if service.iter().any(|s| text.starts_with(s)) {
        return None;
    }
    super::clean(text)
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use std::fs;

    use super::*;
    use crate::sources::{TempDir, fixture};

    fn sessions() -> Vec<Session> {
        let mut sessions = super::super::list_once(list, &fixture(".claude"));
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        sessions
    }

    #[test]
    fn lists_only_conversations() {
        // Hidden: a session with nothing but `/model`, a stub with a title, `claude -p`, subagents.
        let sessions = sessions();
        let shown: Vec<_> = sessions
            .iter()
            .map(|s| {
                (
                    s.title.as_str(),
                    s.cwd.to_str().unwrap(),
                    s.branch.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                (
                    "Ядра на asm!: find_byte и find_substr",
                    r"C:\dev\simplePicker",
                    Some("main")
                ),
                ("auth-refactor", r"C:\dev\shop-api", None),
                ("оформи звіт про симплекс-метод", r"C:\dev\labs", None),
            ]
        );
    }

    #[test]
    fn knows_whether_something_is_planned() {
        let dir = TempDir::new("claude-waiting");
        let log = dir.0.join("1.jsonl");
        let session = Session {
            agent: Agent::Claude,
            id: "1".to_owned(),
            title: String::new(),
            cwd: PathBuf::new(),
            branch: None,
            updated: SystemTime::now(),
            logs: vec![Log {
                path: log.clone(),
                until: None,
            }],
        };
        let uses = |tool: &str| {
            format!(r#"{{"message":{{"content":[{{"type":"tool_use","name":"{tool}"}}]}}}}"#)
        };
        for (tool, now, after_hours) in [
            ("Bash", false, false),
            ("ScheduleWakeup", true, false),
            ("CronCreate", true, true),
        ] {
            fs::write(&log, uses(tool)).unwrap();
            assert_eq!(is_waiting(&session), now, "{tool}");
            let file = fs::File::options().write(true).open(&log).unwrap();
            let earlier = SystemTime::now() - Duration::from_secs(2 * 3600);
            file.set_modified(earlier).unwrap();
            assert_eq!(is_waiting(&session), after_hours, "{tool}");
        }
        // Nobody has used it: a text about it, and the descriptions of all tools.
        for other in [
            r#"{"message":{"content":[{"type":"text","text":"\"tool_use\" CronCreate"}]}}"#,
            r#"{"tools":[{"name":"CronCreate","description":"tool_use"}],"type":"tool_use"}"#,
        ] {
            fs::write(&log, other).unwrap();
            assert!(!is_waiting(&session), "{other}");
        }
    }

    #[test]
    fn loads_only_what_you_typed() {
        let details = load(&sessions()[0]);
        assert_eq!(
            details.prompts,
            [
                "напиши find_byte на AVX2\nи тест на границе страницы",
                "потом поиск подстроки",
                "посмотри \"tool_result\" на снимке",
                "/review src/kernels",
            ]
        );
        assert_eq!(
            details.title.as_deref(),
            Some("Ядра на asm!: find_byte и find_substr")
        );
    }

    #[test]
    fn full_read_finds_a_title_far_from_both_ends() {
        let id = "c1a0de00-0000-4000-8000-0000000000ff";
        let dir = TempDir::new("claude-title");
        let project = dir.0.join("projects").join("C--dev-big");
        fs::create_dir_all(&project).unwrap();
        // The first message is longer than one read and its folder comes after it.
        let first = format!(
            r#"{{"type":"user","message":{{"content":"start {}"}},"cwd":"C:\\dev\\big"}}"#,
            "x".repeat(100_000)
        );
        let title = r#"{"type":"ai-title","aiTitle":"Generated"}"#;
        let filler = r#"{"type":"mode"}"#.to_owned() + "\n";
        let log = format!("{first}\n{title}\n{}", filler.repeat(10_000));
        fs::write(project.join(format!("{id}.jsonl")), log).unwrap();

        let mut session = super::super::list_once(list, &dir.0).remove(0);
        assert!(session.title.starts_with("start xxx"));
        assert_eq!(session.cwd, Path::new(r"C:\dev\big"));
        session.refine(&load(&session));
        assert_eq!(session.title, "Generated");
    }
}
