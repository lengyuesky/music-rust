//! 只解析地址，不下载、不探测、不缩放图片。H7 的抓取链使用首选地址失败后再试自定义回落地址。

use std::{sync::atomic::Ordering, time::Duration};

use lxsc_proto::{PicResponse, Track, TrackMediaRequest, host::CoverTarget};

use crate::template::{TemplateValues, expand_template, required_fields};

use super::{
    Catalog, CatalogError, CatalogResult,
    backend::{Operation, valid_album, valid_artist},
    cache::{Fetched, Policy},
    ids::parse_board_id,
    lyrics::track_fields,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ResolvedCover {
    pub(crate) primary: Option<String>,
    pub(crate) fallback: Option<String>,
}

pub(super) fn valid_cover_url(value: &str) -> Option<String> {
    if value.len() > 2048 || value.contains("undefined") || value.trim() != value {
        return None;
    }
    let url = url::Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| value.to_owned())
}

fn fallback_url(template: &str, fields: Option<&TemplateValues>) -> Option<String> {
    let fields = fields?;
    if template.is_empty()
        || !["title", "artist", "album"].iter().any(|field| {
            fields
                .get(*field)
                .is_some_and(|value| !value.trim().is_empty())
        })
    {
        return None;
    }
    if required_fields(template)
        .ok()?
        .iter()
        .any(|field| fields.get(field).is_none_or(|value| value.is_empty()))
    {
        return None;
    }
    expand_template(template, fields).ok()
}

impl Catalog {
    /// H7 的唯一地址解析入口：曲目窗口/永久库均可读取；引用自带地址不触发平台扫描。
    /// Board 使用 H7 的本地图；Playlist/Cover 的本地数据和权限也由 H7 处理。
    pub(crate) async fn remote_cover(
        &self,
        target: &CoverTarget,
    ) -> CatalogResult<super::ResolvedCover> {
        let settings = self.settings().await?;
        let custom = !settings.custom_cover_url.is_empty();
        let (primary, fields) = match target {
            CoverTarget::Track { track_id } => {
                let track = self.track(track_id, false).await?;
                let fields = track_fields(&track);
                let primary = self.cover_with_budget(&track, custom).await?;
                (primary, Some(fields))
            }
            CoverTarget::Album { album } => {
                if !valid_album(album, &album.platform)
                    || !lxsc_proto::validate_platform_id(&album.platform)
                {
                    return Err(CatalogError::bad_request("封面专辑引用无效"));
                }
                let mut primary = album.cover.as_deref().and_then(valid_cover_url);
                if primary.is_none()
                    && let Some(track) = self.local_album_tracks(album).await?.first()
                {
                    primary = self.cover_with_budget(track, custom).await?;
                }
                let mut fields = TemplateValues::from([
                    ("album".into(), album.name.clone()),
                    ("artist".into(), album.artist.clone()),
                    ("source".into(), album.platform.clone()),
                ]);
                if let Some(id) = &album.id {
                    fields.insert("id".into(), id.clone());
                }
                (primary, Some(fields))
            }
            CoverTarget::Artist { artist } => {
                if !valid_artist(artist, &artist.platform)
                    || !lxsc_proto::validate_platform_id(&artist.platform)
                {
                    return Err(CatalogError::bad_request("封面歌手引用无效"));
                }
                let mut primary = artist.avatar.as_deref().and_then(valid_cover_url);
                if primary.is_none()
                    && let Some(track) = self.local_artist_tracks(artist).await?.first()
                {
                    primary = self.cover_with_budget(track, custom).await?;
                }
                if primary.is_none()
                    && self.supports(&artist.platform, lxsc_proto::PlatformCapability::Artist)
                {
                    let detail = if custom {
                        tokio::time::timeout(
                            Duration::from_secs(2),
                            self.artist_inner(artist.clone()),
                        )
                        .await
                        .ok()
                        .and_then(Result::ok)
                    } else {
                        self.artist_inner(artist.clone()).await.ok()
                    };
                    primary = detail.and_then(|detail| {
                        detail.artist.avatar.as_deref().and_then(valid_cover_url)
                    });
                }
                let mut fields = TemplateValues::from([
                    ("artist".into(), artist.name.clone()),
                    ("source".into(), artist.platform.clone()),
                ]);
                if let Some(id) = &artist.id {
                    fields.insert("id".into(), id.clone());
                }
                (primary, Some(fields))
            }
            CoverTarget::Board { board_id } => {
                parse_board_id(board_id)?;
                (None, None)
            }
            CoverTarget::Playlist { .. } | CoverTarget::Cover { .. } => (None, None),
        };
        Ok(super::ResolvedCover {
            primary,
            fallback: fallback_url(&settings.custom_cover_url, fields.as_ref()),
        })
    }

