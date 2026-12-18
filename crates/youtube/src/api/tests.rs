//! Testes do api.rs: parsing com JSON no formato real e, marcados #[ignore], contra o YouTube
//! de verdade (`cargo test -p telespec-youtube -- --ignored --nocapture`).

use super::*;

#[test]
fn contagens() {
    assert_eq!(count("11 mil assistindo"), 11_000);
    assert_eq!(count("1,2 mi de visualizações"), 1_200_000);
    assert_eq!(count("245 assistindo"), 245);
    assert_eq!(count("nada"), 0);
    assert_eq!(digits("1.234 assistindo"), 1234);
    assert_eq!(dur_secs("1:02:03"), 3723);
    assert_eq!(dur_secs("49:40"), 2980);
    assert_eq!(dur_secs("Ao vivo"), 0);
    assert_eq!(label(1080, 60.0), "1080p60");
    assert_eq!(label(720, 30.0), "720p");
    assert_eq!(label(1080, 59.94), "1080p60");
}

#[test]
fn textos_e_walk() {
    let v = json!({"a": {"runs": [{"text": "Olá "}, {"text": "mundo"}]}, "b": {"simpleText": "x"},
                    "c": [{"k": 1}, {"z": {"k": 2}}], "k": 0});
    assert_eq!(text(&v["a"]), "Olá mundo");
    assert_eq!(text(&v["b"]), "x");
    assert_eq!(text(&v["nada"]), "");
    // ordem do Python: chaves na ordem do JSON, valor antes dos filhos
    let ks: Vec<String> = walk(&v, "k").iter().map(|x| x.to_string()).collect();
    assert_eq!(ks, ["1", "2", "0"]);
    let t = json!([{"url": "//a", "width": 10}, {"url": "//b", "width": 30}, {"url": "//c", "width": 30}]);
    assert_eq!(best_thumb(&t), "https://b");
}

#[test]
fn links() {
    assert_eq!(video_id_from("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1"), "dQw4w9WgXcQ");
    assert_eq!(video_id_from("https://youtu.be/dQw4w9WgXcQ"), "dQw4w9WgXcQ");
    assert_eq!(video_id_from("https://www.youtube.com/shorts/abcdefghijk"), "abcdefghijk");
    assert_eq!(video_id_from("nada"), "");
    assert_eq!(resolve_channel("UCX6OQ3DkcsbYNE6H8uQQuVA").unwrap(), "UCX6OQ3DkcsbYNE6H8uQQuVA");
    assert_eq!(
        resolve_channel("https://www.youtube.com/channel/UCX6OQ3DkcsbYNE6H8uQQuVA/videos").unwrap(),
        "UCX6OQ3DkcsbYNE6H8uQQuVA"
    );
    assert_eq!(resolve_channel("qualquer coisa").unwrap(), "");
}

#[test]
fn rss_data() {
    assert_eq!(iso_to_epoch("1970-01-02T00:00:00+00:00"), Some(86400.0));
    assert_eq!(iso_to_epoch("2000-03-01T00:00:00+00:00"), Some(951_868_800.0));
}

