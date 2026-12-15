//! Comentários de vídeos e shorts do YouTube: leitura pela API interna do site (sem login e sem cota)
//! e envio pela conta (sessão do navegador ou OAuth do app do usuário, ver auth.rs).
//!
//! O /next do vídeo traz o "continuation" da seção de comentários; com ele o /next devolve o
//! cabeçalho (total, ordenação, caixa de comentar), as conversas (commentThreadRenderer) e o
//! "continuation" da próxima página. Os textos ficam nas "entidades" (frameworkUpdates), ligadas às
//! conversas pela commentKey. As respostas de uma conversa vêm do continuation da própria conversa.

use crate::api::{first, innertube, text, vs, walk};
use crate::auth::{YouTubeAuth, YouTubeWeb};
use serde_json::{Value, json};
use std::collections::HashMap;
use telespec_core::util::Res;

/// Um comentário (ou uma resposta).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub channel_id: String,
    pub avatar: String,
    pub text: String,
    /// "há 2 dias"
    pub time: String,
    /// "1,2 mil" ("" = nenhuma)
    pub likes: String,
    /// quantidade de respostas, já formatada ("" = nenhuma)
    pub replies: String,
    /// continuation para carregar as respostas ("" = não tem)
    pub replies_token: String,
    /// parâmetro para responder pela sessão do navegador ("" = sem sessão)
    pub reply_params: String,
    /// é o autor do vídeo
    pub creator: bool,
    /// é um comentário seu
    pub mine: bool,
    /// é resposta (recuado na lista)
    pub is_reply: bool,
}

/// Uma página de comentários.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommentPage {
    /// "2,4 mi de comentários" ("" quando a página não é a primeira)
    pub total: String,
    pub comments: Vec<Comment>,
    /// continuation da próxima página ("" = acabou)
    pub next: String,
    /// ordenações: (nome, continuation); a primeira é "Principais"
    pub sorts: Vec<(String, String)>,
    /// parâmetro de "comentar" pela sessão do navegador ("" = sem sessão)
    pub create_params: String,
    /// os comentários estão desativados no vídeo
    pub disabled: bool,
}

fn call(web: Option<&YouTubeWeb>, body: Value) -> Res<Value> {
    match web {
        Some(w) if w.active() => w.call("next", body),
        _ => innertube("next", body, "pt"),
    }
}

/// continuation da seção de comentários na resposta do /next do vídeo
fn section_token(d: &Value) -> String {
    for sec in walk(d, "itemSectionRenderer") {
        if vs(&sec["sectionIdentifier"]) == "comment-item-section" {
            let t = vs(first(sec, "token"));
            if !t.is_empty() {
                return t;
            }
        }
    }
    String::new()
}

/// Primeira página (ordenação "Principais") dos comentários do vídeo/short.
pub fn comments(web: Option<&YouTubeWeb>, video_id: &str) -> Res<CommentPage> {
    let d = call(web, json!({"videoId": video_id}))?;
    let tok = section_token(&d);
    if tok.is_empty() {
        return Ok(CommentPage { disabled: true, ..Default::default() });
    }
    comments_page(web, &tok)
}

/// Uma página a partir de um continuation (ordenação, "mais comentários" ou respostas).
pub fn comments_page(web: Option<&YouTubeWeb>, token: &str) -> Res<CommentPage> {
    let d = call(web, json!({"continuation": token}))?;
    Ok(parse(&d))
}

/// Lê uma resposta do /next com comentários.
pub fn parse(d: &Value) -> CommentPage {
    let mut page = CommentPage::default();
    // entidades: commentKey -> payload
    let mut ents: HashMap<&str, &Value> = HashMap::new();
    for m in walk(d, "mutations").into_iter().filter_map(|m| m.as_array()).flatten() {
        if let Some(k) = m["entityKey"].as_str() {
            ents.insert(k, &m["payload"]);
        }
    }
    let ent = |key: &str, kind: &str| -> Option<&Value> { ents.get(key).map(|p| &p[kind]).filter(|v| !v.is_null()) };
    let one = |vm: &Value, is_reply: bool, replies: Option<&Value>| -> Option<Comment> {
        let e = ent(&vs(&vm["commentKey"]), "commentEntityPayload")?;
        let p = &e["properties"];
        let tb = &e["toolbar"];
        let au = &e["author"];
        let likes = vs(&tb["likeCountNotliked"]);
        let surf = ent(&vs(&vm["toolbarSurfaceKey"]), "engagementToolbarSurfaceEntityPayload");
        let reply_params = surf.map(|s| vs(first(s, "createReplyParams"))).unwrap_or_default();
        let rr = replies.map(|r| &r["commentRepliesRenderer"]);
        Some(Comment {
            id: vs(&p["commentId"]),
            author: vs(&au["displayName"]),
            channel_id: vs(&au["channelId"]),
            avatar: vs(&au["avatarThumbnailUrl"]),
            text: text(&p["content"]),
            time: vs(&p["publishedTime"]),
            likes: if likes.chars().any(|c| c.is_ascii_digit()) && likes != "0" { likes } else { String::new() },
            replies: vs(&tb["replyCount"]),
            replies_token: rr.map(|r| vs(first(r, "token"))).unwrap_or_default(),
            reply_params,
            creator: au["isCreator"].as_bool().unwrap_or(false),
            mine: au["isCurrentUser"].as_bool().unwrap_or(false),
            is_reply,
        })
    };
    for act in walk(d, "continuationItems").into_iter().filter_map(|a| a.as_array()) {
        for it in act {
            if let Some(h) = it.get("commentsHeaderRenderer") {
                page.total = text(&h["countText"]);
                page.create_params = vs(first(&h["createRenderer"], "createCommentParams"));
                for s in walk(h, "subMenuItems").into_iter().filter_map(|a| a.as_array()).flatten() {
                    let t = vs(first(s, "token"));
                    if !t.is_empty() {
                        page.sorts.push((vs(&s["title"]), t));
                    }
                }
            } else if let Some(t) = it.get("commentThreadRenderer") {
                let vm = &t["commentViewModel"]["commentViewModel"];
                if let Some(c) = one(vm, false, t.get("replies")) {
                    page.comments.push(c);
                }
            } else if let Some(vm) = it.get("commentViewModel") {
                if let Some(c) = one(vm, true, None) {
                    page.comments.push(c);
                }
            } else if let Some(c) = it.get("continuationItemRenderer") {
                page.next = vs(first(c, "token"));
            }
        }
    }
    page
}

