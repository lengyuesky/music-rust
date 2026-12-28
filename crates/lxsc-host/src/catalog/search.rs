//! 多平台搜索按配置顺序交错合并，平台独立完成；失败不是空的成功页。

use std::{
    collections::{HashMap, HashSet},
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use futures_util::{Stream, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use lxsc_proto::{
    AlbumRef, ArtistRef, Page, PluginError, Track,
    host::{CatalogSearchRequest, CatalogSearchTracksResponse},
    platform::SearchRequest,
};
use serde::Serialize;
use serde_json::Value;

use super::{Catalog, CatalogError, CatalogResult, admission::Permit, backend::Operation};

/// 首个非空平台完成后只再等待这么久；空成功页和失败不启动计时。
const SEARCH_GRACE: Duration = Duration::from_millis(2500);
/// 后台只保留有界的整批等待者，实际上游仍受共享工作闸门和原截止时间约束。
pub(super) const MAX_BACKGROUND_SEARCHES: usize = 16;
const BACKGROUND_SEARCH_DEADLINE: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchKind {
    Tracks,
    Artists,
    Albums,
}

/// 元数据分页增加 failed 扩展字段，原有 Page<T> 客户端仍可忽略它。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SearchPage<T> {
    #[serde(flatten)]
    pub(crate) page: Page<T>,
    pub(crate) failed: Vec<String>,
}

pub(crate) struct PlatformSearch {
    pub(crate) platform: String,
    pub(crate) result: CatalogResult<Page<Value>>,
}

#[derive(Serialize)]
pub(crate) struct SearchLine {
    platform: String,
    items: Vec<Value>,
    error: Option<PluginError>,
}

impl PlatformSearch {
    /// 仅在 NDJSON 输出边界删除 extra；在途缓存和 H4/H5 的内部读取仍保留它。
    pub(crate) fn line(self, kind: SearchKind) -> SearchLine {
        match self.result {
            Ok(page) => {
                let mut items = page.items;
                if kind == SearchKind::Tracks {
                    for item in &mut items {
                        if let Some(object) = item.as_object_mut() {
                            object.remove("extra");
                        }
                    }
                }
                SearchLine {
                    platform: self.platform,
                    items,
                    error: None,
                }
            }
            Err(error) => SearchLine {
                platform: self.platform,
                items: Vec::new(),
                error: Some(error.protocol()),
            },
        }
    }
}

/// 丢弃流会丢弃所有平台等待者；只有某请求的最后一个等待者退出时才取消插件连接。
pub(crate) struct SearchProgress {
    pending: FuturesUnordered<BoxFuture<'static, PlatformSearch>>,
    pub(crate) platforms: Vec<String>,
    pub(crate) kind: SearchKind,
    _permit: Permit,
}

impl Stream for SearchProgress {
    type Item = PlatformSearch;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.pending).poll_next(cx)
    }
}

pub(crate) fn interleave<T: Clone>(lists: &[Vec<T>]) -> Vec<T> {
    let mut merged = Vec::new();
    for index in 0..lists.iter().map(Vec::len).max().unwrap_or(0) {
        for list in lists {
            if let Some(item) = list.get(index) {
                merged.push(item.clone());
            }
        }
    }
    merged
}

