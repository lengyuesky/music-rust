//! 飞牛真实宿主测试专用的本地平台，不访问任何外部站点。

use std::{collections::HashMap, sync::Mutex};

use lxsc_plugin_sdk::{
    PlatformPlugin, PluginContext, PluginResult, SourcePlugin, async_trait, run_platform,
    run_source,
};
use lxsc_proto::{
    AlbumRef, ArtistRef, ErrorCode, Lyrics, Page, PluginError, Quality, Track, TrackAlbum,
    TrackArtist, TrackMediaRequest,
    platform::*,
    source::{
        InstanceCapability, LoadInstanceRequest, LoadInstanceResponse, MusicUrlRequest,
        MusicUrlResponse, SourceAction,
    },
};
use serde_json::json;

struct Platform;

fn artist(platform: &str) -> ArtistRef {
    ArtistRef {
        platform: platform.into(),
        id: Some("artist-1".into()),
        name: "离线测试歌手".into(),
        avatar: None,
        album_count: Some(1),
    }
}

fn album(platform: &str) -> AlbumRef {
    AlbumRef {
        platform: platform.into(),
        id: Some("album-1".into()),
        name: "离线测试专辑".into(),
        artist: "离线测试歌手".into(),
        artist_id: Some("artist-1".into()),
        cover: None,
        publish_time: None,
        track_count: Some(2),
    }
}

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
        album: Some(TrackAlbum {
            id: Some("album-1".into()),
            name: "离线测试专辑".into(),
        }),
        duration_ms: 120_000,
        cover: None,
        qualities: vec![Quality::K320],
        extra: Some(json!({"私有元数据":"不得交给飞牛客户端"})),
    }
}

#[async_trait]
impl PlatformPlugin for Platform {
    async fn track(
        &self,
        _: &PluginContext,
        platform: &str,
        request: TrackRequest,
    ) -> PluginResult<Track> {
        Ok(track(platform, &request.key))
    }
    async fn search_tracks(
        &self,
        _: &PluginContext,
        platform: &str,
        request: SearchRequest,
    ) -> PluginResult<Page<Track>> {
        Ok(Page {
            items: if request.page == 1 {
                vec![track(platform, "song-1"), track(platform, "song-2")]
            } else {
                vec![]
            },
            total: Some(2),
            has_more: false,
        })
    }
    async fn search_artists(
        &self,
        _: &PluginContext,
        platform: &str,
        _: SearchRequest,
    ) -> PluginResult<Page<ArtistRef>> {
        Ok(Page {
            items: vec![artist(platform)],
            total: Some(1),
            has_more: false,
        })
    }
    async fn search_albums(
        &self,
        _: &PluginContext,
        platform: &str,
        _: SearchRequest,
    ) -> PluginResult<Page<AlbumRef>> {
        Ok(Page {
            items: vec![album(platform)],
            total: Some(1),
            has_more: false,
        })
    }
    async fn artist(
        &self,
        _: &PluginContext,
        _: &str,
        request: ArtistRequest,
    ) -> PluginResult<ArtistResponse> {
        Ok(ArtistResponse {
            artist: request.artist,
            description: Some("离线歌手简介".into()),
            track_count: Some(2),
        })
    }
    async fn artist_albums(
        &self,
        _: &PluginContext,
        platform: &str,
        _: ArtistAlbumsRequest,
    ) -> PluginResult<Page<AlbumRef>> {
        Ok(Page {
            items: vec![album(platform)],
            total: Some(1),
            has_more: false,
        })
    }
    async fn album(
        &self,
        _: &PluginContext,
        platform: &str,
        request: AlbumRequest,
    ) -> PluginResult<AlbumResponse> {
        Ok(AlbumResponse {
            album: request.album,
            items: vec![track(platform, "song-1"), track(platform, "song-2")],
        })
    }
    async fn lyric(
        &self,
        _: &PluginContext,
        _: &str,
        _: TrackMediaRequest,
    ) -> PluginResult<Lyrics> {
        Ok(Lyrics {
            lyric: "[00:01.000]离线测试歌词".into(),
            tlyric: None,
            rlyric: None,
            lxlyric: None,
        })
    }
}

#[derive(Default)]
struct LocalSource(Mutex<HashMap<String, String>>);

#[async_trait]
impl SourcePlugin for LocalSource {
    async fn load(
        &self,
        _: &PluginContext,
        handle: &str,
        request: LoadInstanceRequest,
    ) -> PluginResult<LoadInstanceResponse> {
        let url = request
            .fields
            .get("url")
            .and_then(|value| value.as_str())
            .ok_or_else(|| PluginError::new(ErrorCode::LoadFailed, "测试音源缺少本地 URL"))?;
        self.0.lock().unwrap().insert(handle.into(), url.into());
        Ok(LoadInstanceResponse {
            meta: Default::default(),
            capabilities: vec![InstanceCapability {
                platform: "fa".into(),
                actions: vec![SourceAction::MusicUrl],
                qualities: vec![Quality::K320],
            }],
        })
    }
    async fn unload(&self, _: &PluginContext, handle: &str) -> PluginResult<()> {
        self.0.lock().unwrap().remove(handle);
        Ok(())
    }
    async fn music_url(
        &self,
        _: &PluginContext,
        handle: &str,
        _: MusicUrlRequest,
    ) -> PluginResult<MusicUrlResponse> {
        let url =
            self.0.lock().unwrap().get(handle).cloned().ok_or_else(|| {
                PluginError::new(ErrorCode::InstanceNotLoaded, "测试音源尚未装载")
            })?;
        Ok(MusicUrlResponse {
            url,
            quality: Some(Quality::K320),
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    if std::env::var("LXSC_PLUGIN_ID")?.as_str() == "fnmusic-test-source" {
        run_source(env!("CARGO_PKG_VERSION"), LocalSource::default()).await
    } else {
        run_platform(env!("CARGO_PKG_VERSION"), Platform).await
    }
}
