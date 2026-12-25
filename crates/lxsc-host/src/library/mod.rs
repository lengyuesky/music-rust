//! 用户资料库的共用服务。写入先预检曲目，再在同一事务中保存元数据和资料库引用。

mod import;
mod subscriptions;
#[cfg(test)]
mod tests;

use std::{
    collections::HashSet,
    io::Cursor,
    sync::{Arc, RwLock, atomic::AtomicBool},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{ImageFormat, ImageReader, Limits};
use lxsc_proto::{ErrorCode, Page, PluginError, Track, host::*};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    auth::AuthService,
    catalog::{Catalog, CatalogError, public_tracks},
    db::{Db, now_ms},
    settings::SettingsService,
};

pub(crate) use import::{ImportPlan, ImportRequest, ImportResult};
pub(crate) use subscriptions::{
    Songlists, Subscription, SubscriptionInput, SubscriptionUpdate, SyncResult,
};

pub(crate) type Result<T> = std::result::Result<T, LibraryError>;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct LibraryError(pub(crate) PluginError);

impl LibraryError {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self(PluginError::new(code, message))
    }
    pub(crate) fn bad_request(message: &'static str) -> Self {
        Self::new(ErrorCode::BadRequest, message)
    }
    pub(crate) fn not_found(message: &'static str) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }
    pub(crate) fn forbidden() -> Self {
        Self::new(ErrorCode::Forbidden, "无权访问或修改该歌单")
    }
    pub(crate) fn conflict() -> Self {
        Self::new(
            ErrorCode::Conflict,
            "歌单或订阅已被其他请求修改，请刷新后重试",
        )
    }
    pub(crate) fn limit() -> Self {
        Self::new(ErrorCode::LimitExceeded, "单个歌单最多包含 2000 首曲目")
    }
    pub(crate) fn database(error: anyhow::Error) -> Self {
        match error.downcast::<Self>() {
            Ok(error) => error,
            Err(error) => {
                tracing::error!(%error, "资料库数据库操作失败");
                Self::new(ErrorCode::Internal, "资料库数据操作失败")
            }
        }
    }
}
impl From<CatalogError> for LibraryError {
    fn from(error: CatalogError) -> Self {
        Self(error.protocol())
    }
}
impl From<crate::auth::AuthError> for LibraryError {
    fn from(error: crate::auth::AuthError) -> Self {
        Self(error.into_protocol())
    }
}

/// 协议类型固定为 u64；截取 SHA-256 的前 53 位，网页可以无损往返 JSON 数值。
/// 有序 JSON 区分位置、重复项以及空列表；元数据/名称变化不制造曲目版本变化。
pub(crate) fn revision(ids: &[String]) -> u64 {
    let json = serde_json::to_vec(ids).expect("字符串列表总能序列化");
    let hash = Sha256::digest(json);
    u64::from_be_bytes(hash[..8].try_into().expect("摘要至少八字节")) >> 11
}

