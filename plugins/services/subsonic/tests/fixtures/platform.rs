//! 仅供端到端测试安装的平台/音源进程，所有资料在本地生成。

use std::{collections::HashMap, sync::Mutex};

use lxsc_plugin_sdk::{
    PlatformPlugin, PluginContext, PluginResult, SourcePlugin, async_trait, run_platform,
    run_source,
};
use lxsc_proto::{
    AlbumRef, ArtistRef, Empty, ErrorCode, Items, Lyrics, Page, PluginError, Quality, Track,
    TrackAlbum, TrackArtist, TrackMediaRequest,
    platform::*,
    source::{
        InstanceCapability, InstanceMeta, LoadInstanceRequest, LoadInstanceResponse,
        MusicUrlRequest, MusicUrlResponse, SourceAction,
    },
};
use serde_json::json;

struct TestPlatform;

fn artist() -> ArtistRef {
    ArtistRef {
        platform: "sx".into(),
        id: Some("artist".into()),
        name: "本地测试歌手".into(),
        avatar: None,
        album_count: Some(1),
    }
}
fn album() -> AlbumRef {
    AlbumRef {
        platform: "sx".into(),
        id: Some("album".into()),
        name: "本地测试专辑".into(),
        artist: "本地测试歌手".into(),
        artist_id: Some("artist".into()),
        cover: None,
        publish_time: None,
        track_count: Some(1),
    }
}
fn track() -> Track {
    Track {
        id: None,
        platform: "sx".into(),
        key: "sample".into(),
        name: "本地测试歌曲".into(),
        artists: vec![TrackArtist {
            name: "本地测试歌手".into(),
            id: Some("artist".into()),
        }],
        album: Some(TrackAlbum {
            name: "本地测试专辑".into(),
            id: Some("album".into()),
        }),
        duration_ms: 12_345,
        cover: None,
        qualities: vec![Quality::K320],
        extra: Some(json!({"source":"sx","songmid":"sample"})),
    }
}
fn second_track() -> Track {
    let mut track = track();
    track.key = "second".into();
    track.name = "本地测试第二首".into();
    track.extra = Some(json!({"source":"sx","songmid":"second"}));
    track
}

fn page<T>(request: &SearchRequest, item: T) -> Page<T> {
    Page {
        items: if request.page == 1 && request.limit > 0 {
            vec![item]
        } else {
            Vec::new()
        },
        total: Some(1),
        has_more: false,
    }
}

#[async_trait]
impl PlatformPlugin for TestPlatform {
    async fn search_tracks(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        request: SearchRequest,
    ) -> PluginResult<Page<Track>> {
        Ok(page(&request, track()))
    }
    async fn search_artists(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        request: SearchRequest,
    ) -> PluginResult<Page<ArtistRef>> {
        Ok(page(&request, artist()))
    }
    async fn search_albums(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        request: SearchRequest,
    ) -> PluginResult<Page<AlbumRef>> {
        Ok(page(&request, album()))
    }
    async fn track(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        request: TrackRequest,
    ) -> PluginResult<Track> {
        match request.key.as_str() {
            "sample" => Ok(track()),
            "second" => Ok(second_track()),
            _ => Err(PluginError::new(ErrorCode::NotFound, "本地测试曲目不存在")),
        }
    }
    async fn boards(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        _request: Empty,
    ) -> PluginResult<BoardsResponse> {
        Ok(Items {
            items: vec![BoardRef {
                id: "hot".into(),
                name: "本地测试热榜".into(),
            }],
        })
    }
    async fn board_tracks(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        request: IdPageRequest,
    ) -> PluginResult<BoardTracksResponse> {
        if request.id != "hot" {
            return Err(PluginError::new(ErrorCode::NotFound, "本地榜单不存在"));
        }
        Ok(BoardTracksResponse {
            page: Page {
                items: match request.page {
                    1 => vec![track()],
                    2 => vec![second_track()],
                    _ => Vec::new(),
                },
                total: Some(2),
                has_more: request.page < 2,
            },
            page_size: 1,
        })
    }
    async fn lyric(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        _request: TrackMediaRequest,
    ) -> PluginResult<Lyrics> {
        Ok(Lyrics {
            lyric: "[offset:-250]\n[ti:本地歌词]\n[00:01.50][00:03.200]本地同步行\n[00:04.001]本地第二行".into(),
            tlyric: Some("[00:01.50]本地翻译行".into()),
            rlyric: None,
            lxlyric: None,
        })
    }
    async fn artist(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        request: ArtistRequest,
    ) -> PluginResult<ArtistResponse> {
        Ok(ArtistResponse {
            artist: request.artist,
            description: Some("本地测试歌手简介".into()),
            track_count: Some(1),
        })
    }
    async fn artist_albums(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        request: ArtistAlbumsRequest,
    ) -> PluginResult<Page<AlbumRef>> {
        Ok(Page {
            items: if request.page == 1 {
                vec![album()]
            } else {
                Vec::new()
            },
            total: Some(1),
            has_more: false,
        })
    }
    async fn album(
        &self,
        _ctx: &PluginContext,
        _platform: &str,
        request: AlbumRequest,
    ) -> PluginResult<AlbumResponse> {
        Ok(AlbumResponse {
            album: request.album,
            items: vec![track()],
        })
    }
}