    async fn cover_with_budget(
        &self,
        track: &Track,
        custom: bool,
    ) -> CatalogResult<Option<String>> {
        if let Some(url) = track.cover.as_deref().and_then(valid_cover_url) {
            return Ok(Some(url));
        }
        if custom {
            Ok(
                tokio::time::timeout(Duration::from_secs(2), self.track_cover(track))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten(),
            )
        } else {
            self.track_cover(track).await
        }
    }

    async fn track_cover(&self, track: &Track) -> CatalogResult<Option<String>> {
        let (source, key) = {
            let source = self.0.source.read().unwrap();
            let key = format!(
                "cover/track/{}/{}:{}",
                track.host_id(),
                self.0.source_generation.load(Ordering::Acquire),
                source.cache_key()
            );
            (source.clone(), key)
        };
        let catalog = self.clone();
        let track = track.clone();
        let value = self
            .0
            .cache
            .load(
                key,
                Policy {
                    ttl: Duration::from_secs(1800),
                    failures: false,
                    keep_alive: false,
                    deadline: Duration::from_secs(53),
                },
                move || async move {
                    if catalog.supports(&track.platform, lxsc_proto::PlatformCapability::Pic)
                        && let Ok(pic) = catalog
                            .call::<_, PicResponse>(
                                &track.platform,
                                Operation::Pic,
                                &TrackMediaRequest {
                                    track: track.clone(),
                                },
                                Duration::from_secs(1800),
                            )
                            .await
                    {
                        return Ok(Fetched::cached(serde_json::Value::String(pic.url)));
                    }
                    if let Ok(Ok(Some(url))) =
                        tokio::time::timeout(Duration::from_secs(8), source.pic(&track)).await
                        && let Some(url) = valid_cover_url(&url)
                    {
                        return Ok(Fetched::cached(serde_json::Value::String(url)));
                    }
                    Ok(Fetched {
                        value: serde_json::Value::Null,
                        cache: false,
                    })
                },
            )
            .await?;
        Ok(value.as_str().and_then(valid_cover_url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 封面地址和对象字段不能造出错误回落() {
        assert!(valid_cover_url("file:///tmp/a").is_none());
        assert!(valid_cover_url("https://cdn.example/undefined.jpg").is_none());
        assert!(valid_cover_url("https://user:secret@cdn.example/a").is_none());
        assert_eq!(
            valid_cover_url("http://cdn.example/a"),
            Some("http://cdn.example/a".into())
        );
        let fields = TemplateValues::from([
            ("artist".into(), "歌手".into()),
            ("source".into(), "wy".into()),
        ]);
        assert!(fallback_url("https://api.example/{title}", Some(&fields)).is_none());
        let url = fallback_url("https://api.example/cover", Some(&fields)).unwrap();
        assert!(url.contains("artist="));
        assert!(!url.contains("title="));
        assert!(fallback_url("", Some(&fields)).is_none());
        assert!(fallback_url("https://api.example/cover", None).is_none());
    }
}
