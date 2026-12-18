//! 无公网 H5 平台夹具：确定性曲目与歌单分页，覆盖缺页、重复页、总数变化及超限。

use lxsc_plugin_sdk::{PlatformPlugin, PluginContext, PluginResult, async_trait, run_platform};
use lxsc_proto::{ErrorCode, Page, PluginError, Track, TrackArtist, platform::*};
use serde_json::json;

struct LibraryPlatform;

fn track(platform: &str, key: &str) -> Track {
    Track {
        id: None,
        platform: platform.into(),
        key: key.into(),
        name: format!("离线测试歌曲{key}"),
        artists: vec![TrackArtist {
            name: "离线测试歌手".into(),
            id: Some("artist-1".into()),
        }],
        album: None,
        duration_ms: 120_000,
        cover: None,
        qualities: Vec::new(),
        extra: Some(json!({"songmid":key,"私有元数据":"不得交付给网页或服务插件"})),
    }
}

#[async_trait]
impl PlatformPlugin for LibraryPlatform {
    async fn track(
        &self,
        _ctx: &PluginContext,
        platform: &str,
        request: TrackRequest,
    ) -> PluginResult<Track> {
        if !["song-1", "song-2", "song-3", "song-4", "song-5"].contains(&request.key.as_str()) {
            return Err(PluginError::new(ErrorCode::NotFound, "夹具曲目不存在"));
        }
        Ok(track(platform, &request.key))
    }

    async fn search_tracks(
        &self,
        _ctx: &PluginContext,
        platform: &str,
        request: SearchRequest,
    ) -> PluginResult<Page<Track>> {
        Ok(Page {
            items: if request.page == 1 {
                (1..=request.limit.min(5))
                    .map(|key| track(platform, &format!("song-{key}")))
                    .collect()
            } else {
                Vec::new()
            },
            total: Some(5),
            has_more: request.page == 1 && request.limit < 5,
        })
    }

    async fn songlists(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        _request: SonglistsRequest,
    ) -> PluginResult<SonglistsResponse> {
        Ok(Page {
            items: vec![SonglistSummary {
                id: "list-1".into(),
                name: "离线在线歌单".into(),
                cover: None,
                author: None,
                description: None,
                play_count: None,
            }],
            total: Some(1),
            has_more: false,
        })
    }

    async fn songlist(
        &self,
        _ctx: &PluginContext,
        platform: &str,
        request: IdPageRequest,
    ) -> PluginResult<SonglistResponse> {
        let page = request.page;
        let (keys, total, has_more, page_size) = match request.id.as_str() {
            "list-1" => (
                (if page == 1 { vec![1, 2] } else { vec![3] }),
                Some(3),
                page == 1,
                2,
            ),
            "list-2" => (vec![4, 5], Some(2), false, 0),
            "duplicates" => (
                (if page == 1 { vec![1, 2] } else { vec![2, 3] }),
                Some(4),
                page == 1,
                2,
            ),
            "repeat" => (vec![1, 2], Some(4), true, 2),
            "changed" => (
                (if page == 1 { vec![1, 2] } else { vec![3] }),
                Some(if page == 1 { 3 } else { 4 }),
                page == 1,
                2,
            ),
            "incomplete" => (vec![1], Some(3), false, 1),
            "empty-page" => (
                (if page == 1 { vec![1] } else { Vec::new() }),
                Some(2),
                true,
                1,
            ),
            "empty" => (Vec::new(), Some(0), false, 0),
            "over-limit" => (
                ((page - 1) * 500 + 1..=page * 500).collect(),
                Some(2500),
                page < 5,
                500,
            ),
            _ => return Err(PluginError::new(ErrorCode::NotFound, "夹具歌单不存在")),
        };
        Ok(SonglistResponse {
            page: Page {
                items: keys
                    .into_iter()
                    .map(|key| track(platform, &format!("song-{key}")))
                    .collect(),
                total,
                has_more,
            },
            info: SonglistInfo {
                name: "离线在线歌单".into(),
                cover: None,
                author: None,
                description: None,
            },
            page_size,
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    run_platform(env!("CARGO_PKG_VERSION"), LibraryPlatform).await
}
