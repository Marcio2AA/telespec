//! Um canal, live, vídeo ou categoria — o "dicionário" que o Palco passava entre o backend e o QML.
//! Mesmas chaves (camelCase) do Palco, então favoritos e config continuam compatíveis.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Item {
    pub platform: String,
    /// "", "channel", "category", "video", "stream"...
    pub kind: String,
    pub login: String,
    pub name: String,
    pub user_id: String,
    pub title: String,
    pub game: String,
    pub game_id: String,
    pub viewers: i64,
    pub thumb: String,
    pub avatar: String,
    pub live: bool,
    /// categoria: id e capa
    pub id: String,
    pub art: String,
    /// YouTube
    pub video_id: String,
    pub vod: bool,
    pub short: bool,
    pub upcoming: bool,
    pub duration: String,
    pub meta: String,
    pub language: String,
    /// o resto (ex.: chatroomId da Kick, tab do YouTube)
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Item {
    pub fn platform(&self) -> &str {
        match self.platform.as_str() {
            "kick" => "kick",
            "youtube" => "youtube",
            _ => "twitch",
        }
    }
    /// "twitch:login", "kick:slug" ou "youtube:<id do canal>" (só para comparar)
    pub fn key(&self) -> String {
        format!("{}:{}", self.platform(), self.login.to_lowercase())
    }
    /// Como key, mas um vídeo gravado do YouTube é identificado pelo vídeo.
    pub fn slot_key(&self) -> String {
        if self.platform() == "youtube" && self.vod && !self.video_id.is_empty() {
            format!("youtube:v:{}", self.video_id)
        } else {
            self.key()
        }
    }
    pub fn extra_str(&self, k: &str) -> String {
        match self.extra.get(k) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    }
    pub fn set_extra(&mut self, k: &str, v: impl Into<Value>) {
        self.extra.insert(k.into(), v.into());
    }
    pub fn from_value(v: &Value) -> Item {
        serde_json::from_value(v.clone()).unwrap_or_default()
    }
    pub fn from_map(m: &Map<String, Value>) -> Item {
        Self::from_value(&Value::Object(m.clone()))
    }
}