#[test]
fn video_renderer() {
    let v = json!({
        "videoId": "abcdefghijk",
        "title": {"runs": [{"text": "Live de teste"}]},
        "ownerText": {"runs": [{"text": "Canal", "navigationEndpoint": {"browseEndpoint": {"browseId": "UCaaaaaaaaaaaaaaaaaaaaaa"}}}]},
        "viewCountText": {"runs": [{"text": "1.234"}, {"text": " assistindo"}]},
        "badges": [{"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "AO VIVO"}}],
        "channelThumbnailSupportedRenderers": {"channelThumbnailWithLinkRenderer": {"thumbnail": {"thumbnails": [{"url": "https://av", "width": 68}]}}}
    });
    let it = video_item(&v).unwrap();
    assert!(it.live);
    assert_eq!(it.viewers, 1234);
    assert_eq!(it.login, "UCaaaaaaaaaaaaaaaaaaaaaa");
    assert_eq!(it.name, "Canal");
    assert_eq!(it.avatar, "https://av");
    assert!(it.thumb.contains("mqdefault_live.jpg"));
}

#[test]
fn lockup_e_short() {
    let lv = json!({
        "contentId": "VIDEO000001", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
        "contentImage": {"thumbnailViewModel": {"image": {"sources": [{"url": "https://t1", "width": 168}, {"url": "https://t2", "width": 336}]},
            "overlays": [{"thumbnailOverlayBadgeViewModel": {"thumbnailBadges": [{"thumbnailBadgeViewModel": {"text": "12:34", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT"}}]}}]}},
        "metadata": {"lockupMetadataViewModel": {"title": {"content": "Um vídeo"},
            "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [{"text": {"content": "1,2 mi de visualizações"}}, {"text": {"content": "há 2 dias"}}]}]}}}}
    });
    let ch = Item { login: "UCx".into(), name: "Canal".into(), ..Default::default() };
    let it = lockup_item(&lv, &ch).unwrap();
    assert_eq!(it.duration, "12:34");
    assert!(it.vod && !it.live && !it.upcoming);
    assert_eq!(it.thumb, "https://t2");
    assert_eq!(it.meta, "1,2 mi de visualizações • há 2 dias");
    assert_eq!(it.kind, "video");
    let sv = json!({"entityId": "shorts-shelf-item-SHORT000001",
        "overlayMetadata": {"primaryText": {"content": "Short"}, "secondRow": {"metadataParts": [{"text": {"content": "3 mi de visualizações"}}]}},
        "thumbnailViewModel": {"thumbnailViewModel": {"image": {"sources": [{"url": "https://s", "width": 405}]}}}});
    let s = short_item(&sv, &ch).unwrap();
    assert_eq!(s.video_id, "SHORT000001");
    assert!(s.short && s.vod);
    assert_eq!(s.meta, "3 mi de visualizações");
}

#[test]
fn variantes_dash() {
    let res = LiveRes {
        dash: vec![
            json!({"format_id": "140", "vcodec": "none", "acodec": "mp4a.40.2", "ext": "m4a", "abr": 128, "url": "a"}),
            json!({"format_id": "137", "vcodec": "avc1.640028", "acodec": "none", "height": 1080, "width": 1920, "fps": 30, "tbr": 4000, "url": "v"}),
            json!({"format_id": "248", "vcodec": "vp9", "acodec": "none", "height": 1080, "width": 1920, "fps": 30, "tbr": 5000, "url": "v"}),
            json!({"format_id": "313", "vcodec": "vp9", "acodec": "none", "height": 2160, "width": 3840, "fps": 60, "tbr": 20000, "url": "v"}),
        ],
        ..Default::default()
    };
    let v = variants(&res).unwrap();
    let names: Vec<&str> = v.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["2160p60 (fonte)", "1080p", "audio_only"]);
    assert_eq!(v[1].url, "ytdash:137:140");
    assert_eq!(v[0].group, "chunked");
    assert_eq!(v[2].url, "ytdash::140");
}

#[test]
fn variantes_vod() {
    let res = VodRes {
        audio: "234".into(),
        videos: vec![
            json!({"format_id": "301", "vcodec": "avc1.64002a", "height": 1080, "width": 1920, "fps": 60, "tbr": 5000}),
            json!({"format_id": "617", "vcodec": "vp09.00.40.08", "height": 1080, "width": 1920, "fps": 60, "tbr": 6000}),
            json!({"format_id": "x", "vcodec": "avc1", "height": 1080, "width": 608, "fps": 30, "tbr": 100}),
        ],
        ..Default::default()
    };
    let v = vod_variants(&res);
    assert_eq!(v[0].url, "ytvod:301:234");
    assert_eq!(v[0].name, "1080p60 (fonte)");
    assert_eq!(v.len(), 2);
    assert_eq!(v[1].url, "ytvod::234");
}

// ------------------------------------------------ rede de verdade (cargo test -- --ignored)

#[test]
#[ignore]
fn rede_top_streams_e_resolve() {
    let l = top_streams("", "").unwrap();
    assert!(!l.is_empty());
    println!("top_streams: {} lives; 1ª: {:?} — {} ({} assistindo)", l.len(), l[0].name, l[0].title, l[0].viewers);
    let it = &l[0];
    let st = video_status(&it.video_id, true).unwrap();
    println!("video_status: {st:?}");
    let res = resolve(it).unwrap();
    println!("resolve: {} dash, hls={}, título {:?}, canal {} ({}), {} assistindo", res.dash.len(), !res.hls.is_empty(), res.title, res.name, res.channel_id, res.viewers);
    let v = variants(&res).unwrap();
    for x in &v {
        println!("  {} | {} | {} | {}", x.group, x.name, x.resolution, x.url.chars().take(70).collect::<String>());
    }
    assert!(!v.is_empty());
    // só canal (como um favorito): /channel/<id>/live
    let by_channel = resolve(&Item { login: it.login.clone(), ..Default::default() });
    println!("resolve pelo canal: {:?}", by_channel.map(|r| (r.video_id, r.dash.len())));
}

#[test]
#[ignore]
fn rede_busca_categorias() {
    let r = search("minecraft", "").unwrap();
    println!("busca: {} canais, {} lives, {} vídeos", r.channels.len(), r.lives.len(), r.videos.len());
    for c in r.channels.iter().take(3) {
        println!("  canal {} {} | {} | live={}", c.login, c.name, c.title, c.live);
    }
    for c in r.lives.iter().take(3) {
        println!("  live {} {} | {} | {}", c.login, c.name, c.title, c.viewers);
    }
    for c in r.videos.iter().take(3) {
        println!("  vídeo {} {} | {} | {}", c.video_id, c.title, c.duration, c.meta);
    }
    assert!(!r.channels.is_empty() && !r.videos.is_empty());
    let cats = categories("");
    println!("categorias: {} de {} com capa", cats.iter().filter(|c| !c.art.is_empty()).count(), cats.len());
}

#[test]
#[ignore]
fn rede_canal() {
    let cid = resolve_channel("@MrBeast").unwrap();
    println!("resolve_channel: {cid}");
    assert!(cid.starts_with("UC"));
    let p = channel_page(&cid, "videos", "").unwrap();
    let ch = p.channel.clone().unwrap();
    println!(
        "canal {} {} handle={} stats={} banner={} abas={:?} itens={} cont={}",
        ch.login, ch.name, ch.extra_str("handle"), ch.extra_str("stats"), !ch.extra_str("banner").is_empty(), p.tabs, p.items.len(), !p.continuation.is_empty()
    );
    for it in p.items.iter().take(3) {
        println!("  {} {} | {} | {}", it.video_id, it.title, it.duration, it.meta);
    }
    assert!(!p.items.is_empty());
    let more = channel_page(&cid, "videos", &p.continuation).unwrap();
    println!("continuação: {} itens", more.items.len());
    let s = channel_page(&cid, "shorts", "").unwrap();
    println!("shorts: {} itens; 1º {:?}", s.items.len(), s.items.first().map(|x| (&x.video_id, &x.title, &x.meta)));
    let st = channel_page(&cid, "streams", "").unwrap();
    println!("aba Ao vivo: {} itens", st.items.len());
    let b = channel_basic(&cid).unwrap();
    println!("channel_basic: {} {}", b.name, !b.avatar.is_empty());
    let info = video_info(&p.items[0].video_id, None).unwrap();
    println!("video_info: {info:?}");
    let (live, off) = subscriptions_live(&[b], None);
    println!("subscriptions_live: {} ao vivo, {} offline", live.len(), off.len());
}

#[test]
#[ignore]
fn rede_inscricoes_ao_vivo() {
    // um canal que está ao vivo agora (pelo "Em alta") tem de aparecer como ao vivo
    let l = top_streams("", "").unwrap();
    let chans: Vec<Item> = l.iter().take(3).map(|x| Item { login: x.login.clone(), name: x.name.clone(), ..Default::default() }).collect();
    let (live, off) = subscriptions_live(&chans, None);
    println!("subscriptions_live: {} ao vivo, {} offline", live.len(), off.len());
    for x in &live {
        println!("  {} {} {} {}", x.name, x.video_id, x.viewers, x.title);
    }
    let hint: HashSet<String> = chans.iter().map(|c| c.login.clone()).collect();
    let (live2, _) = subscriptions_live(&chans, Some(&hint));
    println!("com live_hint: {} ao vivo", live2.len());
}

#[test]
#[ignore]
fn rede_vod() {
    let VodOrLive::Vod(r) = resolve_vod("dQw4w9WgXcQ").unwrap() else { panic!("era live?") };
    println!(
        "vod: {} — {} ({} s), {} formatos, {} vídeos, áudio {} (reserva {}), {} reservas de vídeo",
        r.title, r.name, r.duration, r.formats.len(), r.videos.len(), r.audio, r.audio_alt, r.video_alt.len()
    );
    let v = vod_variants(&r);
    for x in &v {
        println!("  {} | {} | {} | {}", x.group, x.name, x.resolution, x.url);
    }
    assert!(!v.is_empty());
    let first = v[0].url.split(':').nth(1).unwrap().to_string();
    println!("probe vídeo {first}: {}", probe(&r.formats[&first], 3));
    println!("probe áudio {}: {}", r.audio, probe(&r.formats[&r.audio], 3));
}

/// Com o RPM e o yt-dlp do sistema instalados, vale o do pacote.
#[test]
fn ytdlp_do_pacote_vem_antes_do_sistema() {
    let d = std::env::temp_dir().join(format!("telespec-ytdlp-{}", std::process::id()));
    let name = if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" };
    std::fs::create_dir_all(d.join("bin")).unwrap();
    std::fs::create_dir_all(d.join("lib/telespec")).unwrap();
    let exe = d.join("bin/telespec");
    assert_eq!(super::ytdlp_bundled(&exe), None);
    std::fs::write(d.join("bin").join(name), "sistema").unwrap();
    let achado = || std::fs::read_to_string(super::ytdlp_bundled(&exe).unwrap()).unwrap();
    assert_eq!(achado(), "sistema");
    std::fs::write(d.join("lib/telespec").join(name), "pacote").unwrap();
    assert_eq!(achado(), "pacote");
    let _ = std::fs::remove_dir_all(&d);
}
