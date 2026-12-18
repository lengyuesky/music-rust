//! 真实独立进程平台夹具：声明完整/最小能力的平台，并提供可配置的失败、延迟、空榜和重复分页。

use std::{collections::BTreeMap, sync::Mutex, time::Duration};

use lxsc_plugin_sdk::{PlatformPlugin, PluginContext, PluginResult, async_trait, run_platform};
use lxsc_proto::{
    AlbumRef, ArtistRef, ErrorCode, Lyrics, Page, PicResponse, PluginError, Track, TrackAlbum,
    TrackArtist, TrackMediaRequest, platform::*,
};
use serde_json::json;

#[derive(Default)]
struct ControlledPlatform {
    calls: Mutex<BTreeMap<String, u64>>,
}

fn artist(platform: &str) -> ArtistRef {
    ArtistRef {
        platform: platform.into(),
        id: Some("artist-1".into()),
        name: "测试歌手".into(),
        avatar: Some("https://cdn.example/artist.jpg".into()),
        album_count: Some(1),
    }
}
fn album(platform: &str) -> AlbumRef {
    AlbumRef {
        platform: platform.into(),
        id: Some("album-1".into()),
        name: "测试专辑".into(),
        artist: "测试歌手".into(),
        artist_id: Some("artist-1".into()),
        cover: Some("https://cdn.example/album.jpg".into()),
        publish_time: Some(1_600_000_000_000),
        track_count: Some(2),
    }
}
fn track(ctx: &PluginContext, platform: &str, key: &str) -> Track {
    Track {
        id: None,
        platform: platform.into(),
        key: key.into(),
        name: if key == "song-1" {
            "测试歌曲".into()
        } else {
            format!("测试歌曲{key}")
        },
        artists: vec![TrackArtist {
            name: "测试歌手".into(),
            id: Some("artist-1".into()),
        }],
        album: Some(TrackAlbum {
            name: "测试专辑".into(),
            id: Some("album-1".into()),
        }),
        duration_ms: 120_000,
        cover: None,
        qualities: Vec::new(),
        extra: Some(
            if ctx
                .settings()
                .get("nullExtra")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                serde_json::Value::Null
            } else {
                json!({"source":platform,"songmid":key,"opaque":{"preserved":[1,"中文",null]}})
            },
        ),
    }
}

