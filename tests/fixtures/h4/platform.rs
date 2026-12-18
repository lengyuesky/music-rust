//! 真实平台进程提供同名、同歌手、同长度的换平台候选；歌词和图片刻意留给音源回落。

use lxsc_plugin_sdk::{PlatformPlugin, PluginContext, PluginResult, async_trait, run_platform};
use lxsc_proto::{
    ErrorCode, Lyrics, Page, PicResponse, PluginError, Track, TrackArtist, TrackMediaRequest,
    platform::{SearchRequest, TrackRequest},
};
use serde_json::json;

struct PlaybackPlatform;

fn track(platform: &str, key: &str) -> Track {
    Track {
        id: None,
        platform: platform.into(),
        key: key.into(),
        name: format!("H4-{key}"),
        artists: vec![TrackArtist {
            name: "测试歌手".into(),
            id: None,
        }],
        album: None,
        duration_ms: 1000,
        cover: None,
        qualities: Vec::new(),
        extra: Some(json!({"source":platform,"songmid":key,"mode":key})),
    }
}

#[async_trait]
impl PlatformPlugin for PlaybackPlatform {
    async fn track(
        &self,
        _ctx: &PluginContext,
        platform: &str,
        request: TrackRequest,
    ) -> PluginResult<Track> {
        Ok(track(platform, &request.key))
    }

    async fn search_tracks(
        &self,
        _ctx: &PluginContext,
        platform: &str,
        request: SearchRequest,
    ) -> PluginResult<Page<Track>> {
        let key = request
            .query
            .split_whitespace()
            .find_map(|word| word.strip_prefix("H4-"));
        Ok(Page {
            items: key
                .filter(|_| request.page == 1)
                .map(|key| vec![track(platform, key)])
                .unwrap_or_default(),
            total: Some(u64::from(key.is_some())),
            has_more: false,
        })
    }

    async fn lyric(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        _request: TrackMediaRequest,
    ) -> PluginResult<Lyrics> {
        Err(PluginError::new(
            ErrorCode::NotFound,
            "平台没有歌词，测试音源回落",
        ))
    }

    async fn pic(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        _request: TrackMediaRequest,
    ) -> PluginResult<PicResponse> {
        Err(PluginError::new(
            ErrorCode::NotFound,
            "平台没有封面，测试音源回落",
        ))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    run_platform(env!("CARGO_PKG_VERSION"), PlaybackPlatform).await
}
