//! 曲库的窄设置视图由 H1 的同一份强类型快照投影，不再直接读取数据库或重复校验。

use std::collections::BTreeMap;

use async_trait::async_trait;
use lxsc_proto::PlatformSpec;

use crate::settings::{SettingsService, SettingsValues};

use super::CatalogResult;

pub(crate) const DEFAULT_PLATFORMS: [&str; 5] = ["wy", "tx", "kw", "kg", "mg"];

#[derive(Debug, Clone)]
pub(crate) struct CatalogSettingsValues {
    pub(crate) search_sources: Vec<String>,
    pub(crate) search_sources_configured: bool,
    pub(crate) search_limit: u32,
    pub(crate) search_cache_ttl: u64,
    pub(crate) show_boards: bool,
    pub(crate) board_sources: Vec<String>,
    pub(crate) board_sources_configured: bool,
    pub(crate) board_selections: BTreeMap<String, Vec<String>>,
    pub(crate) custom_lyrics_url: String,
    pub(crate) custom_cover_url: String,
    pub(crate) network_allow_private: bool,
}

impl From<&SettingsValues> for CatalogSettingsValues {
    fn from(values: &SettingsValues) -> Self {
        Self {
            search_sources: values.search_sources.clone(),
            search_sources_configured: values.is_configured("searchSources"),
            search_limit: values.search_limit,
            search_cache_ttl: values.search_cache_ttl,
            show_boards: values.show_boards,
            board_sources: values.board_sources.clone(),
            board_sources_configured: values.is_configured("boardSources"),
            board_selections: values.board_selections.clone(),
            custom_lyrics_url: values.custom_lyrics_url.clone(),
            custom_cover_url: values.custom_cover_url.clone(),
            network_allow_private: values.network_allow_private,
        }
    }
}

#[cfg(test)]
impl Default for CatalogSettingsValues {
    fn default() -> Self {
        Self::from(&SettingsValues::default())
    }
}

#[async_trait]
pub(crate) trait CatalogSettings: Send + Sync {
    async fn snapshot(&self) -> CatalogResult<CatalogSettingsValues>;
}

#[async_trait]
impl CatalogSettings for SettingsService {
    async fn snapshot(&self) -> CatalogResult<CatalogSettingsValues> {
        let values = SettingsService::snapshot(self);
        Ok(CatalogSettingsValues::from(values.as_ref()))
    }
}

pub(crate) fn selected_platforms(
    selected: &[String],
    configured: bool,
    ready: &[PlatformSpec],
) -> Vec<String> {
    let mut order = selected
        .iter()
        .filter(|id| ready.iter().any(|platform| &platform.id == *id))
        .cloned()
        .collect::<Vec<_>>();
    if !configured {
        for platform in ready {
            if !order.contains(&platform.id) {
                order.push(platform.id.clone());
            }
        }
    }
    order
}

impl CatalogSettingsValues {
    pub(crate) fn search_platforms(&self, ready: &[PlatformSpec]) -> Vec<String> {
        selected_platforms(&self.search_sources, self.search_sources_configured, ready)
    }

    pub(crate) fn board_platforms(&self, ready: &[PlatformSpec]) -> Vec<String> {
        if !self.show_boards {
            return Vec::new();
        }
        selected_platforms(&self.board_sources, self.board_sources_configured, ready)
    }

    pub(crate) fn board_visible(&self, platform: &str, id: &str) -> bool {
        self.board_selections
            .get(platform)
            .is_none_or(|ids| ids.iter().any(|value| value == id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppState, settings::MAX_CACHE_TTL_SECONDS};
    use serde_json::json;

    #[tokio::test]
    async fn 设置默认值校验与显式平台子集() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_test(dir.path()).await;
        let defaults = CatalogSettings::snapshot(&state.settings).await.unwrap();
        assert_eq!(defaults.search_limit, 20);
        assert_eq!(defaults.search_cache_ttl, 600);
        assert_eq!(defaults.custom_lyrics_url, "https://api.lrc.cx/lyrics");
        let ready = ["fa", "wy", "fb"].map(|id| PlatformSpec {
            id: id.into(),
            name: id.into(),
            capabilities: Vec::new(),
        });
        assert_eq!(defaults.search_platforms(&ready), vec!["wy", "fa", "fb"]);
        assert!(
            state
                .settings
                .update(json!({"searchLimit": 0}).as_object().unwrap().clone())
                .await
                .is_err()
        );
        // 模拟已保存的合法平台子集；加载阶段不要求插件已经完成握手。
        state
            .db
            .set_setting("searchSources", "[\"fb\",\"fa\"]")
            .await
            .unwrap();
        state
            .db
            .set_setting("searchCacheTTL", &MAX_CACHE_TTL_SECONDS.to_string())
            .await
            .unwrap();
        state
            .db
            .set_setting("boardSelections", "{\"fa\":[]}")
            .await
            .unwrap();
        state
            .db
            .set_setting("customLyricsURL", "\"\"")
            .await
            .unwrap();
        state.settings.shutdown().await;
        drop(state);
        let state = AppState::for_test(dir.path()).await;
        let values = CatalogSettings::snapshot(&state.settings).await.unwrap();
        assert_eq!(values.search_platforms(&ready), vec!["fb", "fa"]);
        assert_eq!(values.search_limit, 20);
        assert_eq!(values.search_cache_ttl, MAX_CACHE_TTL_SECONDS);
        assert!(!values.board_visible("fa", "a"));
        assert!(values.board_visible("fb", "a"));
        assert!(values.custom_lyrics_url.is_empty());
        state
            .settings
            .update(json!({"searchSources": []}).as_object().unwrap().clone())
            .await
            .unwrap();
        assert!(
            CatalogSettings::snapshot(&state.settings)
                .await
                .unwrap()
                .search_platforms(&ready)
                .is_empty()
        );
    }
}
