//! 在线歌单的有界分页、订阅版本校验与可取消后台同步。

use std::{collections::HashSet, sync::atomic::Ordering, time::Duration};

use async_trait::async_trait;
use lxsc_proto::{
    ErrorCode, Track,
    host::{CatalogSonglistRequest, Playlist},
};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::sync::Arc;
use tokio::time::{MissedTickBehavior, timeout};

use super::{Library, LibraryError, Result, now_ms, revision, unique};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Subscription {
    pub(crate) playlist_id: String,
    pub(crate) platform: String,
    pub(crate) remote_id: String,
    pub(crate) auto: bool,
    pub(crate) version: String,
    #[serde(skip)]
    pub(crate) seen: Vec<String>,
    pub(crate) next_at: Option<i64>,
    pub(crate) last_at: Option<i64>,
    pub(crate) error: Option<String>,
    #[serde(skip)]
    pub(crate) failures: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SubscriptionInput {
    pub(crate) platform: String,
    #[serde(default)]
    pub(crate) input: String,
    #[serde(default)]
    pub(crate) auto: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SyncResult {
    pub(crate) playlist: Playlist,
    pub(crate) subscription: Subscription,
    pub(crate) added: u32,
}

pub(crate) struct SubscriptionUpdate {
    pub(crate) user_id: i64,
    pub(crate) playlist_id: String,
    pub(crate) expected: u64,
    pub(crate) subscription: Subscription,
    pub(crate) ids: Vec<String>,
    pub(crate) seen: Vec<String>,
    pub(crate) added: u32,
}

#[derive(Clone)]
pub(crate) struct RemotePlaylist {
    pub(crate) name: String,
    pub(crate) tracks: Vec<Track>,
    pub(crate) skipped: u32,
}

#[async_trait]
pub(crate) trait Songlists: Send + Sync {
    async fn fetch(&self, platform: &str, id: &str) -> Result<RemotePlaylist>;
}

pub(super) struct CatalogSonglists(pub(super) crate::catalog::Catalog);

#[async_trait]
impl Songlists for CatalogSonglists {
    async fn fetch(&self, platform: &str, id: &str) -> Result<RemotePlaylist> {
        let mut tracks = Vec::new();
        let mut name = String::new();
        let mut seen = HashSet::new();
        let mut seen_pages: HashSet<Vec<String>> = HashSet::new();
        let mut total = None;
        let mut page_size = 0;
        let mut raw_duplicates = 0u64;
        for page in 1..=1000 {
            let reply = self
                .0
                .songlist(CatalogSonglistRequest {
                    platform: platform.into(),
                    id: id.into(),
                    page,
                })
                .await?;
            if page == 1 {
                name = reply.info.name;
                total = reply.page.total;
                page_size = reply.page_size;
            } else if reply.page.total != total {
                return Err(LibraryError::new(
                    ErrorCode::Upstream,
                    "在线歌单在分页期间发生变化",
                ));
            }
            if total.is_some_and(|total| total > 1_000_000) {
                return Err(LibraryError::new(
                    ErrorCode::LimitExceeded,
                    "在线歌单总数超出抓取上限",
                ));
            }
            let page_ids = reply
                .page
                .items
                .iter()
                .map(Track::host_id)
                .collect::<Vec<_>>();
            if !page_ids.is_empty() {
                let repeated = !seen_pages.insert(page_ids);
                if page > 1 && repeated {
                    return Err(LibraryError::new(
                        ErrorCode::Upstream,
                        "在线歌单返回重复分页，未保存任何变更",
                    ));
                }
            }
            let before = tracks.len();
            for track in reply.page.items {
                if seen.insert(track.host_id()) {
                    tracks.push(track);
                } else {
                    raw_duplicates = raw_duplicates.saturating_add(1);
                }
                if tracks.len() > lxsc_proto::host::PLAYLIST_TRACKS_MAX {
                    return Err(LibraryError::limit());
                }
            }
            if !reply.page.has_more {
                if total.is_some_and(|total| {
                    let covered = if page_size == 0 {
                        true
                    } else {
                        u64::from(page).saturating_mul(u64::from(page_size)) >= total
                    };
                    !covered || (total > 0 && tracks.is_empty())
                }) {
                    return Err(LibraryError::new(
                        ErrorCode::Upstream,
                        "平台未完整返回在线歌单，未保存任何变更",
                    ));
                }
                let skipped = total
                    .map(|total| total.saturating_sub(tracks.len() as u64))
                    .unwrap_or(raw_duplicates);
                return Ok(RemotePlaylist {
                    name,
                    tracks,
                    skipped: u32::try_from(skipped).unwrap_or(u32::MAX),
                });
            }
            if reply.page_size == 0 {
                return Err(LibraryError::new(
                    ErrorCode::Upstream,
                    "在线歌单分页信息无效",
                ));
            }
            if before == tracks.len() {
                return Err(LibraryError::new(
                    ErrorCode::Upstream,
                    "在线歌单返回空页或重复分页，未保存任何变更",
                ));
            }
        }
        Err(LibraryError::new(
            ErrorCode::LimitExceeded,
            "在线歌单分页超过一千页",
        ))
    }
}

/// 只提取平台标识，不抓用户输入 URL，不接受 Cookie 或任意外网地址。
pub(super) fn parse_remote(platform: Option<&str>, input: &str) -> Result<(String, String)> {
    let input = input.trim();
    if input.is_empty() || input.len() > 4096 || input.contains('\0') {
        return Err(LibraryError::bad_request(
            "请输入平台歌单标识或受支持平台的完整分享链接",
        ));
    }
    let link_start = input.find("https://").or_else(|| input.find("http://"));
    if let Some(start) = link_start {
        let link = input[start..]
            .split(|ch: char| {
                ch.is_whitespace() || "<>\"'()[]{}（）【】《》「」，。、；;！!？".contains(ch)
            })
            .next()
            .unwrap_or_default();
        let mut url =
            url::Url::parse(link).map_err(|_| LibraryError::bad_request("歌单链接无效"))?;
        let authority = link
            .split_once("://")
            .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default())
            .unwrap_or_default();
        if authority.is_empty() || authority.contains('\\') {
            return Err(LibraryError::bad_request("歌单链接无效"));
        }
        // URL 解析器会抹掉显式默认端口，原始 authority 也必须检查。
        if authority.contains(['@', ':'])
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return Err(LibraryError::bad_request("歌单链接不能包含凭据或端口"));
        }
        let host = url.host_str().unwrap_or_default().to_lowercase();
        let selected = match host.as_str() {
            "music.163.com" | "y.music.163.com" => "wy",
            "y.qq.com" | "i.y.qq.com" | "c.y.qq.com" => "tx",
            "www.kuwo.cn" | "kuwo.cn" | "m.kuwo.cn" => "kw",
            "www.kugou.com" | "kugou.com" | "m.kugou.com" | "m3ws.kugou.com" => "kg",
            "music.migu.cn" | "m.music.migu.cn" | "h5.nf.migu.cn" => "mg",
            _ => {
                return Err(LibraryError::bad_request(
                    "仅解析受支持平台的完整歌单链接，短链接请先在浏览器展开",
                ));
            }
        };
        if platform.is_some_and(|platform| platform != selected) {
            return Err(LibraryError::bad_request("歌单链接与所选平台不一致"));
        }
        if let Some(fragment) = url.fragment().filter(|fragment| fragment.starts_with('/')) {
            url = url::Url::parse(&format!("https://{host}{fragment}"))
                .map_err(|_| LibraryError::bad_request("歌单片段链接无效"))?;
        }
        let segments: Vec<_> = url.path().trim_matches('/').split('/').collect();
        let path_id = match selected {
            "wy" => match segments.as_slice() {
                ["playlist", id, ..]
                | ["m", "playlist", id, ..]
                | ["my", "m", "music", "playlist", id, ..] => Some((*id).to_owned()),
                _ => None,
            },
            "tx" => match segments.as_slice() {
                [
                    "n",
                    "ryqq" | "ryqq_v2" | "yqq",
                    "playlist" | "playsquare",
                    id,
                ] => Some(id.strip_suffix(".html").unwrap_or(id).to_owned()),
                _ => None,
            },
            "kw" => match segments.as_slice() {
                ["playlist_detail", id] | ["h5app", "playlist", id] | ["playlist", id] => {
                    Some(id.strip_suffix(".html").unwrap_or(id).to_owned())
                }
                _ => None,
            },
            "kg" => {
                let numeric_path = match segments.as_slice() {
                    ["yy", "special", "single", id] | ["plist", "list", id] => Some(*id),
                    _ => None,
                };
                numeric_path
                    .map(|id| id.strip_suffix(".html").unwrap_or(id))
                    .filter(|id| numeric_id(id))
                    .map(|id| format!("id_{id}"))
                    .or_else(|| {
                        segments
                            .iter()
                            .copied()
                            .find(|id| prefixed_id(id, "gcid_", 6))
                            .map(str::to_owned)
                    })
            }
            "mg" => match segments.as_slice() {
                ["v3", "music", "playlist", id] | ["playlist", id] => {
                    Some(id.strip_suffix(".html").unwrap_or(id).to_owned())
                }
                _ => None,
            },
            _ => None,
        };
        let normalized_path = url.path().trim_end_matches('/');
        let query_id = if selected == "kg" {
            url.query_pairs()
                .find_map(|(key, value)| match key.as_ref() {
                    "global_collection_id" if prefixed_id(&value, "collection_", 12) => {
                        Some(value.into_owned())
                    }
                    "gcid" | "id" if prefixed_id(&value, "gcid_", 6) => Some(value.into_owned()),
                    "specialid" if normalized_path == "/plist/list" && numeric_id(&value) => {
                        Some(format!("id_{value}"))
                    }
                    _ => None,
                })
        } else {
            let (paths, keys): (&[&str], &[&str]) = match selected {
                "wy" => (
                    &[
                        "/playlist",
                        "/m/playlist",
                        "/my/m/music/playlist",
                        "/discover/toplist",
                        "/m/discover/toplist",
                    ],
                    &["id"],
                ),
                "tx" => (
                    &[
                        "/n/m/detail/taoge/index.html",
                        "/n2/m/share/details/taoge.html",
                        "/n/ryqq/playlist",
                        "/n/ryqq_v2/playlist",
                        "/w/taoge.html",
                        "/qzone/qqmusic.html",
                    ],
                    &["id", "disstid", "tid"],
                ),
                "kw" => (&["/playlist_detail", "/h5app/playlist"], &["pid", "id"]),
                "mg" => (
                    &[
                        "/playlist",
                        "/v3/music/playlist",
                        "/app/v4/p/share/playlist/index.html",
                    ],
                    &["playlistId", "id"],
                ),
                _ => (&[], &[]),
            };
            if paths.contains(&normalized_path) {
                url.query_pairs()
                    .find(|(key, _)| keys.contains(&key.as_ref()))
                    .map(|(_, value)| value.into_owned())
            } else {
                None
            }
        };
        let id = path_id
            .or(query_id)
            .ok_or_else(|| LibraryError::bad_request("链接中没有可识别的有效歌单标识"))?;
        if selected != "kg" && !numeric_id(&id) {
            return Err(LibraryError::bad_request("歌单数字标识无效"));
        }
        return Ok((selected.into(), id));
    }
    let platform = platform
        .filter(|platform| lxsc_proto::validate_platform_id(platform))
        .ok_or_else(|| LibraryError::bad_request("直接输入远端歌单 ID 时必须指定有效平台"))?;
    if input.len() > 512
        || input
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
        || input.contains(['/', '?', '#', ':'])
    {
        return Err(LibraryError::bad_request("远端歌单标识无效"));
    }
    if ["wy", "tx"].contains(&platform) && !numeric_id(input) {
        return Err(LibraryError::bad_request(
            "网易云与 QQ 歌单标识必须是非零数字",
        ));
    }
    Ok((platform.into(), input.into()))
}
fn numeric_id(id: &str) -> bool {
    (1..=20).contains(&id.len())
        && id.bytes().all(|ch| ch.is_ascii_digit())
        && id.bytes().any(|ch| ch != b'0')
}
fn prefixed_id(id: &str, prefix: &str, min_len: usize) -> bool {
    id.starts_with(prefix)
        && (min_len..=128).contains(&id.len())
        && id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
}

