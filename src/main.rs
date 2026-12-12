//! TeleSpec — player nativo de lives da Twitch, da Kick e do YouTube (Rust + Slint + libmpv).
#![allow(dead_code)] // provisório: o app.rs ainda está sendo escrito

mod app;
mod backend;
mod bridge;
mod images;
mod mpv;
mod player;
mod variant;
mod video;

fn main() {
    telespec_core::util::init_log();
    telespec_core::config::migrate();
    println!("TeleSpec: em construção");
}