impl Catalog {
    pub(crate) async fn search_progress(
        &self,
        request: CatalogSearchRequest,
        kind: SearchKind,
    ) -> CatalogResult<SearchProgress> {
        request
            .validate()
            .map_err(|_| CatalogError::bad_request("搜索平台或页码无效"))?;
        let query = request.query.trim().to_owned();
        if query.len() > 1024
            || query.contains('\0')
            || request.limit > 100
            || request
                .platforms
                .as_ref()
                .is_some_and(|platforms| platforms.len() > 64)
        {
            return Err(CatalogError::bad_request("搜索词、页长或平台数量无效"));
        }
        let values = self.settings().await?;
        let limit = if request.limit == 0 {
            values.search_limit
        } else {
            request.limit
        }
        .min(if kind == SearchKind::Tracks { 100 } else { 50 });
        let mut platforms = request
            .platforms
            .unwrap_or_else(|| values.search_platforms(&self.0.platforms.ready()));
        let mut seen = HashSet::new();
        platforms.retain(|platform| seen.insert(platform.clone()));
        if platforms.is_empty() && !query.is_empty() {
            return Err(CatalogError::unavailable("没有启用的搜索平台"));
        }
        let permit = self.0.foreground.acquire().await?;
        let pending = FuturesUnordered::<BoxFuture<'static, PlatformSearch>>::new();
        if !query.is_empty() {
            for platform in &platforms {
                let catalog = self.clone();
                let platform = platform.clone();
                let query = query.clone();
                let ttl = Duration::from_secs(values.search_cache_ttl);
                pending.push(Box::pin(async move {
                    let result = catalog
                        .search_platform(
                            &platform,
                            &SearchRequest {
                                query,
                                page: request.page,
                                limit,
                            },
                            kind,
                            ttl,
                        )
                        .await;
                    PlatformSearch { platform, result }
                }));
            }
        } else {
            platforms.clear();
        }
        Ok(SearchProgress {
            pending,
            platforms,
            kind,
            _permit: permit,
        })
    }

    async fn search_platform(
        &self,
        platform: &str,
        request: &SearchRequest,
        kind: SearchKind,
        ttl: Duration,
    ) -> CatalogResult<Page<Value>> {
        match kind {
            SearchKind::Tracks => {
                page_values(self.search_track_page(platform, request, ttl).await?)
            }
            SearchKind::Artists => {
                let page = if self.supports(platform, lxsc_proto::PlatformCapability::SearchArtists)
                {
                    self.call(platform, Operation::SearchArtists, request, ttl)
                        .await?
                } else {
                    let tracks = self.search_track_page(platform, request, ttl).await?;
                    artists_from_tracks(&tracks, &request.query)
                };
                page_values(page)
            }
            SearchKind::Albums => {
                let page = if self.supports(platform, lxsc_proto::PlatformCapability::SearchAlbums)
                {
                    self.call(platform, Operation::SearchAlbums, request, ttl)
                        .await?
                } else {
                    let tracks = self.search_track_page(platform, request, ttl).await?;
                    albums_from_tracks(&tracks, &request.query)
                };
                page_values(page)
            }
        }
    }

    pub(super) async fn search_track_page(
        &self,
        platform: &str,
        request: &SearchRequest,
        ttl: Duration,
    ) -> CatalogResult<Page<Track>> {
        let page: Page<Track> = self
            .call(platform, Operation::SearchTracks, request, ttl)
            .await?;
        self.remember(&page.items).await?;
        Ok(page)
    }

