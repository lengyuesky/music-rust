//! 复用协议索引结构，补充安全 URL 校验、安装状态与 SemVer 更新标记。

use std::collections::{HashMap, HashSet};

use lxsc_proto::{IndexVersion, PROTOCOL_VERSION, PluginIndex, PluginKind};
use reqwest::Url;
use semver::Version;
use serde::Serialize;

use super::{StoreError, StoreResult};
use crate::db::PluginRecord;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IndexView {
    pub(crate) index: u32,
    pub(crate) url: String,
    pub(crate) plugins: Vec<IndexPluginView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IndexPluginView {
    id: String,
    kind: PluginKind,
    name: String,
    description: String,
    versions: Vec<IndexVersionView>,
    installed: bool,
    installed_version: Option<String>,
    installed_kind: Option<PluginKind>,
    latest_compatible_version: Option<String>,
    update_available: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexVersionView {
    #[serde(flatten)]
    version: IndexVersion,
    compatible: bool,
    update_available: bool,
}

pub(super) fn parse(bytes: &[u8]) -> StoreResult<PluginIndex> {
    let index: PluginIndex = serde_json::from_slice(bytes)
        .map_err(|_| StoreError::Invalid("插件索引不是有效的 JSON".into()))?;
    index
        .validate()
        .map_err(|error| StoreError::Invalid(error.to_string()))?;
    for plugin in &index.plugins {
        let mut versions = HashSet::new();
        for version in &plugin.versions {
            url(&version.url)?;
            if !versions.insert((&version.version, version.protocol)) {
                return Err(StoreError::Invalid("索引中的版本与协议组合重复".into()));
            }
        }
    }
    Ok(index)
}

pub(super) fn url(value: &str) -> StoreResult<Url> {
    let url = Url::parse(value).map_err(|_| StoreError::Invalid("下载 URL 格式无效".into()))?;
    if value.len() > 4096
        || !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(StoreError::Invalid(
            "下载 URL 仅支持无凭据、无片段的 HTTP/HTTPS 地址".into(),
        ));
    }
    Ok(url)
}

pub(super) fn apply_mirror(target: Url, prefix: Option<&str>) -> StoreResult<Url> {
    let Some(prefix) = prefix else {
        return Ok(target);
    };
    let is_github = target.host_str().is_some_and(|host| {
        host == "github.com"
            || host.ends_with(".github.com")
            || host.ends_with(".githubusercontent.com")
    });
    if !is_github || target.as_str().starts_with(prefix) {
        return Ok(target);
    }
    url(&format!("{prefix}{target}"))
}

pub(super) fn newer(candidate: &str, installed: &str) -> bool {
    Version::parse(candidate)
        .ok()
        .zip(Version::parse(installed).ok())
        .is_some_and(|(candidate, installed)| candidate.cmp_precedence(&installed).is_gt())
}

pub(super) fn view(index: PluginIndex, url: String, installed: &[PluginRecord]) -> IndexView {
    let installed: HashMap<_, _> = installed
        .iter()
        .map(|record| (record.id.as_str(), record))
        .collect();
    let plugins = index
        .plugins
        .into_iter()
        .map(|plugin| {
            let current = installed.get(plugin.id.as_str());
            let latest = plugin
                .versions
                .iter()
                .filter(|version| version.protocol == PROTOCOL_VERSION)
                .max_by(|left, right| {
                    Version::parse(&left.version)
                        .unwrap()
                        .cmp_precedence(&Version::parse(&right.version).unwrap())
                })
                .map(|version| version.version.clone());
            let same_kind = current.is_some_and(|record| record.kind == plugin.kind);
            let versions = plugin
                .versions
                .into_iter()
                .map(|version| {
                    let compatible = version.protocol == PROTOCOL_VERSION;
                    let update_available = compatible
                        && same_kind
                        && current.is_some_and(|record| newer(&version.version, &record.version));
                    IndexVersionView {
                        version,
                        compatible,
                        update_available,
                    }
                })
                .collect();
            let update_available = same_kind
                && latest.as_ref().is_some_and(|latest| {
                    current.is_some_and(|record| newer(latest, &record.version))
                });
            IndexPluginView {
                id: plugin.id,
                kind: plugin.kind,
                name: plugin.name,
                description: plugin.description,
                versions,
                installed: current.is_some(),
                installed_version: current.map(|record| record.version.clone()),
                installed_kind: current.map(|record| record.kind),
                latest_compatible_version: latest,
                update_available,
            }
        })
        .collect();
    IndexView {
        index: index.index,
        url,
        plugins,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_mirror_rewrites_github_urls_only_when_enabled() {
        let prefix = Some("https://mirror.example/proxy/");
        let raw =
            url("https://raw.githubusercontent.com/lengyuesky/music-rust/main/plugins/index.json")
                .unwrap();
        assert_eq!(
            apply_mirror(raw.clone(), None).unwrap().as_str(),
            "https://raw.githubusercontent.com/lengyuesky/music-rust/main/plugins/index.json"
        );
        assert_eq!(
            apply_mirror(raw, prefix).unwrap().as_str(),
            "https://mirror.example/proxy/https://raw.githubusercontent.com/lengyuesky/music-rust/main/plugins/index.json"
        );

        let release =
            url("https://github.com/lengyuesky/music-rust/releases/download/v0.1.0/plugin.tar.gz")
                .unwrap();
        assert_eq!(
            apply_mirror(release, prefix).unwrap().as_str(),
            "https://mirror.example/proxy/https://github.com/lengyuesky/music-rust/releases/download/v0.1.0/plugin.tar.gz"
        );

        for address in [
            "https://example.com/plugins/index.json",
            "https://notgithub.com/index.json",
            "https://github.com.example.com/index.json",
            "https://mirror.example/proxy/https://github.com/file",
        ] {
            assert_eq!(
                apply_mirror(url(address).unwrap(), prefix)
                    .unwrap()
                    .as_str(),
                address
            );
        }
    }
}
