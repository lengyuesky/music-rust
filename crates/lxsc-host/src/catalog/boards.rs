//! 完整榜单、可见性、快照回放与有界预热。中间页永远不缓存为整榜。

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::atomic::Ordering,
    time::Duration,
};

use futures_util::{StreamExt, TryStreamExt, stream};
use lxsc_proto::{
    Track,
    host::{Board, CatalogBoardResponse, CatalogBoardsResponse},
    platform::{BoardTracksResponse, BoardsResponse, IdPageRequest},
};

use crate::db::BoardSnapshot;

use super::{
    Catalog, CatalogError, CatalogResult,
    backend::{Operation, empty_input},
    cache::{Fetched, Policy},
    ids::{board_id, parse_board_id},
    search::interleave,
};

const FRESH: Duration = Duration::from_secs(1800);
const LOAD_BUDGET: Duration = Duration::from_secs(45);
const COOLDOWN_MS: i64 = 60_000;

#[derive(Default)]
pub(super) struct WarmState {
    refreshing: HashSet<String>,
    pub(super) failures: HashMap<String, i64>,
}

fn full_key(id: &str) -> String {
    format!("board/full/{id}")
}

fn snapshot_board(snapshot: &BoardSnapshot) -> CatalogResult<Board> {
    let platform = parse_board_id(&snapshot.board_id)?.platform.to_owned();
    Ok(Board {
        id: snapshot.board_id.clone(),
        platform,
        name: snapshot.name.clone(),
        track_count: snapshot.track_ids.len() as u64,
        duration_ms: snapshot.duration_ms,
        updated_at: snapshot.updated_at,
    })
}

impl Catalog {
    /// 宿主启动后延迟 20 秒扫描，6 分钟后补扫；目录请求也会补齐尚无快照的榜单。
    pub(crate) fn start(&self) {
        if self.0.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let catalog = self.clone();
        self.0.tasks.spawn(async move {
            for delay in [Duration::from_secs(20), Duration::from_secs(360)] {
                tokio::select! { _ = catalog.0.shutdown.cancelled() => return, _ = tokio::time::sleep(delay) => {} }
                if let Err(error) = catalog.boards_inner(None, true).await { tracing::debug!(%error, "榜单启动预热扫描失败"); }
            }
        });
    }

    pub(crate) async fn boards(
        &self,
        platform: Option<&str>,
    ) -> CatalogResult<CatalogBoardsResponse> {
        if platform.is_some_and(|platform| !lxsc_proto::validate_platform_id(platform)) {
            return Err(CatalogError::bad_request("榜单平台格式无效"));
        }
        let _permit = self.0.foreground.acquire().await?;
        self.boards_inner(platform, true).await
    }

