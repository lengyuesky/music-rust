//! 音源调用接缝。生产每次从 Supervisor 获取当前启动的客户端，不跨重启复用令牌。

use async_trait::async_trait;
use lxsc_proto::{
    Lyrics, Manifest, PluginKind, TrackMediaRequest,
    source::{LoadInstanceRequest, LoadInstanceResponse, MusicUrlRequest, MusicUrlResponse},
};

use crate::plugins::supervisor::{PluginState, Supervisor};

use super::SourceError;

#[derive(Clone)]
pub(super) struct PluginView {
    pub manifest: Manifest,
    pub enabled: bool,
    pub state: PluginState,
    pub epoch: Option<u64>,
}

#[async_trait]
pub(super) trait Backend: Send + Sync {
    fn plugins(&self) -> Vec<PluginView>;
    fn plugin(&self, id: &str) -> Option<PluginView> {
        self.plugins().into_iter().find(|p| p.manifest.id == id)
    }
    async fn load(
        &self,
        plugin: &str,
        handle: &str,
        input: &LoadInstanceRequest,
    ) -> Result<LoadInstanceResponse, SourceError>;
    async fn unload(&self, plugin: &str, handle: &str) -> Result<(), SourceError>;
    async fn music_url(
        &self,
        plugin: &str,
        handle: &str,
        input: &MusicUrlRequest,
    ) -> Result<MusicUrlResponse, SourceError>;
    async fn lyric(
        &self,
        plugin: &str,
        handle: &str,
        input: &TrackMediaRequest,
    ) -> Result<Lyrics, SourceError>;
    async fn pic(
        &self,
        plugin: &str,
        handle: &str,
        input: &TrackMediaRequest,
    ) -> Result<String, SourceError>;
}

pub(super) struct PluginBackend(pub Supervisor);
#[async_trait]
impl Backend for PluginBackend {
    fn plugins(&self) -> Vec<PluginView> {
        self.0
            .list()
            .into_iter()
            .filter(|p| p.kind == PluginKind::Source)
            .filter_map(|status| {
                Some(PluginView {
                    manifest: self.0.manifest(&status.id)?,
                    enabled: status.enabled,
                    state: status.state,
                    epoch: self.0.generation(&status.id),
                })
            })
            .collect()
    }
    async fn load(
        &self,
        plugin: &str,
        handle: &str,
        input: &LoadInstanceRequest,
    ) -> Result<LoadInstanceResponse, SourceError> {
        self.0
            .source(plugin)
            .map_err(|_| SourceError::unavailable())?
            .load(handle, input)
            .await
            .map_err(SourceError::call)
    }
    async fn unload(&self, plugin: &str, handle: &str) -> Result<(), SourceError> {
        self.0
            .source(plugin)
            .map_err(|_| SourceError::unavailable())?
            .unload(handle)
            .await
            .map_err(SourceError::call)
    }
    async fn music_url(
        &self,
        plugin: &str,
        handle: &str,
        input: &MusicUrlRequest,
    ) -> Result<MusicUrlResponse, SourceError> {
        self.0
            .source(plugin)
            .map_err(|_| SourceError::unavailable())?
            .music_url(handle, input)
            .await
            .map_err(SourceError::call)
    }
    async fn lyric(
        &self,
        plugin: &str,
        handle: &str,
        input: &TrackMediaRequest,
    ) -> Result<Lyrics, SourceError> {
        self.0
            .source(plugin)
            .map_err(|_| SourceError::unavailable())?
            .lyric(handle, input)
            .await
            .map_err(SourceError::call)
    }
    async fn pic(
        &self,
        plugin: &str,
        handle: &str,
        input: &TrackMediaRequest,
    ) -> Result<String, SourceError> {
        Ok(self
            .0
            .source(plugin)
            .map_err(|_| SourceError::unavailable())?
            .pic(handle, input)
            .await
            .map_err(SourceError::call)?
            .url)
    }
}
