//! Qualidade de vídeo comum às três plataformas (cada crate tem a sua struct igual).

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Variant {
    /// "chunked", "720p60", "audio_only"... (a escolha salva no config)
    pub group: String,
    /// "1080p60 (source)", "720p60"...
    pub name: String,
    /// "1920x1080" ou ""
    pub resolution: String,
    pub framerate: f64,
    pub bandwidth: i64,
    pub codecs: String,
    pub url: String,
}

macro_rules! conv {
    ($t:ty) => {
        impl From<$t> for Variant {
            fn from(v: $t) -> Variant {
                Variant {
                    group: v.group,
                    name: v.name,
                    resolution: v.resolution,
                    framerate: v.framerate as f64,
                    bandwidth: v.bandwidth as i64,
                    codecs: v.codecs,
                    url: v.url,
                }
            }
        }
    };
}

conv!(telespec_twitch::playback::Variant);
conv!(telespec_kick::api::Variant);
conv!(telespec_youtube::api::Variant);

impl From<Variant> for telespec_twitch::playback::Variant {
    fn from(v: Variant) -> Self {
        telespec_twitch::playback::Variant {
            group: v.group,
            name: v.name,
            resolution: v.resolution,
            framerate: v.framerate as _,
            bandwidth: v.bandwidth as _,
            codecs: v.codecs,
            url: v.url,
        }
    }
}
