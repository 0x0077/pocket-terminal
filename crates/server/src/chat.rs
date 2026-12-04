use pocket_protocol::{ChatDelta, ChatItem};
use serde_json::Value;
use std::{
    collections::VecDeque,
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const KEEP: usize = 3000;
const TAIL: usize = 400;
const PREVIEW: usize = 600;
const DETAIL: usize = 160;
pub const SESSION_ENV: &str = "POCKET_TERMINAL_SESSION";

#[derive(Default)]
pub struct Feed {
    generation: u64,
    start: u64,
    items: VecDeque<ChatItem>,
}

impl Feed {
    fn end(&self) -> u64 {
        self.start + self.items.len() as u64
    }

    fn reset(&mut self) {
        self.generation += 1;
        self.start = 0;
        self.items.clear();
    }

    fn push(&mut self, items: Vec<ChatItem>) {
        self.items.extend(items);
        let excess = self.items.len().saturating_sub(KEEP);
        if excess > 0 {
            self.items.drain(..excess);
            self.start += excess as u64;
        }
    }

    pub fn delta(&self, cursor: Option<(u64, u64)>) -> Option<ChatDelta> {
        let end = self.end();
        let from = match cursor {
            Some((generation, next)) if generation == self.generation && next >= self.start => {
                if next >= end {
                    return None;
                }
                Some(next)
            }
            _ => None,
        };
        let reset = from.is_none();
        let from = from.unwrap_or_else(|| end.saturating_sub(TAIL as u64).max(self.start));
        let skip = (from - self.start) as usize;
        let take = (end - from).min(TAIL as u64) as usize;
        Some(ChatDelta {
            generation: self.generation,
            start: from,
            reset,
            items: self.items.range(skip..skip + take).cloned().collect(),
        })
    }
}

pub fn wants_chat(command: &[String]) -> bool {
    let is_claude = Path::new(&command[0])
        .file_name()
        .is_some_and(|name| name == "claude");
    is_claude
        && !command[1..].iter().any(|arg| {
            arg == "-p" || arg == "--print" || arg == "--settings" || arg.starts_with("--settings=")
        })
}

// Claude Code reports the transcript it writes, so several sessions in one folder never get mixed up.
pub fn with_session_hook(command: &[String]) -> Vec<String> {
    let settings = serde_json::json!({
        "hooks": {"SessionStart": [{"hooks": [{
            "type": "command",
            "command": format!("cat > \"${SESSION_ENV}\""),
        }]}]}
    });
    let mut command = command.to_vec();
    command.splice(1..1, ["--settings".to_owned(), settings.to_string()]);
    command
}

pub struct Tail {
    session_file: PathBuf,
    session_stamp: Option<SystemTime>,
    transcript: Option<PathBuf>,
    offset: u64,
    partial: Vec<u8>,
    cwd: String,
}

impl Tail {
    pub fn new(session_file: PathBuf) -> Self {
        let cwd = std::env::current_dir()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        Self {
            session_file,
            session_stamp: None,
            transcript: None,
            offset: 0,
            partial: Vec::new(),
            cwd,
        }
    }

    pub fn poll(&mut self, feed: &std::sync::Mutex<Feed>) -> bool {
        let mut changed = false;
        let stamp = fs::metadata(&self.session_file)
            .and_then(|meta| meta.modified())
            .ok();
        if stamp.is_some() && stamp != self.session_stamp {
            self.session_stamp = stamp;
            let path = fs::read_to_string(&self.session_file)
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|value| value["transcript_path"].as_str().map(PathBuf::from));
            if path.is_some() && path != self.transcript {
                self.transcript = path;
                self.offset = 0;
                self.partial.clear();
                feed.lock().unwrap().reset();
                changed = true;
            }
        }
        let Some(path) = &self.transcript else {
            return changed;
        };
        let Ok(mut file) = fs::File::open(path) else {
            return changed;
        };
        let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        if length < self.offset {
            self.offset = 0;
            self.partial.clear();
            feed.lock().unwrap().reset();
            changed = true;
        }
        if length == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return changed;
        }
        let mut fresh = Vec::new();
        if file
            .take(length - self.offset)
            .read_to_end(&mut fresh)
            .is_err()
        {
            return changed;
        }
        self.offset += fresh.len() as u64;
        self.partial.extend_from_slice(&fresh);
        let Some(last_newline) = self.partial.iter().rposition(|&byte| byte == b'\n') else {
            return changed;
        };
        let complete: Vec<u8> = self.partial.drain(..=last_newline).collect();
        let items: Vec<ChatItem> = complete
            .split(|&byte| byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .flat_map(|entry| items(&entry, &self.cwd))
            .collect();
        if !items.is_empty() {
            feed.lock().unwrap().push(items);
            changed = true;
        }
        changed
    }
}

