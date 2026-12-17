use serde::{Deserialize, Serialize};

mod download_queue;
pub use download_queue::{DownloadQueueState, DownloadQueueUpdate};

#[derive(Debug, Clone)]
pub struct Source {
    pub id: i64,
    pub name: String,
    pub version: String,
    pub icon: String,
    pub has_update: bool,
    pub installed: bool,
}

#[derive(Debug, Clone)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub is_admin: bool,
    pub telegram_chat_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStatus {
    pub activated: bool,
    pub version: String,
    pub loggedin: bool,
    pub is_admin: bool,
}

impl Default for ServerStatus {
    fn default() -> Self {
        Self {
            activated: false,
            version: "0.0.0".to_string(),
            loggedin: false,
            is_admin: false,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DownloadQueue {
    pub source_name: String,
    pub manga_title: String,
    pub chapter_id: i64,
    pub chapter_title: String,
    pub downloaded: i64,
    pub error: Option<String>,
    pub total: i64,
    pub priority: i64,
    pub date_added: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Category {
    pub id: Option<i64>,
    pub name: String,
    pub count: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum TriState {
    #[default]
    Ignored = 0,
    Included = 1,
    Excluded = 2,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub enum InputType {
    String(String),
    Number(f64),
    Boolean(bool),
}

impl From<String> for InputType {
    fn from(s: String) -> Self {
        Self::String(s)
    }
}

impl From<&str> for InputType {
    fn from(s: &str) -> Self {
        Self::String(s.to_string())
    }
}

impl From<f64> for InputType {
    fn from(n: f64) -> Self {
        Self::Number(n)
    }
}

impl From<bool> for InputType {
    fn from(b: bool) -> Self {
        Self::Boolean(b)
    }
}

impl std::fmt::Display for InputType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InputType::String(val) => write!(f, "{val}"),
            InputType::Number(val) => write!(f, "{val}"),
            InputType::Boolean(val) => write!(f, "{val}"),
        }
    }
}

/// A source filter or preference. The wire format is the same as the
/// GraphQL `InputList` scalar: each state field is the plain value.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub enum Input {
    Text {
        name: String,
        state: Option<String>,
    },
    Checkbox {
        name: String,
        state: Option<bool>,
    },
    Select {
        name: String,
        values: Vec<InputType>,
        state: Option<i64>,
    },
    Group {
        name: String,
        state: Vec<Input>,
    },
    Sort {
        name: String,
        values: Vec<InputType>,
        selection: Option<(i64, bool)>,
    },
    State {
        name: String,
        selected: Option<TriState>,
    },
}
