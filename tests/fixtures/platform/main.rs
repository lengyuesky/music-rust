use lxsc_plugin_sdk::{PlatformPlugin, PluginContext, PluginResult, async_trait, run_platform};
use lxsc_proto::{
    ErrorCode, Page, PluginError, Quality, Track, TrackArtist,
    platform::{SearchRequest, TrackRequest},
};
use serde_json::json;

struct DemoPlatform;

fn demo_track(name: String) -> Track {
    Track {
        id: None,
        platform: "fx".into(),
        key: "sample".into(),
        name,
        artists: vec![TrackArtist {
            name: "示例歌手".into(),
            id: None,
        }],
        album: None,
        duration_ms: 30_000,
        cover: None,
        qualities: vec![Quality::K320],
        extra: Some(json!({"source": "fx", "songmid": "sample"})),
    }
}

#[async_trait]
impl PlatformPlugin for DemoPlatform {
    async fn search_tracks(
        &self,
        _ctx: &PluginContext,
        platform: &str,
        request: SearchRequest,
    ) -> PluginResult<Page<Track>> {
        if platform != "fx" {
            return Err(PluginError::new(ErrorCode::NotFound, "未知示例平台"));
        }
        Ok(Page {
            items: if request.page == 1 && request.limit > 0 {
                vec![demo_track(request.query)]
            } else {
                vec![]
            },
            total: Some(1),
            has_more: false,
        })
    }

    async fn track(
        &self,
        _ctx: &PluginContext,
        platform: &str,
        request: TrackRequest,
    ) -> PluginResult<Track> {
        if platform == "fx" && request.key == "sample" {
            Ok(demo_track("示例曲目".into()))
        } else {
            Err(PluginError::new(ErrorCode::NotFound, "找不到示例曲目"))
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    run_platform(env!("CARGO_PKG_VERSION"), DemoPlatform).await
}