pub const POLL_EVERY: Duration = Duration::from_millis(250);

fn clip(text: &str, limit: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

fn items(entry: &Value, cwd: &str) -> Vec<ChatItem> {
    let kind = entry["type"].as_str().unwrap_or_default();
    if !matches!(kind, "user" | "assistant")
        || entry["isSidechain"].as_bool() == Some(true)
        || entry["isMeta"].as_bool() == Some(true)
        || entry["isCompactSummary"].as_bool() == Some(true)
    {
        return Vec::new();
    }
    let content = &entry["message"]["content"];
    if let Some(text) = content.as_str() {
        return user_text(text).into_iter().collect();
    }
    let Some(blocks) = content.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for block in blocks {
        match (kind, block["type"].as_str().unwrap_or_default()) {
            ("user", "text") => out.extend(user_text(block["text"].as_str().unwrap_or_default())),
            ("assistant", "text") => {
                let text = block["text"].as_str().unwrap_or_default().trim();
                if !text.is_empty() && text != "(no content)" {
                    out.push(ChatItem::Assistant {
                        text: text.to_owned(),
                    });
                }
            }
            ("assistant", "tool_use") => out.push(ChatItem::Tool {
                id: block["id"].as_str().unwrap_or_default().to_owned(),
                name: tool_name(block["name"].as_str().unwrap_or_default()),
                detail: tool_detail(&block["input"], cwd),
            }),
            ("user", "tool_result") => out.push(ChatItem::Result {
                id: block["tool_use_id"].as_str().unwrap_or_default().to_owned(),
                error: block["is_error"].as_bool() == Some(true),
                text: clip(&result_text(&block["content"]), PREVIEW),
            }),
            _ => {}
        }
    }
    out
}

fn user_text(text: &str) -> Option<ChatItem> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("<command-name>") {
        let name = rest.split("</command-name>").next().unwrap_or_default();
        return Some(ChatItem::User {
            text: name.trim().to_owned(),
        });
    }
    if text.is_empty()
        || text.starts_with('<')
        || text.starts_with("[Request interrupted")
        || text.starts_with("Caveat:")
    {
        return None;
    }
    Some(ChatItem::User {
        text: text.to_owned(),
    })
}

fn tool_name(name: &str) -> String {
    match name.rsplit("__").next().unwrap_or(name) {
        "Agent" | "Task" => "Agent".into(),
        other => other.to_owned(),
    }
}

fn tool_detail(input: &Value, cwd: &str) -> String {
    let relative = |path: &str| {
        path.strip_prefix(cwd)
            .map(|rest| rest.trim_start_matches('/'))
            .filter(|rest| !rest.is_empty())
            .unwrap_or(path)
            .to_owned()
    };
    if let Some(path) = input["file_path"]
        .as_str()
        .or(input["notebook_path"].as_str())
    {
        let lines = |key: &str| input[key].as_str().map(|text| text.lines().count());
        return match (
            lines("old_string"),
            lines("new_string").or(lines("content")),
        ) {
            (Some(old), Some(new)) => format!("{}  +{new} −{old}", relative(path)),
            (None, Some(new)) => format!("{}  +{new}", relative(path)),
            _ => relative(path),
        };
    }
    if let Some(todos) = input["todos"].as_array() {
        let active = todos
            .iter()
            .find(|todo| todo["status"] == "in_progress")
            .and_then(|todo| todo["activeForm"].as_str().or(todo["content"].as_str()));
        let done = todos
            .iter()
            .filter(|todo| todo["status"] == "completed")
            .count();
        return clip(
            &match active {
                Some(active) => format!("{done}/{} · {active}", todos.len()),
                None => format!("{done}/{}", todos.len()),
            },
            DETAIL,
        );
    }
    for key in [
        "description",
        "command",
        "pattern",
        "url",
        "query",
        "prompt",
        "path",
    ] {
        if let Some(value) = input[key].as_str() {
            return clip(&relative(value), DETAIL);
        }
    }
    String::new()
}

