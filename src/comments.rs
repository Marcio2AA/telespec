//! Comentários dos vídeos e shorts do YouTube que estão abertos no player: carrega por páginas,
//! respostas de cada comentário, ordenação e envio (comentar/responder). O painel do chat mostra
//! isto no lugar do chat quando a vaga do chat é um vídeo gravado do YouTube.

use crate::app::{App, job};
use telespec_youtube::comments as yc;
use yc::{Comment, CommentPage};

/// Um comentário principal com as suas respostas (se já abertas).
#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub c: Comment,
    pub replies: Vec<Comment>,
    pub expanded: bool,
    pub loaded: bool,
    pub reply_next: String,
    pub busy: bool,
}

#[derive(Default)]
pub struct State {
    pub video_id: String,
    /// com sessão do navegador ativa quando carregou (precisa recarregar se mudar)
    pub with_web: bool,
    pub seq: u64,
    pub entries: Vec<Entry>,
    pub total: String,
    pub next: String,
    pub sorts: Vec<(String, String)>,
    pub sort: usize,
    pub create_params: String,
    pub busy: bool,
    pub more_busy: bool,
    pub disabled: bool,
    pub error: String,
    pub sending: bool,
}

impl State {
    fn apply(&mut self, p: CommentPage, append: bool) {
        if !append {
            self.entries.clear();
        }
        if !p.total.is_empty() {
            self.total = p.total;
        }
        if !p.sorts.is_empty() {
            // a ordenação escolhida continua escolhida (a resposta de uma ordenação não repete o menu)
            self.sorts = p.sorts;
        }
        if !p.create_params.is_empty() {
            self.create_params = p.create_params;
        }
        self.disabled = p.disabled;
        self.next = p.next;
        for c in p.comments {
            if !self.entries.iter().any(|e| e.c.id == c.id) {
                self.entries.push(Entry { c, ..Default::default() });
            }
        }
    }

    fn find(&self, id: &str) -> Option<&Comment> {
        self.entries.iter().flat_map(|e| std::iter::once(&e.c).chain(e.replies.iter())).find(|c| c.id == id)
    }
}

impl App {
    fn comments_vid(&self, idx: usize) -> String {
        let Some(sl) = self.slots.get(idx) else { return String::new() };
        if sl.platform() != "youtube" || !sl.info.vod {
            return String::new();
        }
        if sl.info.video_id.is_empty() { sl.yt.as_ref().map(|y| y.video_id.clone()).unwrap_or_default() } else { sl.info.video_id.clone() }
    }

    fn web_for_comments(&self) -> Option<std::sync::Arc<telespec_youtube::auth::YouTubeWeb>> {
        self.yt_web.active().then(|| self.yt_web.clone())
    }

    /// Carrega os comentários do vídeo da vaga `idx` (nada se já são os da tela).
    pub fn load_comments(&mut self, idx: usize) {
        let vid = self.comments_vid(idx);
        let web_now = self.yt_web.active();
        if vid.is_empty() {
            return;
        }
        let st = &self.comments;
        if st.video_id == vid && st.with_web == web_now && st.error.is_empty() {
            return;
        }
        self.start_comments(vid);
    }

    /// Recarrega do começo (erro, depois de comentar, ordenação "Principais").
    pub fn reload_comments(&mut self, idx: usize) {
        let vid = self.comments_vid(idx);
        if !vid.is_empty() {
            self.start_comments(vid);
        }
    }

    fn start_comments(&mut self, vid: String) {
        let st = &mut self.comments;
        let seq = st.seq + 1;
        *st = State { video_id: vid.clone(), with_web: self.yt_web.active(), seq, busy: true, ..Default::default() };
        self.dirty.comments = true;
        let web = self.web_for_comments();
        job(
            move || yc::comments(web.as_deref(), &vid),
            move |a, p| {
                let st = &mut a.comments;
                if st.seq == seq {
                    st.busy = false;
                    st.apply(p, false);
                    a.dirty.comments = true;
                }
            },
            move |a, e| {
                let st = &mut a.comments;
                if st.seq == seq {
                    st.busy = false;
                    st.error = e;
                    a.dirty.comments = true;
                }
            },
        );
    }

    /// Escolhe a ordenação (0 = Principais, 1 = Mais recentes).
    pub fn comments_sort(&mut self, i: usize) {
        let st = &mut self.comments;
        let Some((_, tok)) = st.sorts.get(i).cloned() else { return };
        if st.busy || i == st.sort {
            return;
        }
        st.seq += 1;
        let seq = st.seq;
        st.sort = i;
        st.busy = true;
        st.entries.clear();
        st.next.clear();
        st.error.clear();
        self.dirty.comments = true;
        let web = self.web_for_comments();
        job(
            move || yc::comments_page(web.as_deref(), &tok),
            move |a, p| {
                if a.comments.seq == seq {
                    a.comments.busy = false;
                    a.comments.apply(p, false);
                    a.dirty.comments = true;
                }
            },
            move |a, e| {
                if a.comments.seq == seq {
                    a.comments.busy = false;
                    a.comments.error = e;
                    a.dirty.comments = true;
                }
            },
        );
    }

