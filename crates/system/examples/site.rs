//! Abre a janela "Seguir no site": `cargo run -p telespec-system --example site -- <url>`.
fn main() {
    let url = std::env::args().nth(1).unwrap_or_else(|| "https://www.twitch.tv/".into());
    std::process::exit(telespec_system::site::run_site_window(&url));
}