    async fn collect_search(
        &self,
        request: CatalogSearchRequest,
        kind: SearchKind,
    ) -> CatalogResult<SearchPage<Value>> {
        let mut progress = self.search_progress(request, kind).await?;
        let order = progress.platforms.clone();
        let mut pages = HashMap::new();
        let mut errors = HashMap::new();
        let mut grace: Option<BoxFuture<'static, ()>> = None;
        loop {
            let result = tokio::select! {
                biased;
                _ = async {
                    match &mut grace {
                        Some(timer) => timer.await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    for platform in &order {
                        if !pages.contains_key(platform) && !errors.contains_key(platform) {
                            errors.insert(platform.clone(), CatalogError::timeout());
                        }
                    }
                    self.finish_search_in_background(progress);
                    break;
                }
                result = progress.next() => result,
            };
            let Some(result) = result else { break };
            match result.result {
                Ok(page) => {
                    if grace.is_none() && !page.items.is_empty() {
                        grace = Some(self.0.clock.sleep(SEARCH_GRACE));
                    }
                    pages.insert(result.platform, page);
                }
                Err(error) => {
                    errors.insert(result.platform, error);
                }
            }
        }
        if !order.is_empty() && pages.is_empty() {
            if let Some(error) = errors
                .values()
                .find(|error| error.protocol().code == lxsc_proto::ErrorCode::Busy)
            {
                return Err(error.clone());
            }
            return Err(order
                .iter()
                .rev()
                .find_map(|platform| errors.get(platform))
                .cloned()
                .unwrap_or_else(|| CatalogError::unavailable("全部搜索平台失败")));
        }
        let lists = order
            .iter()
            .map(|platform| {
                pages
                    .get(platform)
                    .map_or_else(Vec::new, |page| page.items.clone())
            })
            .collect::<Vec<_>>();
        let mut items = interleave(&lists);
        let before = items.len();
        if kind != SearchKind::Tracks {
            let mut seen = HashSet::new();
            items.retain(|item| {
                let key = if kind == SearchKind::Artists {
                    item["name"]
                        .as_str()
                        .unwrap_or_default()
                        .trim()
                        .to_lowercase()
                } else {
                    format!(
                        "{}|{}",
                        item["platform"].as_str().unwrap_or_default(),
                        item["id"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("{}|{}", item["name"], item["artist"]))
                    )
                };
                seen.insert(key)
            });
        }
        let total = if before == items.len() && errors.is_empty() {
            pages
                .values()
                .try_fold(0u64, |total, page| total.checked_add(page.total?))
        } else {
            None
        };
        Ok(SearchPage {
            page: Page {
                items,
                total,
                has_more: pages.values().any(|page| page.has_more),
            },
            failed: order
                .into_iter()
                .filter(|platform| errors.contains_key(platform))
                .collect(),
        })
    }

    /// 只在宽限到期时移交原等待者，不重发请求、不改变缓存最后等待者取消语义。
    fn finish_search_in_background(&self, progress: SearchProgress) {
        let SearchProgress {
            mut pending,
            _permit,
            ..
        } = progress;
        // 前台许可必须在移交时释放，后台名额用独立的、无排队信号量管理。
        drop(_permit);
        if pending.is_empty() || self.0.shutdown.is_cancelled() {
            return;
        }
        let Ok(permit) = self.0.search_background.clone().try_acquire_owned() else {
            tracing::debug!("搜索后台补全名额已满，取消本批未完成等待者");
            return;
        };
        let catalog = self.clone();
        let deadline = self.0.clock.sleep(BACKGROUND_SEARCH_DEADLINE);
        self.0.tasks.spawn(async move {
            let _permit = permit;
            tokio::select! {
                biased;
                _ = catalog.0.shutdown.cancelled() => {}
                _ = deadline => {}
                _ = async { while pending.next().await.is_some() {} } => {}
            }
            // 丢弃剩余等待者会按原规则取消工作；已完成调用已写入现有缓存。
        });
    }

    pub(crate) async fn search_tracks(
        &self,
        request: CatalogSearchRequest,
    ) -> CatalogResult<CatalogSearchTracksResponse> {
        let result = self.collect_search(request, SearchKind::Tracks).await?;
        let items = result
            .page
            .items
            .into_iter()
            .map(|item| {
                serde_json::from_value(item).map_err(|_| CatalogError::internal("搜索曲目缓存无效"))
            })
            .collect::<CatalogResult<Vec<Track>>>()?;
        // 慢平台不能吞掉早完成平台的写入窗口：非流式结果在整批交付时重新签发一小时。
        self.remember(&items).await?;
        Ok(CatalogSearchTracksResponse {
            items,
            failed: result.failed,
            has_more: Some(result.page.has_more),
        })
    }

    pub(crate) async fn search_artists(
        &self,
        request: CatalogSearchRequest,
    ) -> CatalogResult<SearchPage<ArtistRef>> {
        typed_page(self.collect_search(request, SearchKind::Artists).await?)
    }

    pub(crate) async fn search_albums(
        &self,
        request: CatalogSearchRequest,
    ) -> CatalogResult<SearchPage<AlbumRef>> {
        typed_page(self.collect_search(request, SearchKind::Albums).await?)
    }
}

fn page_values<T: Serialize>(page: Page<T>) -> CatalogResult<Page<Value>> {
    Ok(Page {
        items: page
            .items
            .into_iter()
            .map(|item| {
                serde_json::to_value(item).map_err(|_| CatalogError::internal("搜索项序列化失败"))
            })
            .collect::<CatalogResult<_>>()?,
        total: page.total,
        has_more: page.has_more,
    })
}

fn typed_page<T: serde::de::DeserializeOwned>(
    result: SearchPage<Value>,
) -> CatalogResult<SearchPage<T>> {
    Ok(SearchPage {
        page: Page {
            items: result
                .page
                .items
                .into_iter()
                .map(|item| {
                    serde_json::from_value(item)
                        .map_err(|_| CatalogError::internal("搜索引用缓存无效"))
                })
                .collect::<CatalogResult<_>>()?,
            total: result.page.total,
            has_more: result.page.has_more,
        },
        failed: result.failed,
    })
}

pub(super) fn artists_from_tracks(page: &Page<Track>, query: &str) -> Page<ArtistRef> {
    let query = query.trim().to_lowercase();
    let mut indexes = HashMap::<String, usize>::new();
    let mut albums = HashMap::<String, HashSet<String>>::new();
    let mut items = Vec::<ArtistRef>::new();
    let mut seen_tracks = HashSet::new();
    for track in &page.items {
        if !seen_tracks.insert(track.host_id()) {
            continue;
        }
        for artist in &track.artists {
            let name = artist.name.trim();
            let key = name.to_lowercase();
            if name.is_empty() || !key.contains(&query) {
                continue;
            }
            let index = *indexes.entry(key.clone()).or_insert_with(|| {
                items.push(ArtistRef {
                    platform: track.platform.clone(),
                    id: artist.id.clone(),
                    name: name.into(),
                    avatar: track.cover.clone(),
                    album_count: Some(0),
                });
                items.len() - 1
            });
            if let Some(album) = &track.album {
                albums
                    .entry(key)
                    .or_default()
                    .insert(album.id.clone().unwrap_or_else(|| album.name.clone()));
                items[index].album_count = Some(albums[&name.to_lowercase()].len() as u64);
            }
            if items[index].id.is_none() {
                items[index].id = artist.id.clone();
            }
        }
    }
    Page {
        items,
        total: None,
        has_more: page.has_more,
    }
}

pub(super) fn albums_from_tracks(page: &Page<Track>, query: &str) -> Page<AlbumRef> {
    let query = query.trim().to_lowercase();
    let mut indexes = HashMap::<String, usize>::new();
    let mut items = Vec::<AlbumRef>::new();
    let mut seen_tracks = HashSet::new();
    for track in &page.items {
        if !seen_tracks.insert(track.host_id()) {
            continue;
        }
        let Some(album) = &track.album else {
            continue;
        };
        if album.name.trim().is_empty() || !album.name.to_lowercase().contains(&query) {
            continue;
        }
        let key = album
            .id
            .clone()
            .unwrap_or_else(|| format!("{}|{}", album.name, track.artists[0].name));
        let index = *indexes.entry(key).or_insert_with(|| {
            let artist = &track.artists[0];
            items.push(AlbumRef {
                platform: track.platform.clone(),
                id: album.id.clone(),
                name: album.name.clone(),
                artist: artist.name.clone(),
                artist_id: artist.id.clone(),
                cover: track.cover.clone(),
                publish_time: None,
                track_count: Some(0),
            });
            items.len() - 1
        });
        items[index].track_count = Some(items[index].track_count.unwrap_or(0) + 1);
    }
    Page {
        items,
        total: None,
        has_more: page.has_more,
    }
}