    async fn boards_inner(
        &self,
        platform: Option<&str>,
        warm: bool,
    ) -> CatalogResult<CatalogBoardsResponse> {
        let settings = self.settings().await?;
        if !settings.show_boards {
            return Ok(CatalogBoardsResponse { items: Vec::new() });
        }
        let ready = self.0.platforms.ready();
        let mut order = settings.board_platforms(&ready);
        if let Some(platform) = platform {
            order.retain(|candidate| candidate == platform);
        }
        let snapshots = self
            .0
            .db
            .board_snapshots_at(self.0.clock.now_ms())
            .await
            .map_err(CatalogError::database)?;
        let snapshots = snapshots
            .into_iter()
            .filter(|snapshot| !snapshot.track_ids.is_empty())
            .map(|snapshot| (snapshot.board_id.clone(), snapshot))
            .collect::<HashMap<_, _>>();
        let mut lists = Vec::new();
        let mut failures = Vec::new();
        let mut succeeded = false;
        let calls = stream::iter(order.iter().cloned().map(|platform| {
            let catalog = self.clone();
            async move {
                let result = if catalog.supports(&platform, lxsc_proto::PlatformCapability::Boards)
                {
                    catalog
                        .call::<_, BoardsResponse>(
                            &platform,
                            Operation::Boards,
                            &empty_input(),
                            FRESH,
                        )
                        .await
                } else {
                    Ok(BoardsResponse { items: Vec::new() })
                };
                (platform, result)
            }
        }))
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await;
        let mut results = HashMap::new();
        for (platform, result) in calls {
            results.insert(platform, result);
        }
        for platform in &order {
            let mut boards = Vec::new();
            match results.remove(platform).expect("每个平台都有一个结果") {
                Ok(result) => {
                    succeeded = true;
                    let mut seen = HashSet::new();
                    for reference in result.items {
                        if !settings.board_visible(platform, &reference.id) {
                            continue;
                        }
                        let id = board_id(platform, &reference.id)?;
                        if !seen.insert(id.clone()) {
                            continue;
                        }
                        let board = if let Some(snapshot) = snapshots.get(&id) {
                            let mut board = snapshot_board(snapshot)?;
                            board.name = reference.name;
                            board
                        } else {
                            // 沿用 Go 的可打开入口占位；updatedAt=0 表示从未取得完整快照，不冒充真实数量。
                            Board {
                                id,
                                platform: platform.clone(),
                                name: reference.name,
                                track_count: 1,
                                duration_ms: 0,
                                updated_at: 0,
                            }
                        };
                        boards.push(board);
                    }
                }
                Err(error) => {
                    failures.push(error);
                    // 目录失败时仍可展示七天内已有的完整快照，但不伪造新榜单。
                    for snapshot in snapshots.values() {
                        let parsed = parse_board_id(&snapshot.board_id)?;
                        if parsed.platform == platform
                            && settings.board_visible(platform, parsed.key)
                        {
                            boards.push(snapshot_board(snapshot)?);
                        }
                    }
                    boards.sort_by(|a, b| a.id.cmp(&b.id));
                }
            }
            lists.push(boards);
        }
        let items = lists.into_iter().flatten().collect::<Vec<_>>();
        if !order.is_empty() && !succeeded && items.is_empty() {
            return Err(failures
                .pop()
                .unwrap_or_else(|| CatalogError::unavailable("全部榜单平台失败")));
        }
        if warm && self.0.started.load(Ordering::Acquire) {
            let groups = order
                .iter()
                .map(|platform| {
                    items
                        .iter()
                        .filter(|board| &board.platform == platform)
                        .cloned()
                        .collect()
                })
                .collect::<Vec<Vec<Board>>>();
            for board in interleave(&groups) {
                if !snapshots.contains_key(&board.id)
                    && self.0.cache.peek(&full_key(&board.id)).is_none()
                {
                    self.refresh_detached(board);
                }
            }
        }
        Ok(CatalogBoardsResponse { items })
    }

    pub(crate) async fn board(&self, id: &str) -> CatalogResult<CatalogBoardResponse> {
        let parsed = parse_board_id(id)?;
        let settings = self.settings().await?;
        if !settings.show_boards
            || !settings.board_visible(parsed.platform, parsed.key)
            || (settings.board_sources_configured
                && !settings
                    .board_sources
                    .iter()
                    .any(|platform| platform == parsed.platform))
        {
            return Err(CatalogError::not_found("榜单不存在或已被管理员隐藏"));
        }
        let _permit = self.0.foreground.acquire().await?;
        if let Some(Ok(value)) = self.0.cache.peek(&full_key(id)) {
            let result: CatalogBoardResponse = serde_json::from_value(value)
                .map_err(|_| CatalogError::internal("榜单缓存无效"))?;
            self.remember(&result.items).await?;
            return Ok(result);
        }
        if let Some((snapshot, items)) = self
            .0
            .db
            .board_snapshot_tracks(id, self.0.clock.now_ms())
            .await
            .map_err(CatalogError::database)?
        {
            let board = snapshot_board(&snapshot)?;
            self.refresh_detached(board.clone());
            self.remember(&items).await?;
            return Ok(CatalogBoardResponse { board, items });
        }
        self.load_board(id, None, false).await
    }

