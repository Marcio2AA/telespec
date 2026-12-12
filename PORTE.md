# Porte Palco (Python/PySide6/QML) → TeleSpec (Rust + Slint)

Código original (só leitura): `/home/marcio/.claude/jobs/0656aa8a/tmp/palco-ref/palco/` (Python) e
`.../palco-ref/palco/qml/` (QML). O TeleSpec deve fazer TUDO o que o Palco faz, com a mesma lógica,
mesmas mensagens para o usuário (português do Brasil) e mesmos arquivos de config.

## Regras
- Tudo em **português do Brasil**: comentários, mensagens de erro, textos da interface.
  Troque "Palco" por "TeleSpec" nos textos visíveis (o nome novo do app).
- **Rede bloqueante**: `telespec_core::util::http()` (reqwest::blocking compartilhado, UA de navegador)
  ou um `reqwest::blocking::Client` próprio quando precisar de cookies/cabeçalhos especiais.
  Threads com `std::thread`. Nada de tokio/async.
- Erros: `telespec_core::Res<T>` = `Result<T, String>`; a String é a mensagem para o usuário
  (como o `str(e)` das exceções do Palco). Use `telespec_core::util::err` para converter.
- Dados de canal/live/vídeo/categoria: `telespec_core::Item` (crates/core/src/item.rs), mesmas chaves
  camelCase dos dicts do Palco; o que não tiver campo vai em `extra`.
- JSON livre: `serde_json::Value`. Config: `telespec_core::config` (mesmos nomes de arquivo do Palco).
- Log: `log::info!/debug!/warn!` (o `log::debug!` equivale ao PALCO_DEBUG).
- Chats implementam `telespec_core::chat::ChatClient` e avisam por `ChatSink` (crates/core/src/chat.rs).
  Cada mensagem vira `ChatLine` com `parts` (palavras e emotes separados, para o FlexboxLayout).
- **Não** mexa em arquivos fora do seu crate/arquivos designados, nem no Cargo.toml da raiz
  (dependências novas: `cargo add -p <seu-crate> ...`; se o Cargo.lock estiver ocupado, tente de novo).
- Verifique com `cargo check -p <seu-crate>` e `cargo test -p <seu-crate>` (escreva testes de
  parsing com dados reais quando der; testes de rede podem bater na internet de verdade, mas
  marque-os `#[ignore]`). Zero warnings no seu crate.
- API pública: funções com os mesmos nomes do Python em snake_case (ex.: `kick.top_streams` →
  `telespec_kick::api::top_streams`). Documente cada função pública numa linha.
- Não faça commits: o coordenador comita.
