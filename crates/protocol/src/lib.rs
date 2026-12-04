mod term;

use serde::{Deserialize, Serialize};
pub use term::{HISTORY_LINES, Term};

pub const MAX_TEXT_BYTES: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum App {
    Hosted,
    Terminal,
    Warp,
}

impl App {
    pub fn name(self) -> &'static str {
        match self {
            App::Hosted => "托管终端",
            App::Terminal => "Terminal",
            App::Warp => "Warp",
        }
    }

    pub fn supports_panes(self) -> bool {
        matches!(self, App::Warp)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub app: App,
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sessions {
    pub sessions: Vec<Session>,
    pub notice: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub session: Session,
    pub text: String,
    pub captured_at: u64,
    pub truncated: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActionRequest {
    pub action: Action,
    pub expected_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SocketAction {
    pub id: u64,
    #[serde(flatten)]
    pub action: Action,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ack {
    pub ack: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub const HEARTBEAT: &str = "h";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatItem {
    User {
        text: String,
    },
    Assistant {
        text: String,
    },
    Tool {
        id: String,
        name: String,
        detail: String,
    },
    Result {
        id: String,
        error: bool,
        text: String,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChatDelta {
    pub generation: u64,
    pub start: u64,
    pub reset: bool,
    pub items: Vec<ChatItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    Text { text: String, enter: bool },
    Key { key: Key },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Key {
    Enter,
    Interrupt,
    Tab,
    BackTab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    NextTab,
    PreviousTab,
    NextPane,
    PreviousPane,
}

impl Key {
    pub fn is_navigation(self) -> bool {
        matches!(
            self,
            Key::NextTab | Key::PreviousTab | Key::NextPane | Key::PreviousPane
        )
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Frame {
    pub next: u64,
    pub epoch: u64,
    pub rows: u16,
    pub cols: u16,
    pub reset: Option<String>,
    pub history: Option<Vec<String>>,
    pub data: Option<String>,
    pub exited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<ChatDelta>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ResizeRequest {
    pub rows: u16,
    pub cols: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActionResult {
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
}

pub fn validate_text(text: &str) -> Result<(), &'static str> {
    if text.is_empty() || text.len() > MAX_TEXT_BYTES {
        return Err("每次发送需要 1–8192 字节的文本");
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err("文本含控制字符；请使用快捷键按钮发送控制键");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_validation_allows_unicode_and_rejects_control_sequences() {
        assert!(validate_text("echo 你好\nls\t-l").is_ok());
        assert!(validate_text("hello\u{3}").is_err());
        assert!(validate_text("\u{1b}[A").is_err());
        assert!(validate_text("").is_err());
        assert!(validate_text(&"a".repeat(MAX_TEXT_BYTES + 1)).is_err());
    }

    #[test]
    fn socket_messages_do_not_parse_as_each_other() {
        let action = serde_json::to_string(&SocketAction {
            id: 7,
            action: Action::Text {
                text: "hi".into(),
                enter: true,
            },
        })
        .unwrap();
        let parsed: SocketAction = serde_json::from_str(&action).unwrap();
        assert_eq!(parsed.id, 7);
        assert!(serde_json::from_str::<ResizeRequest>(&action).is_err());
        let ack = serde_json::to_string(&Ack {
            ack: 7,
            error: None,
        })
        .unwrap();
        assert!(serde_json::from_str::<Frame>(&ack).is_err());
        assert!(serde_json::from_str::<Ack>(&ack).is_ok());
    }

    #[test]
    fn app_serializes_as_display_name() {
        assert_eq!(serde_json::to_string(&App::Warp).unwrap(), "\"Warp\"");
        assert_eq!(App::Terminal.name(), "Terminal");
    }
}