/// 与平台入口共用测试可执行文件，音源只签发测试指定的本地 URL，不下载任何资源。
#[derive(Default)]
struct TestSource(Mutex<HashMap<String, url::Url>>);

impl TestSource {
    fn address(&self, handle: &str) -> PluginResult<url::Url> {
        self.0
            .lock()
            .unwrap()
            .get(handle)
            .cloned()
            .ok_or_else(|| PluginError::new(ErrorCode::InstanceNotLoaded, "本地测试音源未装载"))
    }
}

#[async_trait]
impl SourcePlugin for TestSource {
    async fn load(
        &self,
        _ctx: &PluginContext,
        handle: &str,
        request: LoadInstanceRequest,
    ) -> PluginResult<LoadInstanceResponse> {
        let url = request
            .fields
            .get("url")
            .and_then(|value| value.as_str())
            .and_then(|value| url::Url::parse(value).ok())
            .filter(|url| url.scheme() == "http" && url.host_str() == Some("127.0.0.1"))
            .ok_or_else(|| {
                PluginError::new(ErrorCode::LoadFailed, "测试音源只接受本地 HTTP 地址")
            })?;
        self.0.lock().unwrap().insert(handle.into(), url);
        Ok(LoadInstanceResponse {
            meta: InstanceMeta {
                name: Some("Subsonic 离线音源".into()),
                ..InstanceMeta::default()
            },
            capabilities: vec![InstanceCapability {
                platform: "sx".into(),
                actions: vec![SourceAction::MusicUrl],
                qualities: vec![Quality::K320],
            }],
        })
    }

    async fn unload(&self, _ctx: &PluginContext, handle: &str) -> PluginResult<()> {
        self.0.lock().unwrap().remove(handle);
        Ok(())
    }

    async fn music_url(
        &self,
        _ctx: &PluginContext,
        handle: &str,
        request: MusicUrlRequest,
    ) -> PluginResult<MusicUrlResponse> {
        if request.track.platform != "sx"
            || !matches!(request.track.key.as_str(), "sample" | "second")
        {
            return Err(PluginError::new(ErrorCode::NotFound, "本地音频不存在"));
        }
        if request.quality != Quality::K320 {
            return Err(PluginError::new(
                ErrorCode::NoQuality,
                "本地音源只提供 320k 档位",
            ));
        }
        Ok(MusicUrlResponse {
            url: self.address(handle)?.into(),
            quality: Some(Quality::K320),
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    match std::env::var("LXSC_PLUGIN_ID")?.as_str() {
        "subsonic-test-platform" => run_platform(env!("CARGO_PKG_VERSION"), TestPlatform).await,
        "subsonic-test-source" => {
            run_source(env!("CARGO_PKG_VERSION"), TestSource::default()).await
        }
        _ => anyhow::bail!("Subsonic 夹具只接受测试平台和测试音源标识"),
    }
}