    async fn load_board(
        &self,
        id: &str,
        name: Option<String>,
        background: bool,
    ) -> CatalogResult<CatalogBoardResponse> {
        let parsed = parse_board_id(id)?;
        let (platform, raw_id, id) = (
            parsed.platform.to_owned(),
            parsed.key.to_owned(),
            id.to_owned(),
        );
        let key = full_key(&id);
        let catalog = self.clone();
        let value = self
            .0
            .cache
            .load(
                key,
                Policy {
                    ttl: FRESH,
                    failures: false,
                    keep_alive: true,
                    deadline: LOAD_BUDGET,
                },
                move || async move {
                    // 每次完整刷新也读取目录名称（通常命中目录缓存），否则旧快照的名称会永久续存。
                    let list: CatalogResult<BoardsResponse> = catalog
                        .call(&platform, Operation::Boards, &empty_input(), FRESH)
                        .await;
                    let name = match list {
                        Ok(list) => list
                            .items
                            .into_iter()
                            .find(|board| board.id == raw_id)
                            .map(|board| board.name)
                            .or(name)
                            .ok_or_else(|| CatalogError::not_found("平台没有此榜单"))?,
                        Err(error) => match name {
                            Some(name) => name,
                            None => return Err(error),
                        },
                    };
                    let items = catalog
                        .fetch_full_board(&platform, &raw_id, background)
                        .await?;
                    if items.is_empty() {
                        return Err(CatalogError::unavailable("榜单暂时未返回歌曲，请稍后重试"));
                    }
                    let snapshot = catalog
                        .0
                        .db
                        .put_board_snapshot(id, name, items.clone(), catalog.0.clock.now_ms())
                        .await
                        .map_err(CatalogError::database)?;
                    let result = CatalogBoardResponse {
                        board: snapshot_board(&snapshot)?,
                        items,
                    };
                    let value = serde_json::to_value(result)
                        .map_err(|_| CatalogError::internal("整榜序列化失败"))?;
                    Ok(Fetched::cached(value))
                },
            )
            .await?;
        let result: CatalogBoardResponse =
            serde_json::from_value(value).map_err(|_| CatalogError::internal("整榜缓存无效"))?;
        self.remember(&result.items).await?;
        Ok(result)
    }

    fn refresh_detached(&self, board: Board) {
        if self.0.shutdown.is_cancelled() {
            return;
        }
        let mut warm = self.0.warm.lock().unwrap();
        let now = self.0.clock.now_ms();
        warm.failures
            .retain(|_, at| now.saturating_sub(*at) < COOLDOWN_MS);
        if warm.refreshing.contains(&board.id) || warm.failures.contains_key(&board.id) {
            return;
        }
        let Ok(reserved) = self.0.board_background.reserve() else {
            return;
        };
        warm.refreshing.insert(board.id.clone());
        let catalog = self.clone();
        self.0.tasks.spawn(async move {
            let result = tokio::select! {
                _ = catalog.0.shutdown.cancelled() => None,
                result = async {
                    let _background = reserved.wait_for(LOAD_BUDGET).await?;
                    // 用户搜索/目录请求正在排队时让出启动机会，已开始的整榜继续读完。
                    tokio::time::timeout(LOAD_BUDGET, async {
                        while !catalog.0.foreground.idle() {
                            tokio::select! { _ = catalog.0.shutdown.cancelled() => return Err(CatalogError::cancelled()), _ = tokio::time::sleep(Duration::from_millis(50)) => {} }
                        }
                        Ok(())
                    }).await.map_err(|_| CatalogError::busy())??;
                    catalog.load_board(&board.id, Some(board.name.clone()), true).await.map(|_| ())
                } => Some(result),
            };
            let mut warm = catalog.0.warm.lock().unwrap();
            warm.refreshing.remove(&board.id);
            if let Some(Err(error)) = result {
                if !catalog.0.shutdown.is_cancelled() && error.protocol().code != lxsc_proto::ErrorCode::Busy {
                    warm.failures.insert(board.id, catalog.0.clock.now_ms());
                }
                tracing::debug!(%error, "榜单后台刷新失败，保留旧快照");
            }
        });
    }

