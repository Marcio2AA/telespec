//! Núcleo do TeleSpec: utilidades, configuração, o `Item` (canal/live/vídeo), o contrato
//! dos chats e os emotes de terceiros.
pub mod chat;
pub mod config;
pub mod emotes;
pub mod item;
pub mod util;

pub use item::Item;
pub use util::Res;