fn result_text(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.to_owned();
    }
    content
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, sync::Mutex};

    fn line(value: Value) -> String {
        format!("{value}\n")
    }

    #[test]
    fn transcript_becomes_messages_and_tool_cards() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("t.jsonl");
        let session = directory.path().join("session.json");
        let mut file = fs::File::create(&transcript).unwrap();
        file.write_all(
            line(serde_json::json!({"type":"user","message":{"content":"修复登录"}})).as_bytes(),
        )
        .unwrap();
        file.write_all(line(serde_json::json!({"type":"assistant","message":{"content":[
            {"type":"thinking","thinking":"hidden"},
            {"type":"text","text":"我先看看"},
            {"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"/w/src/a.rs","old_string":"a","new_string":"b\nc"}}
        ]}})).as_bytes()).unwrap();
        file.write_all(
            line(serde_json::json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"ok"}]}
            ]}}))
            .as_bytes(),
        )
        .unwrap();
        file.write_all(
            line(serde_json::json!({"type":"user","isMeta":true,"message":{"content":"Caveat"}}))
                .as_bytes(),
        )
        .unwrap();
        file.write_all(br#"{"type":"assistant","message":{"content":[{"type":"text","text":"half"#)
            .unwrap();
        fs::write(
            &session,
            serde_json::json!({"transcript_path": transcript}).to_string(),
        )
        .unwrap();
        let feed = Mutex::new(Feed::default());
        let mut tail = Tail::new(session);
        tail.cwd = "/w".into();
        assert!(tail.poll(&feed));
        let delta = feed.lock().unwrap().delta(None).unwrap();
        assert!(delta.reset);
        assert_eq!(
            delta.items,
            vec![
                ChatItem::User {
                    text: "修复登录".into()
                },
                ChatItem::Assistant {
                    text: "我先看看".into()
                },
                ChatItem::Tool {
                    id: "t1".into(),
                    name: "Edit".into(),
                    detail: "src/a.rs  +2 −1".into()
                },
                ChatItem::Result {
                    id: "t1".into(),
                    error: false,
                    text: "ok".into()
                },
            ]
        );
        let cursor = Some((delta.generation, delta.start + delta.items.len() as u64));
        assert!(feed.lock().unwrap().delta(cursor).is_none());
        file.write_all(b"\"}]}}\n").unwrap();
        assert!(tail.poll(&feed));
        let more = feed.lock().unwrap().delta(cursor).unwrap();
        assert!(!more.reset);
        assert_eq!(
            more.items,
            vec![ChatItem::Assistant {
                text: "half".into()
            }]
        );
    }

    #[test]
    fn only_interactive_claude_gets_the_hook() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(wants_chat(&args(&["claude", "--continue"])));
        assert!(wants_chat(&args(&["/usr/local/bin/claude"])));
        assert!(!wants_chat(&args(&["claude", "-p", "hi"])));
        assert!(!wants_chat(&args(&["claude", "--settings", "x.json"])));
        assert!(!wants_chat(&args(&["bash"])));
        let hooked = with_session_hook(&args(&["claude", "--continue"]));
        assert_eq!(hooked[0], "claude");
        assert_eq!(hooked[1], "--settings");
        assert!(hooked[2].contains("SessionStart") && hooked[2].contains(SESSION_ENV));
        assert_eq!(hooked[3], "--continue");
    }

    #[test]
    fn feed_keeps_a_bounded_tail_and_resets_on_gaps() {
        let mut feed = Feed::default();
        feed.push(
            (0..KEEP + 10)
                .map(|n| ChatItem::User {
                    text: n.to_string(),
                })
                .collect(),
        );
        let delta = feed.delta(None).unwrap();
        assert_eq!(delta.items.len(), TAIL);
        assert_eq!(delta.start + TAIL as u64, (KEEP + 10) as u64);
        let stale = feed.delta(Some((delta.generation, 0))).unwrap();
        assert!(stale.reset);
    }
}