    async fn board_page(
        &self,
        platform: &str,
        id: &str,
        page: u32,
    ) -> CatalogResult<BoardTracksResponse> {
        // 只合并在途请求与缓存失败；页成功不缓存，重试从第一页的新快照开始。
        self.call(
            platform,
            Operation::BoardTracks,
            &IdPageRequest {
                id: id.into(),
                page,
            },
            Duration::ZERO,
        )
        .await
    }

    async fn fetch_full_board(
        &self,
        platform: &str,
        id: &str,
        background: bool,
    ) -> CatalogResult<Vec<Track>> {
        let first = self.board_page(platform, id, 1).await?;
        let mut accumulator = BoardAccumulator::default();
        accumulator.add(1, first)?;
        if accumulator.complete {
            return Ok(accumulator.items);
        }
        if !background && let Some(pages) = accumulator.parallel_pages() {
            let fetched = stream::iter(2..=pages)
                .map(|page| async move {
                    Ok::<_, CatalogError>((page, self.board_page(platform, id, page).await?))
                })
                .buffer_unordered(4)
                .try_collect::<BTreeMap<_, _>>()
                .await?;
            for (page, response) in fetched {
                accumulator.add(page, response)?;
                if accumulator.complete {
                    return Ok(accumulator.items);
                }
            }
        }
        for page in accumulator.last_page + 1..=10_000 {
            accumulator.add(page, self.board_page(platform, id, page).await?)?;
            if accumulator.complete {
                return Ok(accumulator.items);
            }
        }
        Err(CatalogError::new(
            lxsc_proto::ErrorCode::LimitExceeded,
            "榜单分页过多",
        ))
    }
}

#[derive(Default)]
pub(super) struct BoardAccumulator {
    pub(super) items: Vec<Track>,
    seen: HashSet<String>,
    total: Option<u64>,
    offset: u64,
    page_size: u32,
    last_page: u32,
    pub(super) complete: bool,
}

impl BoardAccumulator {
    pub(super) fn add(&mut self, page: u32, response: BoardTracksResponse) -> CatalogResult<()> {
        if page != self.last_page + 1 {
            return Err(CatalogError::upstream("榜单分页顺序无效"));
        }
        if page == 1 {
            self.total = response.page.total;
            self.page_size = response.page_size;
        } else if self.total.is_some() && response.page.total != self.total {
            return Err(CatalogError::upstream("榜单在读取期间发生变化，请重试"));
        }
        if self.total == Some(0) && !response.page.items.is_empty() {
            return Err(CatalogError::upstream("榜单总数与曲目不一致"));
        }
        if response.page.items.is_empty()
            && (self.total.is_some_and(|total| total > self.offset) || response.page.has_more)
        {
            return Err(CatalogError::upstream("平台提前返回空页，榜单不完整"));
        }
        let count = response.page.items.len();
        let mut added = false;
        for track in response.page.items {
            if self.seen.insert(track.host_id()) {
                self.items.push(track);
                added = true;
            }
        }
        if page > 1 && count > 0 && !added {
            return Err(CatalogError::upstream("平台重复返回榜单页"));
        }
        self.offset = self
            .offset
            .saturating_add(u64::from(response.page_size).max(count as u64));
        self.complete = if response.page_size == 0 {
            if response.page.has_more {
                return Err(CatalogError::upstream("一次给全的榜单却声明还有下一页"));
            }
            true
        } else if let Some(total) = self.total {
            self.offset >= total
        } else {
            !response.page.has_more
        };
        self.last_page = page;
        Ok(())
    }

    fn parallel_pages(&self) -> Option<u32> {
        if self.complete || self.page_size == 0 {
            return None;
        }
        let total = self.total?;
        let pages = total.div_ceil(u64::from(self.page_size));
        (2..=64).contains(&pages).then_some(pages as u32)
    }
}