fn plain(r: &crate::auth::ApiResp, what: &str) -> Res<()> {
    if r.status == 200 || r.status == 201 {
        return Ok(());
    }
    let msg = vs(&r.json()["error"]["message"]);
    Err(format!("o YouTube recusou {what} ({}{})", r.status, if msg.is_empty() { String::new() } else { format!(": {msg}") }))
}

fn refused(d: &Value, what: &str) -> Res<()> {
    // a resposta de sucesso traz o comentário criado; sem ele, o YouTube recusou
    if !first(d, "commentThreadRenderer").is_null() || !first(d, "commentViewModel").is_null() || !first(d, "commentRenderer").is_null() {
        return Ok(());
    }
    if let Some(a) = d["actions"].as_array()
        && !a.is_empty()
        && first(d, "errorMessage").is_null()
    {
        return Ok(());
    }
    let m = text(&first(d, "errorMessage")["message"]);
    let m = if m.is_empty() { text(first(d, "errorMessage")) } else { m };
    Err(format!("o YouTube recusou {what}{}", if m.is_empty() { String::new() } else { format!(": {}", m.chars().take(150).collect::<String>()) }))
}

/// Comenta pela sessão do navegador (params = `CommentPage::create_params`).
pub fn create_web(web: &YouTubeWeb, params: &str, message: &str) -> Res<()> {
    if params.is_empty() {
        return Err("o YouTube não liberou comentar neste vídeo (recarregue os comentários)".into());
    }
    let d = web.call("comment/create_comment", json!({"createCommentParams": params, "commentText": message}))?;
    refused(&d, "o comentário")
}

/// Responde pela sessão do navegador (params = `Comment::reply_params`).
pub fn reply_web(web: &YouTubeWeb, params: &str, message: &str) -> Res<()> {
    if params.is_empty() {
        return Err("o YouTube não liberou responder este comentário (recarregue os comentários)".into());
    }
    let d = web.call("comment/create_comment_reply", json!({"createReplyParams": params, "commentText": message}))?;
    refused(&d, "a resposta")
}

/// Comenta pela API oficial (50 unidades da cota).
pub fn create_api(api: &YouTubeAuth, video_id: &str, message: &str) -> Res<()> {
    let body = json!({"snippet": {"videoId": video_id, "topLevelComment": {"snippet": {"textOriginal": message}}}});
    let r = api.api(reqwest::Method::POST, "/commentThreads", &[("part", "snippet")], Some(&body))?;
    plain(&r, "o comentário")
}

/// Responde pela API oficial (50 unidades da cota); `comment_id` pode ser o de uma resposta.
pub fn reply_api(api: &YouTubeAuth, comment_id: &str, message: &str) -> Res<()> {
    let parent = comment_id.split('.').next().unwrap_or(comment_id);
    let body = json!({"snippet": {"parentId": parent, "textOriginal": message}});
    let r = api.api(reqwest::Method::POST, "/comments", &[("part", "snippet")], Some(&body))?;
    plain(&r, "a resposta")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pagina_e_respostas() {
        let d: Value = serde_json::from_str(include_str!("fixtures/comments_page.json")).unwrap();
        let p = parse(&d);
        assert!(p.total.contains("comentários"), "{}", p.total);
        assert!(p.sorts.len() >= 2 && p.sorts[0].0 == "Principais");
        assert!(!p.next.is_empty());
        assert!(p.comments.len() >= 5);
        let c = &p.comments[0];
        assert!(!c.id.is_empty() && !c.author.is_empty() && !c.text.is_empty() && !c.time.is_empty());
        assert!(p.comments.iter().any(|c| !c.replies_token.is_empty() && !c.replies.is_empty()));
        let r = parse(&serde_json::from_str(include_str!("fixtures/comments_replies.json")).unwrap());
        assert!(r.comments.len() >= 5 && r.comments.iter().all(|c| c.is_reply && c.id.contains('.')));
    }

    #[test]
    #[ignore]
    fn de_verdade() {
        let p = comments(None, "dQw4w9WgXcQ").unwrap();
        println!("{} / {} comentários", p.total, p.comments.len());
        assert!(!p.comments.is_empty());
        let p2 = comments_page(None, &p.next).unwrap();
        assert!(!p2.comments.is_empty());
        // short
        let s = comments(None, "jNQXAC9IVRw").unwrap();
        assert!(!s.comments.is_empty() || s.disabled);
    }
}