pub(crate) fn unique(ids: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    ids.into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

pub(crate) fn check_count(ids: &[String]) -> Result<()> {
    if ids.len() > PLAYLIST_TRACKS_MAX {
        return Err(LibraryError::limit());
    }
    Ok(())
}

fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(LibraryError::bad_request(
            "歌单名称须为 1–100 个字符且不能包含控制字符",
        ));
    }
    Ok(name.into())
}
fn check_comment(comment: Option<&str>) -> Result<()> {
    if comment.is_some_and(|comment| comment.len() > 16_000 || comment.contains('\0')) {
        return Err(LibraryError::bad_request(
            "歌单备注最多 16000 字节且不能包含空字符",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlaylistHistory {
    pub(crate) id: i64,
    pub(crate) created_at: i64,
    pub(crate) count: u64,
    pub(crate) revision: u64,
    pub(crate) track_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TrackReplacement {
    position: usize,
    expected_revision: u64,
    expected_track_id: String,
    track_id: String,
}

#[derive(Clone)]
pub(crate) struct Library(Arc<Shared>);

struct Shared {
    db: Db,
    auth: AuthService,
    catalog: Catalog,
    settings: SettingsService,
    remote: RwLock<Arc<dyn Songlists>>,
    started: AtomicBool,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl Library {
    pub(crate) fn new(
        db: Db,
        auth: AuthService,
        catalog: Catalog,
        settings: SettingsService,
    ) -> Self {
        Self(Arc::new(Shared {
            db,
            auth,
            settings,
            remote: RwLock::new(Arc::new(subscriptions::CatalogSonglists(catalog.clone()))),
            catalog,
            started: AtomicBool::new(false),
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
        }))
    }

    pub(crate) async fn tracks(&self, user_id: i64) -> Result<Vec<String>> {
        self.0
            .db
            .library_ids(user_id)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn contains(&self, user_id: i64, ids: Vec<String>) -> Result<Vec<String>> {
        if ids.len() > 10_000 {
            return Err(LibraryError::new(
                ErrorCode::LimitExceeded,
                "一次最多检查一万首曲目",
            ));
        }
        for id in &ids {
            crate::catalog::ids::parse_track_id(id)?;
        }
        let readable: HashSet<_> = self.tracks(user_id).await?.into_iter().collect();
        Ok(unique(ids)
            .into_iter()
            .filter(|id| readable.contains(id))
            .collect())
    }
    /// 服务协议没有 userId，明确搜索全局长期元数据，不尝试从关联请求推断身份。
    pub(crate) async fn search(&self, input: LibrarySearchRequest) -> Result<Vec<Track>> {
        Ok(public_tracks(
            self.0
                .catalog
                .local_search(&input.query, input.limit, input.offset)
                .await?
                .items,
        ))
    }
    /// 网页搜索由 Cookie 身份构造可读集合，过滤发生在 SQL 分页之前。
    #[allow(dead_code)]
    pub(crate) async fn search_for(
        &self,
        user_id: i64,
        query: &str,
        limit: u32,
        offset: u64,
    ) -> Result<Page<Track>> {
        let ids = self.tracks(user_id).await?;
        let mut page = self
            .0
            .catalog
            .local_search_in(&ids, query, limit, offset)
            .await?;
        page.items = public_tracks(page.items);
        Ok(page)
    }
    pub(crate) async fn search_for_with_total(
        &self,
        user_id: i64,
        query: &str,
        limit: u32,
        offset: u64,
        include_total: bool,
    ) -> Result<Page<Track>> {
        let ids = self.tracks(user_id).await?;
        let mut page = self
            .0
            .catalog
            .local_search_in_fast(&ids, query, limit, offset, include_total)
            .await?;
        page.items = public_tracks(page.items);
        Ok(page)
    }
    pub(crate) async fn list(&self, user_id: i64) -> Result<Vec<Playlist>> {
        self.0
            .db
            .library_playlists(user_id)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn list_filtered(
        &self,
        user_id: i64,
        scope: crate::db::PlaylistListScope,
        owner_id: Option<i64>,
        query: Option<String>,
    ) -> Result<Vec<Playlist>> {
        self.0
            .db
            .library_playlists_filtered(user_id, scope, owner_id, query)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn get(&self, user_id: i64, id: &str) -> Result<Playlist> {
        self.0
            .db
            .library_playlist(user_id, id.to_owned(), false)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn editable(&self, user_id: i64, id: &str) -> Result<Playlist> {
        self.0
            .db
            .library_playlist(user_id, id.to_owned(), true)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn create(&self, input: PlaylistsCreateRequest) -> Result<Playlist> {
        self.create_for(input.user_id, input).await
    }
    pub(crate) async fn create_for(
        &self,
        actor_id: i64,
        mut input: PlaylistsCreateRequest,
    ) -> Result<Playlist> {
        let actor = self.0.auth.user(actor_id).await?;
        if input.user_id != actor_id {
            if !actor.is_admin {
                return Err(LibraryError::forbidden());
            }
            self.0.auth.user(input.user_id).await?;
        }
        input.name = check_name(&input.name)?;
        check_comment(input.comment.as_deref())?;
        let ids = input.track_ids.as_deref().unwrap_or_default();
        check_count(ids)?;
        let prepared = self.0.catalog.prepare_tracks(ids).await?;
        input.public = Some(
            input
                .public
                .unwrap_or(self.0.settings.snapshot().public_playlists),
        );
        self.0
            .db
            .library_create_for(actor_id, input, prepared)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn update(&self, mut input: PlaylistsUpdateRequest) -> Result<Playlist> {
        if let Some(name) = &input.name {
            input.name = Some(check_name(name)?);
        }
        check_comment(input.comment.as_deref())?;
        self.0
            .db
            .library_update(input)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn replace(&self, input: PlaylistsTracksReplaceRequest) -> Result<Playlist> {
        let current = self.editable(input.user_id, &input.id).await?;
        if input
            .expected_revision
            .is_some_and(|revision| revision != current.revision)
        {
            return Err(LibraryError::conflict());
        }
        check_count(&input.track_ids)?;
        let prepared = self.0.catalog.prepare_tracks(&input.track_ids).await?;
        self.0
            .db
            .library_replace(input, prepared)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn replace_track(
        &self,
        user_id: i64,
        id: String,
        change: TrackReplacement,
    ) -> Result<Playlist> {
        let current = self.editable(user_id, &id).await?;
        if change.expected_revision != current.revision {
            return Err(LibraryError::conflict());
        }
        let mut track_ids = current.track_ids.unwrap_or_default();
        let slot = track_ids
            .get_mut(change.position)
            .ok_or_else(|| LibraryError::bad_request("曲目位置超出歌单范围"))?;
        if *slot != change.expected_track_id {
            return Err(LibraryError::conflict());
        }
        if *slot == change.track_id {
            return Err(LibraryError::bad_request("请选择另一首歌曲"));
        }
        // 只预检新增的引用。其余位置来自同一份歌单快照，写事务会复核权限和有序列表版本。
        *slot = change.track_id;
        let prepared = self
            .0
            .catalog
            .prepare_tracks(std::slice::from_ref(slot))
            .await?;
        let input = PlaylistsTracksReplaceRequest {
            user_id,
            id,
            track_ids,
            expected_revision: Some(current.revision),
        };
        self.0
            .db
            .library_replace(input, prepared)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn add(&self, input: PlaylistsTracksAddRequest) -> Result<u32> {
        self.editable(input.user_id, &input.id).await?;
        let prepared = self.0.catalog.prepare_tracks(&input.track_ids).await?;
        self.0
            .db
            .library_add(input, prepared)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn remove(&self, input: PlaylistsTracksRemoveRequest) -> Result<u32> {
        if input.track_ids.len() > 10_000 {
            return Err(LibraryError::new(
                ErrorCode::LimitExceeded,
                "一次最多移除一万首曲目",
            ));
        }
        for id in &input.track_ids {
            crate::catalog::ids::parse_track_id(id)?;
        }
        self.0
            .db
            .library_remove(input)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn delete(&self, user_id: i64, id: &str) -> Result<()> {
        self.0
            .db
            .library_delete(user_id, id.to_owned())
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn history(&self, user_id: i64, id: &str) -> Result<Vec<PlaylistHistory>> {
        self.0
            .db
            .library_history(user_id, id.to_owned())
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn restore(
        &self,
        user_id: i64,
        id: &str,
        history_id: i64,
        expected: Option<u64>,
    ) -> Result<Playlist> {
        if history_id <= 0 {
            return Err(LibraryError::bad_request("历史记录 ID 必须是正整数"));
        }
        let histories = self.history(user_id, id).await?;
        let history = histories
            .into_iter()
            .find(|history| history.id == history_id)
            .ok_or_else(|| LibraryError::not_found("歌单历史不存在"))?;
        let prepared = self.0.catalog.prepare_tracks(&history.track_ids).await?;
        self.0
            .db
            .library_restore(user_id, id.to_owned(), history_id, expected, prepared)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn put_cover(&self, input: PlaylistsCoverPutRequest) -> Result<String> {
        self.0.auth.user(input.user_id).await?;
        let user_id = input.user_id;
        // 解码和图像校验放入阻塞线程；先检查编码长度，避免先分配无界正文。
        let (content_type, data) = tokio::task::spawn_blocking(move || {
            validate_cover(&input.content_type, &input.data_b64)
        })
        .await
        .map_err(|_| LibraryError::new(ErrorCode::Internal, "封面校验任务失败"))??;
        self.0
            .db
            .library_put_cover(user_id, content_type, data)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn set_stars(&self, input: StarsSetRequest) -> Result<()> {
        self.0.auth.user(input.user_id).await?;
        if input.items.len() > 10_000 {
            return Err(LibraryError::new(
                ErrorCode::LimitExceeded,
                "一次最多修改一万项收藏",
            ));
        }
        let mut ids = Vec::new();
        for item in &input.items {
            star_key(item)?;
            if let StarItem::Track { track_id } = item {
                ids.push(track_id.clone());
            }
        }
        let prepared = self.0.catalog.prepare_tracks(&ids).await?;
        self.0
            .db
            .library_set_stars(input, prepared)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn stars(
        &self,
        user_id: i64,
        kind: Option<StarKind>,
    ) -> Result<Vec<StarListItem>> {
        self.0
            .db
            .library_stars(user_id, kind)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn stars_contains(
        &self,
        user_id: i64,
        items: Vec<StarItem>,
    ) -> Result<Vec<bool>> {
        self.0.auth.user(user_id).await?;
        if items.len() > 200 {
            return Err(LibraryError::bad_request("一次最多检查两百项收藏"));
        }
        for item in &items {
            star_key(item)?;
        }
        self.0
            .db
            .library_stars_contains(user_id, items)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn update_queue_position(
        &self,
        user_id: i64,
        current_id: Option<String>,
        position_ms: u64,
        changed_by: String,
    ) -> Result<bool> {
        self.0.auth.user(user_id).await?;
        if position_ms > i64::MAX as u64
            || changed_by.len() > 256
            || changed_by.chars().any(char::is_control)
        {
            return Err(LibraryError::bad_request("播放队列位置或客户端名无效"));
        }
        if current_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 1024 || id.chars().any(char::is_control))
        {
            return Err(LibraryError::bad_request("currentId 无效"));
        }
        self.0
            .db
            .library_update_queue_position(user_id, current_id, position_ms, changed_by)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn set_rating(&self, input: RatingsSetRequest) -> Result<()> {
        self.0.auth.user(input.user_id).await?;
        input
            .validate()
            .map_err(|_| LibraryError::bad_request("评分必须是 0–5，0 表示删除"))?;
        let prepared = self
            .0
            .catalog
            .prepare_tracks(std::slice::from_ref(&input.track_id))
            .await?;
        self.0
            .db
            .library_set_rating(input, prepared)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn ratings(&self, user_id: i64) -> Result<Vec<RatingItem>> {
        self.0
            .db
            .library_ratings(user_id)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn queue(&self, user_id: i64) -> Result<Option<Queue>> {
        self.0
            .db
            .library_queue(user_id)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn put_queue(&self, input: QueuePutRequest) -> Result<()> {
        self.0.auth.user(input.user_id).await?;
        check_count(&input.queue.track_ids)?;
        if input.queue.position_ms > i64::MAX as u64
            || input.queue.changed_by.len() > 256
            || input.queue.changed_by.chars().any(char::is_control)
        {
            return Err(LibraryError::bad_request("播放队列位置或客户端名无效"));
        }
        if input
            .queue
            .current_id
            .as_ref()
            .is_some_and(|id| !input.queue.track_ids.contains(id))
        {
            return Err(LibraryError::bad_request("currentId 必须属于播放队列"));
        }
        let prepared = self
            .0
            .catalog
            .prepare_tracks(&input.queue.track_ids)
            .await?;
        self.0
            .db
            .library_put_queue(input, prepared)
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) fn stop(&self) {
        self.0.stop.cancel();
    }
    pub(crate) async fn shutdown(&self) {
        self.stop();
        self.0.tasks.close();
        self.0.tasks.wait().await;
    }
}

pub(crate) fn star_kind(kind: StarKind) -> &'static str {
    match kind {
        StarKind::Track => "track",
        StarKind::Album => "album",
        StarKind::Artist => "artist",
    }
}
/// 引用身份不依赖头像等展示字段；JSON 元组避免平台/ID/名称中的分隔符碰撞。
pub(crate) fn star_key(item: &StarItem) -> Result<(String, &'static str)> {
    let (kind, platform, id, name) = match item {
        StarItem::Track { track_id } => {
            crate::catalog::ids::parse_track_id(track_id)?;
            return Ok((format!("track:{track_id}"), "track"));
        }
        StarItem::Album { album } => ("album", &album.platform, &album.id, &album.name),
        StarItem::Artist { artist } => ("artist", &artist.platform, &artist.id, &artist.name),
    };
    if !lxsc_proto::validate_platform_id(platform)
        || name.trim().is_empty()
        || name.len() > 1024
        || name.chars().any(char::is_control)
        || id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 512 || id.chars().any(char::is_control))
    {
        return Err(LibraryError::bad_request("收藏的专辑或歌手引用无效"));
    }
    let identity = match id {
        Some(id) => ("id", id.clone()),
        None => (
            "name",
            name.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase(),
        ),
    };
    let key = serde_json::to_string(&(platform, identity)).expect("引用身份总能序列化");
    Ok((format!("{kind}:{key}"), kind))
}

fn validate_cover(content_type: &str, encoded: &str) -> Result<(String, Vec<u8>)> {
    let expected = if content_type.eq_ignore_ascii_case("image/jpeg") {
        ImageFormat::Jpeg
    } else if content_type.eq_ignore_ascii_case("image/png") {
        ImageFormat::Png
    } else {
        return Err(LibraryError::bad_request("歌单封面仅允许 JPEG、PNG"));
    };
    let length = lxsc_proto::base64_decoded_len(encoded)
        .ok_or_else(|| LibraryError::bad_request("封面不是有效的标准 Base64"))?;
    if length > PLAYLIST_COVER_MAX_BYTES {
        return Err(LibraryError::new(
            ErrorCode::LimitExceeded,
            "封面解码后不得超过 5 MiB",
        ));
    }
    if length == 0 {
        return Err(LibraryError::bad_request("封面不能为空"));
    }
    let data = STANDARD
        .decode(encoded)
        .map_err(|_| LibraryError::bad_request("封面不是有效的标准 Base64"))?;
    if image::guess_format(&data).ok() != Some(expected) {
        return Err(LibraryError::bad_request(
            "封面魔数与声明的 JPEG/PNG 格式不一致",
        ));
    }
    let mut reader = ImageReader::with_format(Cursor::new(&data), expected);
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|_| LibraryError::bad_request("封面无法解码或图像尺寸过大"))?;
    Ok((expected.to_mime_type().into(), data))
}