impl Library {
    pub(crate) async fn subscription(
        &self,
        user_id: i64,
        id: &str,
    ) -> Result<Option<Subscription>> {
        self.0
            .db
            .library_subscription(user_id, id.into())
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn put_subscription(
        &self,
        user_id: i64,
        id: &str,
        input: SubscriptionInput,
    ) -> Result<Option<Subscription>> {
        let source = if input.platform.is_empty() {
            None
        } else {
            Some(parse_remote(Some(&input.platform), &input.input)?)
        };
        self.0
            .db
            .library_put_subscription(user_id, id.into(), source, input.auto)
            .await
            .map_err(LibraryError::database)
    }
    pub(super) async fn fetch_remote(&self, platform: &str, id: &str) -> Result<RemotePlaylist> {
        let remote = self.0.remote.read().unwrap().clone();
        tokio::select! {
            _ = self.0.stop.cancelled() => Err(LibraryError::new(ErrorCode::Unavailable, "资料库正在退出，已取消在线抓取")),
            result = timeout(Duration::from_secs(45), remote.fetch(platform, id)) => result.map_err(|_| LibraryError::new(ErrorCode::Timeout, "读取在线歌单超过 45 秒"))?,
        }
    }
    pub(crate) async fn sync_subscription(
        &self,
        user_id: i64,
        id: &str,
        expected: Option<u64>,
        version: Option<&str>,
    ) -> Result<SyncResult> {
        let (playlist, subscription) = self
            .0
            .db
            .library_subscription_snapshot(user_id, id.into())
            .await
            .map_err(LibraryError::database)?;
        if expected.is_some_and(|expected| expected != playlist.revision)
            || version.is_some_and(|version| version != subscription.version)
        {
            return Err(LibraryError::conflict());
        }
        self.sync_attempt(user_id, playlist, subscription).await
    }
    async fn sync_attempt(
        &self,
        user_id: i64,
        playlist: Playlist,
        subscription: Subscription,
    ) -> Result<SyncResult> {
        let result = self
            .sync_snapshot(user_id, playlist, subscription.clone())
            .await;
        if let Err(error) = &result
            && !self.0.stop.is_cancelled()
        {
            self.0
                .db
                .library_subscription_failed(subscription, error.0.code.as_str().to_owned())
                .await
                .map_err(LibraryError::database)?;
        }
        result
    }
    async fn sync_snapshot(
        &self,
        user_id: i64,
        playlist: Playlist,
        subscription: Subscription,
    ) -> Result<SyncResult> {
        let remote = self
            .fetch_remote(&subscription.platform, &subscription.remote_id)
            .await?;
        let remote_ids = unique(remote.tracks.iter().map(Track::host_id));
        let old = playlist.track_ids.as_deref().unwrap_or_default();
        let previous: HashSet<_> = subscription.seen.iter().cloned().collect();
        let mut known: HashSet<_> = old.iter().cloned().collect();
        let added: Vec<_> = remote_ids
            .iter()
            .filter(|id| !previous.contains(*id) && known.insert((*id).clone()))
            .cloned()
            .collect();
        let ids: Vec<_> = old.iter().chain(&added).cloned().collect();
        super::check_count(&ids)?;
        let seen = unique(subscription.seen.iter().chain(&remote_ids).cloned());
        if seen.len() > 100_000 {
            return Err(LibraryError::new(
                ErrorCode::LimitExceeded,
                "订阅已见曲目超过十万首，请重新配置来源",
            ));
        }
        self.remember_imported(remote.tracks).await?;
        let prepared = self.0.catalog.prepare_tracks(&ids).await?;
        let update = SubscriptionUpdate {
            user_id,
            expected: revision(old),
            playlist_id: playlist.id,
            subscription,
            ids,
            seen,
            added: added.len() as u32,
        };
        self.0
            .db
            .library_apply_subscription(update, prepared)
            .await
            .map_err(LibraryError::database)
    }
    /// 一分钟轮询、每轮至多十个任务串行执行；每次抓取 45 秒，成功次日再同步。
    pub(crate) fn start(&self) {
        if self.0.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let library = self.clone();
        self.0.tasks.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = library.0.stop.cancelled() => break,
                    _ = tick.tick() => library.run_due().await,
                }
            }
        });
    }
    pub(super) async fn run_due(&self) {
        let due = match self.0.db.library_due_subscriptions(now_ms()).await {
            Ok(due) => due,
            Err(error) => {
                tracing::warn!(%error, "读取待同步歌单失败");
                return;
            }
        };
        for (user_id, id) in due {
            if self.0.stop.is_cancelled() {
                break;
            }
            if let Err(error) = self.sync_due(user_id, &id).await {
                tracing::debug!(code = %error.0.code, "订阅同步未完成，已记录退避");
            }
        }
    }
    async fn sync_due(&self, user_id: i64, id: &str) -> Result<()> {
        let (playlist, subscription) = self
            .0
            .db
            .library_subscription_snapshot(user_id, id.into())
            .await
            .map_err(LibraryError::database)?;
        // 待执行列表不是租约；读取后可能已暂停自动同步或被手动同步推迟。
        if !subscription.auto || subscription.next_at.is_none_or(|next| next > now_ms()) {
            return Ok(());
        }
        self.sync_attempt(user_id, playlist, subscription).await?;
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn set_songlists(&self, remote: Arc<dyn Songlists>) {
        *self.0.remote.write().unwrap() = remote;
    }
}
