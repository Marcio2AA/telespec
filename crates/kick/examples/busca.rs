//! Busca na Kick (teste de rede): `cargo run -p telespec-kick --example busca -- gaules`
fn main() {
    let q = std::env::args().nth(1).unwrap_or_else(|| "gaules".into());
    for i in 0..3 {
        match telespec_kick::api::search(&q) {
            Ok(r) => println!("{i}: {} canais, {} categorias", r.channels.len(), r.categories.len()),
            Err(e) => println!("{i}: erro {e}"),
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}