    /// Próxima página de comentários (ao chegar no fim da lista).
    pub fn comments_more(&mut self) {
        let st = &mut self.comments;
        if st.busy || st.more_busy || st.next.is_empty() {
            return;
        }
        st.more_busy = true;
        let (seq, tok) = (st.seq, st.next.clone());
        self.dirty.comments = true;
        let web = self.web_for_comments();
        job(
            move || yc::comments_page(web.as_deref(), &tok),
            move |a, p| {
                if a.comments.seq == seq {
                    a.comments.more_busy = false;
                    a.comments.apply(p, true);
                    a.dirty.comments = true;
                }
            },
            move |a, e| {
                if a.comments.seq == seq {
                    a.comments.more_busy = false;
                    a.toast(format!("Não deu para carregar mais comentários: {e}"));
                    a.dirty.comments = true;
                }
            },
        );
    }

    /// Respostas de um comentário: `more` = mais respostas; senão mostra/esconde.
    pub fn comment_replies(&mut self, id: &str, more: bool) {
        let st = &mut self.comments;
        let Some(e) = st.entries.iter_mut().find(|e| e.c.id == id) else { return };
        if e.busy {
            return;
        }
        let tok = if !e.loaded {
            e.c.replies_token.clone()
        } else if more {
            e.reply_next.clone()
        } else {
            e.expanded = !e.expanded;
            self.dirty.comments = true;
            return;
        };
        if tok.is_empty() {
            return;
        }
        e.expanded = true;
        e.busy = true;
        let (seq, id) = (st.seq, id.to_string());
        self.dirty.comments = true;
        let web = self.web_for_comments();
        let id2 = id.clone();
        job(
            move || yc::comments_page(web.as_deref(), &tok),
            move |a, p| {
                if a.comments.seq != seq {
                    return;
                }
                if let Some(e) = a.comments.entries.iter_mut().find(|e| e.c.id == id) {
                    e.busy = false;
                    e.loaded = true;
                    e.reply_next = p.next;
                    for c in p.comments {
                        if !e.replies.iter().any(|r| r.id == c.id) {
                            e.replies.push(c);
                        }
                    }
                }
                a.dirty.comments = true;
            },
            move |a, m| {
                if a.comments.seq != seq {
                    return;
                }
                if let Some(e) = a.comments.entries.iter_mut().find(|e| e.c.id == id2) {
                    e.busy = false;
                    if !e.loaded {
                        e.expanded = false;
                    }
                }
                a.toast(format!("Não deu para carregar as respostas: {m}"));
                a.dirty.comments = true;
            },
        );
    }

    /// Comenta no vídeo da vaga `idx` (ou responde ao comentário `reply_to`, se não vazio).
    pub fn send_comment(&mut self, idx: usize, message: &str, reply_to: &str) {
        let message = message.trim().to_string();
        let vid = self.comments_vid(idx);
        if message.is_empty() || vid.is_empty() || self.comments.sending {
            return;
        }
        if !self.yt_account() {
            self.toast("Entre com o YouTube para comentar (menu do avatar → YouTube).");
            return;
        }
        let web = self.web_for_comments();
        let api = self.yt_auth.logged_in().then(|| self.yt_auth.clone());
        let reply = (!reply_to.is_empty()).then(|| reply_to.to_string());
        let params = match &reply {
            Some(id) => self.comments.find(id).map(|c| c.reply_params.clone()).unwrap_or_default(),
            None => self.comments.create_params.clone(),
        };
        self.comments.sending = true;
        self.dirty.comments = true;
        let seq = self.comments.seq;
        job(
            move || {
                // sessão do navegador primeiro (sem cota); sem ela (ou sem o parâmetro), a API do app
                if let (Some(w), false) = (&web, params.is_empty()) {
                    return match &reply {
                        Some(_) => yc::reply_web(w, &params, &message),
                        None => yc::create_web(w, &params, &message),
                    };
                }
                match (&api, &reply) {
                    (Some(a), Some(id)) => yc::reply_api(a, id, &message),
                    (Some(a), None) => yc::create_api(a, &vid, &message),
                    _ => Err("recarregue os comentários e tente de novo (o YouTube não liberou comentar com a sessão atual)".into()),
                }
            },
            move |a, ()| {
                a.comments.sending = false;
                a.toast("Comentário enviado. Ele pode demorar alguns segundos para aparecer.");
                if a.comments.seq == seq {
                    a.reload_comments(idx);
                }
                a.dirty.comments = true;
            },
            move |a, e| {
                a.comments.sending = false;
                a.toast(format!("Não deu para enviar o comentário: {e}"));
                a.dirty.comments = true;
            },
        );
    }
}
