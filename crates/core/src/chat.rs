//! Contrato comum dos chats (Twitch IRC, Kick Pusher, YouTube): cada cliente recebe um `ChatSink`
//! e avisa por ele, de QUALQUER thread. O app converte em modelos da interface.
//! Mesmo formato do ChatModel do Palco: nome, cor, partes (texto/emote), sistema, itálico, resposta.

use std::sync::Arc;

pub const MAX_MESSAGES: usize = 300;
pub const EMOTE_HEIGHT: i32 = 28;

/// Um pedaço de mensagem: palavra/trecho de texto ou emote (imagem).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Part {
    /// true = emote (usa `url`, `w`, `h`); false = texto
    pub emote: bool,
    /// texto do trecho; no emote, o nome dele (dica/fallback)
    pub text: String,
    pub url: String,
    /// tamanho de exibição em px (0 = proporcional à altura)
    pub w: i32,
    pub h: i32,
    /// emote "zero-width" da 7TV (sobreposto ao anterior)
    pub zero_width: bool,
    /// trecho é um link (abre no navegador)
    pub link: bool,
}

impl Part {
    pub fn text(t: impl Into<String>) -> Part {
        Part { text: t.into(), ..Default::default() }
    }
    pub fn emote(name: impl Into<String>, url: impl Into<String>, w: i32, h: i32) -> Part {
        Part { emote: true, text: name.into(), url: url.into(), w, h, ..Default::default() }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatLine {
    /// nome exibido do autor ("" em avisos do sistema)
    pub name: String,
    /// cor do nome "#rrggbb" (já legível no fundo escuro)
    pub color: String,
    /// texto puro da mensagem (usado quando não há partes, ex.: mensagem apagada)
    pub text: String,
    /// aviso do sistema/canal (ex.: "Conectado", "modo só-inscritos")
    pub system: bool,
    pub login: String,
    pub id: String,
    pub parts: Vec<Part>,
    /// /me (ação)
    pub italic: bool,
    /// é uma resposta a outra mensagem
    pub reply: bool,
    /// URLs das insígnias (badges) do autor, na ordem
    pub badges: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum ChatEvent {
    /// nova mensagem na sala `room`
    Line { room: String, line: ChatLine },
    /// moderador apagou mensagem (msg_id) ou baniu/silenciou alguém (login)
    Deleted { room: String, msg_id: String, login: String },
    /// limpou o chat inteiro
    Clear { room: String },
    /// a conexão (ou o login para enviar) mudou: o app relê `connected()`/`can_send()`
    ConnectedChanged,
    /// o token foi recusado: o app renova e chama de novo a identidade
    AuthFailed,
    /// envio falhou
    SendFailed { room: String, error: String },
    /// o canal da sala `room` mandou o público para outro (raid da Twitch, host da Kick,
    /// redirecionamento do YouTube): o app segue. `target` = login/slug do destino (vazio no
    /// YouTube, que só informa o vídeo em `video_id`); `name` = nome exibido do destino.
    Raid { room: String, target: String, name: String, video_id: String },
}

pub type ChatSink = Arc<dyn Fn(ChatEvent) + Send + Sync>;

/// O que o app espera de cada cliente de chat. Salas: Twitch = login do canal,
/// Kick = slug, YouTube = id do canal (ou "v:<id do vídeo>" para vídeos gravados).
pub trait ChatClient: Send + Sync {
    /// Entra na sala (idempotente; conta referências se a mesma sala for aberta 2x).
    fn join(&self, room: &str);
    /// Sai da sala.
    fn part(&self, room: &str);
    /// Sai de todas.
    fn leave(&self);
    /// Envia mensagem (falha avisa por ChatEvent::SendFailed).
    fn send(&self, room: &str, text: &str);
    /// Conectado ao servidor do chat.
    fn connected(&self) -> bool;
    /// Tem login para enviar mensagens nesta plataforma.
    fn can_send(&self) -> bool;
    /// Mostra um aviso do sistema na sala (ex.: "Vídeos gravados não têm chat").
    fn notice(&self, room: &str, text: &str);
}

/// Cor legível no fundo escuro do chat (#18181b): clareia cores escuras demais, como a Twitch faz.
pub fn readable_color(hex: &str, name: &str) -> String {
    let parse = |h: &str| -> Option<(u8, u8, u8)> {
        let h = h.strip_prefix('#')?;
        if h.len() != 6 {
            return None;
        }
        let v = u32::from_str_radix(h, 16).ok()?;
        Some(((v >> 16) as u8, (v >> 8) as u8, v as u8))
    };
    let (r, g, b) = parse(hex).unwrap_or_else(|| {
        const DEF: [(u8, u8, u8); 15] = [
            (255, 0, 0), (0, 0, 255), (0, 128, 0), (178, 34, 34), (255, 127, 80), (154, 205, 50),
            (255, 69, 0), (46, 139, 87), (218, 165, 32), (210, 105, 30), (95, 158, 160), (30, 144, 255),
            (255, 105, 180), (138, 43, 226), (0, 255, 127),
        ];
        let h = name.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
        DEF[(h % 15) as usize]
    });
    let lum = (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0;
    let (r, g, b) = if lum >= 0.35 {
        (r, g, b)
    } else {
        let t = (0.35 - lum) / 0.35 * 0.6 + 0.25;
        let mix = |c: u8| (c as f32 + (255.0 - c as f32) * t).round() as u8;
        (mix(r), mix(g), mix(b))
    };
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Divide texto em partes de palavras (para o FlexboxLayout quebrar linha), trocando por emote
/// as palavras que `lookup` reconhece e marcando links.
pub fn words_to_parts(text: &str, lookup: &dyn Fn(&str) -> Option<Part>, out: &mut Vec<Part>) {
    for w in text.split_whitespace() {
        if let Some(p) = lookup(w) {
            out.push(p);
        } else {
            let mut p = Part::text(w);
            p.link = w.starts_with("http://") || w.starts_with("https://");
            out.push(p);
        }
    }
}