impl ControlledPlatform {
    async fn before(
        &self,
        ctx: &PluginContext,
        platform: &str,
        operation: &str,
        counter: bool,
    ) -> PluginResult<()> {
        *self
            .calls
            .lock()
            .unwrap()
            .entry(format!("{platform}/{operation}"))
            .or_default() += 1;
        let settings = ctx.settings();
        let delay = settings
            .get(&format!("{platform}DelayMs"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let failure = settings
            .get("failureMode")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("fc")
            .to_owned();
        let code = settings
            .get("errorCode")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("upstream")
            .to_owned();
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        if !counter && (failure == "all" || (failure == "fc" && platform == "fc")) {
            let mut error = PluginError::new(ErrorCode::from(code), "夹具模拟平台失败");
            if error.code == ErrorCode::RateLimited {
                error.retry_after_ms = Some(1000);
            }
            return Err(error);
        }
        Ok(())
    }
}

#[async_trait]
impl PlatformPlugin for ControlledPlatform {
    async fn search_tracks(
        &self,
        ctx: &PluginContext,
        platform: &str,
        request: SearchRequest,
    ) -> PluginResult<Page<Track>> {
        self.before(ctx, platform, "search/tracks", false).await?;
        let mut items = if request.page == 1 {
            vec![
                track(ctx, platform, "song-1"),
                track(ctx, platform, "song-2"),
            ]
        } else {
            Vec::new()
        };
        if request.query.contains("错版本") {
            items[0].name = "测试歌曲 (伴奏)".into();
        }
        items.truncate(request.limit as usize);
        Ok(Page {
            items,
            total: Some(2),
            has_more: request.page == 1 && request.limit < 2,
        })
    }

    async fn track(
        &self,
        ctx: &PluginContext,
        platform: &str,
        request: TrackRequest,
    ) -> PluginResult<Track> {
        self.before(ctx, platform, "track", false).await?;
        if !["song-1", "song-2", "song-3", "song-4", "song-5"].contains(&request.key.as_str()) {
            return Err(PluginError::new(ErrorCode::NotFound, "夹具没有这首曲目"));
        }
        Ok(track(ctx, platform, &request.key))
    }

    async fn search_artists(
        &self,
        ctx: &PluginContext,
        platform: &str,
        request: SearchRequest,
    ) -> PluginResult<Page<ArtistRef>> {
        self.before(ctx, platform, "search/artists", false).await?;
        Ok(Page {
            items: if request.page == 1 && request.limit > 0 {
                vec![artist(platform)]
            } else {
                Vec::new()
            },
            total: Some(1),
            has_more: false,
        })
    }

    async fn search_albums(
        &self,
        ctx: &PluginContext,
        platform: &str,
        request: SearchRequest,
    ) -> PluginResult<Page<AlbumRef>> {
        self.before(ctx, platform, "search/albums", false).await?;
        Ok(Page {
            items: if request.page == 1 && request.limit > 0 {
                vec![album(platform)]
            } else {
                Vec::new()
            },
            total: Some(1),
            has_more: false,
        })
    }

    async fn boards(
        &self,
        ctx: &PluginContext,
        platform: &str,
        _request: BoardsRequest,
    ) -> PluginResult<BoardsResponse> {
        self.before(ctx, platform, "boards", false).await?;
        Ok(BoardsResponse {
            items: vec![
                BoardRef {
                    id: "top-a-b".into(),
                    name: "分页榜单".into(),
                },
                BoardRef {
                    id: "once".into(),
                    name: "一次给全榜单".into(),
                },
                BoardRef {
                    id: "empty".into(),
                    name: "暂时空榜".into(),
                },
            ],
        })
    }

    async fn board_tracks(
        &self,
        ctx: &PluginContext,
        platform: &str,
        request: IdPageRequest,
    ) -> PluginResult<BoardTracksResponse> {
        self.before(ctx, platform, "board/tracks", false).await?;
        let empty = ctx
            .settings()
            .get("emptyBoards")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if request.id == "empty" || empty {
            return Ok(BoardTracksResponse {
                page: Page {
                    items: Vec::new(),
                    total: Some(0),
                    has_more: false,
                },
                page_size: 0,
            });
        }
        if request.id == "once" {
            return Ok(BoardTracksResponse {
                page: Page {
                    items: (1..=3)
                        .map(|key| track(ctx, platform, &format!("song-{key}")))
                        .collect(),
                    total: Some(3),
                    has_more: false,
                },
                page_size: 0,
            });
        }
        if request.id != "top-a-b" {
            return Err(PluginError::new(ErrorCode::NotFound, "夹具没有此榜单"));
        }
        let repeated = ctx
            .settings()
            .get("repeatBoardPage")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let first = if repeated {
            1
        } else {
            (request.page - 1) * 2 + 1
        };
        Ok(BoardTracksResponse {
            page: Page {
                items: (first..=5.min(first + 1))
                    .map(|key| track(ctx, platform, &format!("song-{key}")))
                    .collect(),
                total: Some(5),
                has_more: request.page * 2 < 5,
            },
            page_size: 2,
        })
    }

    async fn songlists(
        &self,
        ctx: &PluginContext,
        platform: &str,
        request: SonglistsRequest,
    ) -> PluginResult<SonglistsResponse> {
        self.before(ctx, platform, "songlists", false).await?;
        Ok(Page {
            items: if request.page == 1 {
                vec![SonglistSummary {
                    id: "list-1".into(),
                    name: "测试在线歌单".into(),
                    cover: Some("https://cdn.example/list.jpg".into()),
                    author: Some("测试作者".into()),
                    description: Some("用于隔离测试".into()),
                    play_count: Some(10),
                }]
            } else {
                Vec::new()
            },
            total: Some(1),
            has_more: false,
        })
    }

    async fn songlist(
        &self,
        ctx: &PluginContext,
        platform: &str,
        request: IdPageRequest,
    ) -> PluginResult<SonglistResponse> {
        self.before(ctx, platform, "songlist", false).await?;
        if request.id != "list-1" {
            return Err(PluginError::new(ErrorCode::NotFound, "夹具没有此在线歌单"));
        }
        let first = (request.page - 1) * 2 + 1;
        Ok(SonglistResponse {
            page: Page {
                items: (first..=3.min(first + 1))
                    .map(|key| track(ctx, platform, &format!("song-{key}")))
                    .collect(),
                total: Some(3),
                has_more: request.page * 2 < 3,
            },
            info: SonglistInfo {
                name: "测试在线歌单".into(),
                cover: Some("https://cdn.example/list.jpg".into()),
                author: Some("测试作者".into()),
                description: None,
            },
            page_size: 2,
        })
    }

    async fn artist(
        &self,
        ctx: &PluginContext,
        platform: &str,
        request: ArtistRequest,
    ) -> PluginResult<ArtistResponse> {
        let counter = request.artist.name == "调用计数";
        self.before(ctx, platform, "artist", counter).await?;
        Ok(ArtistResponse {
            artist: if counter {
                request.artist
            } else {
                artist(platform)
            },
            description: Some(if counter {
                serde_json::to_string(&*self.calls.lock().unwrap()).unwrap()
            } else {
                "测试歌手介绍".into()
            }),
            track_count: Some(2),
        })
    }

    async fn artist_albums(
        &self,
        ctx: &PluginContext,
        platform: &str,
        request: ArtistAlbumsRequest,
    ) -> PluginResult<Page<AlbumRef>> {
        self.before(ctx, platform, "artist/albums", false).await?;
        if request.limit != 50 {
            return Err(PluginError::new(
                ErrorCode::BadRequest,
                "宿主必须每页五十张专辑",
            ));
        }
        Ok(Page {
            items: if request.page == 1 {
                vec![album(platform)]
            } else {
                Vec::new()
            },
            total: Some(1),
            has_more: false,
        })
    }

    async fn album(
        &self,
        ctx: &PluginContext,
        platform: &str,
        _request: AlbumRequest,
    ) -> PluginResult<AlbumResponse> {
        self.before(ctx, platform, "album", false).await?;
        Ok(AlbumResponse {
            album: album(platform),
            items: vec![
                track(ctx, platform, "song-1"),
                track(ctx, platform, "song-2"),
            ],
        })
    }

    async fn lyric(
        &self,
        ctx: &PluginContext,
        platform: &str,
        request: TrackMediaRequest,
    ) -> PluginResult<Lyrics> {
        self.before(ctx, platform, "lyric", false).await?;
        if request.track.id.as_deref() != Some(request.track.host_id().as_str())
            || request.track.extra.is_none()
        {
            return Err(PluginError::new(
                ErrorCode::BadRequest,
                "宿主必须原样回传标识与附带数据",
            ));
        }
        Ok(Lyrics {
            lyric: "[00:01.00]测试歌词".into(),
            tlyric: Some("[00:01.00]翻译".into()),
            rlyric: None,
            lxlyric: None,
        })
    }

    async fn pic(
        &self,
        ctx: &PluginContext,
        platform: &str,
        request: TrackMediaRequest,
    ) -> PluginResult<PicResponse> {
        self.before(ctx, platform, "pic", false).await?;
        if request.track.id.is_none() || request.track.extra.is_none() {
            return Err(PluginError::new(ErrorCode::BadRequest, "缺少附带数据"));
        }
        Ok(PicResponse {
            url: ctx
                .settings()
                .get("picURL")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("https://cdn.example/track.jpg")
                .to_owned(),
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    run_platform(env!("CARGO_PKG_VERSION"), ControlledPlatform::default()).await
}
