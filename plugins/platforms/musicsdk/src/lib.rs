//! 洛雪 musicSdk 五平台适配。只读取和归一化元数据，缓存与重试由宿主承担。

mod model;

use std::{collections::HashSet, sync::Arc, time::Duration};

use lxsc_jsrt::{
    CallGate, CallOptions, Callbacks, Environment, GateConfig, RuntimeOptions, Script,
};
use lxsc_plugin_sdk::{
    LogLevel, PlatformPlugin, PluginContext, PluginResult, async_trait,
    proto::{
        AlbumRef, ArtistRef, Empty, ErrorCode, Lyrics, Page, PicResponse, PluginError, Track,
        TrackMediaRequest, platform::*, validate_track_key,
    },
};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SDK_BUNDLE: &str = include_str!("../assets/sdk.bundle.js");
const PLATFORMS: [&str; 5] = ["wy", "tx", "kw", "kg", "mg"];

pub fn sort_options(platform: &str) -> Vec<SonglistOption> {
    let values: &[(&str, &str)] = match platform {
        "wy" => &[("hot", "最热")],
        "tx" => &[("5", "推荐"), ("2", "最新")],
        "kw" => &[("new", "最新"), ("hot", "最热")],
        "kg" => &[
            ("5", "推荐"),
            ("6", "最热"),
            ("7", "最新"),
            ("3", "热藏"),
            ("8", "飙升"),
        ],
        "mg" => &[("15127315", "推荐")],
        _ => &[],
    };
    values
        .iter()
        .map(|(id, name)| SonglistOption {
            id: (*id).into(),
            name: (*name).into(),
        })
        .collect()
}

const SEARCH_TIMEOUT: Duration = Duration::from_secs(15);
const DETAIL_TIMEOUT: Duration = Duration::from_secs(45);
const MEDIA_TIMEOUT: Duration = Duration::from_secs(8);

fn tag_option(value: &Value) -> Option<SonglistOption> {
    let id = value.get("id").and_then(|id| match id {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    })?;
    let name = value.get("name")?.as_str()?.trim();
    (!id.trim().is_empty() && !name.is_empty()).then(|| SonglistOption {
        id: id.trim().to_owned(),
        name: name.to_owned(),
    })
}

fn parse_songlist_tags(value: &Value, platform: &str) -> SonglistTagsResponse {
    let mut hot_tags = Vec::new();
    let mut hot_seen = HashSet::new();
    if let Some(items) = value.get("hotTag").and_then(Value::as_array) {
        for item in items.iter().filter_map(tag_option) {
            if hot_seen.insert(item.id.clone()) {
                hot_tags.push(item);
            }
        }
    }
    let mut categories = Vec::new();
    let mut category_seen = HashSet::new();
    if let Some(groups) = value.get("tags").and_then(Value::as_array) {
        for group in groups {
            let Some(name) = group
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(items) = group.get("list").and_then(Value::as_array) else {
                continue;
            };
            let mut seen = HashSet::new();
            let tags = items
                .iter()
                .filter_map(tag_option)
                .filter(|tag| seen.insert(tag.id.clone()))
                .collect::<Vec<_>>();
            if !tags.is_empty() && category_seen.insert(name.to_owned()) {
                categories.push(SonglistTagGroup {
                    name: name.to_owned(),
                    tags,
                });
            }
        }
    }
    let mut sorts = sort_options(platform);
    sorts.dedup_by(|left, right| left.id == right.id);
    SonglistTagsResponse {
        sorts,
        hot_tags,
        categories,
    }
}

/// 五个平台各自拥有一个常驻 QuickJS 专属线程；同平台的独立 Promise 可交错执行。
/// 环境按首次调用惰性加载，共用有界调用闸，不共用任何进行中的 Promise 或元数据缓存。
pub struct MusicSdk {
    environments: [OnceCell<Environment>; 5],
    gate: CallGate,
}

impl Default for MusicSdk {
    fn default() -> Self {
        Self {
            environments: std::array::from_fn(|_| OnceCell::new()),
            gate: CallGate::new(GateConfig {
                max_running: 10,
                max_queued: 32,
            })
            .unwrap(),
        }
    }
}

fn supports(platform: &str, capability: &str) -> bool {
    if !PLATFORMS.contains(&platform) {
        return false;
    }
    match capability {
        "search.artists" | "search.albums" => matches!(platform, "wy" | "tx"),
        "artist" | "artist.albums" => matches!(platform, "wy" | "tx" | "kg"),
        "search.tracks" | "track" | "boards" | "songlists" | "album" | "lyric" | "pic" => true,
        _ => false,
    }
}

impl MusicSdk {
    async fn operation(
        &self,
        ctx: &PluginContext,
        platform: &str,
        capability: &str,
        timeout: Duration,
    ) -> PluginResult<Operation> {
        if !supports(platform, capability) {
            return Err(PluginError::new(
                ErrorCode::Unsupported,
                "未知平台或该平台未实现此能力",
            ));
        }
        let index = PLATFORMS
            .iter()
            .position(|value| *value == platform)
            .unwrap();
        // 初始化、排队和后续多段 HTTP 共用一次调用的截止时间，不在每一步续期。
        let options = CallOptions::with_timeout(timeout);
        let environment = self.environments[index]
            .get_or_try_init(|| async {
                let log = ctx.clone();
                let label = platform.to_owned();
                let callbacks = Callbacks {
                    log: Some(Arc::new(move |level, message| {
                        let level = match level {
                            "error" => LogLevel::Error,
                            "warn" => LogLevel::Warn,
                            "debug" => LogLevel::Debug,
                            _ => LogLevel::Info,
                        };
                        log.log(level, format!("[musicSdk {label}] {message}"));
                    })),
                    ..Callbacks::default()
                };
                // PluginHttp 每次 HTTP 都读取最新 configure 快照；不能在此保存独立客户端。
                let environment = Environment::new(
                    ctx.http(),
                    RuntimeOptions {
                        name: format!("musicsdk-{platform}"),
                        gate: self.gate.clone(),
                        ..RuntimeOptions::default()
                    },
                    callbacks,
                )
                .await
                .map_err(model::map_error)?;
                environment
                    .load_scripts(
                        vec![Script::new("sdk.bundle.js", SDK_BUNDLE)],
                        options.clone(),
                        None,
                    )
                    .await
                    .map_err(model::map_error)?;
                Ok::<_, PluginError>(environment)
            })
            .await?
            .clone();
        Ok(Operation {
            environment,
            platform: platform.into(),
            options,
        })
    }
}

/// 不派生独立请求任务。SDK 的 guard_api 在收到更短的 deadline 或 Unix 断连时丢弃
/// 当前 future；Environment 内的 CancelGuard 随之取消 JS、Promise 续体、定时器和 HTTP。
struct Operation {
    environment: Environment,
    platform: String,
    options: CallOptions,
}

impl Operation {
    async fn call(&self, method: &str, args: Vec<Value>) -> PluginResult<Value> {
        self.environment
            .call(
                "__sdk_call",
                vec![
                    json!(format!("{}.{}", self.platform, method)),
                    Value::Array(args),
                ],
                self.options.clone(),
            )
            .await
            .map_err(model::map_error)
    }

    async fn search_tracks(&self, request: SearchRequest) -> PluginResult<Page<Track>> {
        validate_search(&request)?;
        if request.limit == 0 {
            return Ok(empty_page());
        }
        let value = self
            .call(
                "musicSearch.search",
                vec![
                    json!(request.query),
                    json!(request.page),
                    json!(request.limit),
                ],
            )
            .await?;
        let mut items = model::tracks(&self.platform, &value)?;
        // 云搜索的有效空页没有原始曲目。整页都未通过曲目校验时，避免缓存为空结果。
        if self.platform == "wy" && items.is_empty() && !model::list(&value)?.is_empty() {
            return Err(model::upstream("网易云搜索结果中没有有效曲目"));
        }
        items.truncate(request.limit as usize);
        model::page(items, &value, request.page, request.limit)
    }

    async fn track(&self, request: TrackRequest) -> PluginResult<Track> {
        if request.key == "0" || !validate_track_key(&request.key) {
            return Err(model::not_found("曲目键无效"));
        }
        let expected = if self.platform == "kg" {
            request.key.to_uppercase()
        } else {
            request.key.clone()
        };
        let value = self
            .environment
            .call(
                "__sdk_info",
                vec![json!(self.platform), json!(request.key)],
                self.options.clone(),
            )
            .await
            .map_err(model::map_error)?;
        if value.is_null() {
            return Err(model::not_found("找不到曲目"));
        }
        let track = model::track(&self.platform, &value)
            .ok_or_else(|| model::upstream("平台单曲信息没有合法的曲目键或名称"))?;
        if track.key != expected {
            return Err(model::upstream("平台返回了另一首曲目的信息"));
        }
        Ok(track)
    }

    async fn search_artists(&self, request: SearchRequest) -> PluginResult<Page<ArtistRef>> {
        validate_search(&request)?;
        if request.limit == 0 {
            return Ok(empty_page());
        }
        let value = self
            .call(
                "extendSearch.searchSinger",
                vec![
                    json!(request.query),
                    json!(request.page),
                    json!(request.limit),
                ],
            )
            .await?;
        let mut seen = HashSet::new();
        let items = model::list(&value)?
            .iter()
            .take(request.limit as usize)
            .filter_map(|value| model::artist(&self.platform, value))
            .filter(|artist| artist.id.as_ref().is_some_and(|id| seen.insert(id.clone())))
            .collect();
        model::page(items, &value, request.page, request.limit)
    }

    async fn search_albums(&self, request: SearchRequest) -> PluginResult<Page<AlbumRef>> {
        validate_search(&request)?;
        if request.limit == 0 {
            return Ok(empty_page());
        }
        let value = self
            .call(
                "extendSearch.searchAlbum",
                vec![
                    json!(request.query),
                    json!(request.page),
                    json!(request.limit),
                ],
            )
            .await?;
        let mut seen = HashSet::new();
        let items = model::list(&value)?
            .iter()
            .take(request.limit as usize)
            .filter_map(|value| model::album(&self.platform, value, None))
            .filter(|album| album.id.as_ref().is_some_and(|id| seen.insert(id.clone())))
            .collect();
        model::page(items, &value, request.page, request.limit)
    }

    async fn boards(&self, _request: Empty) -> PluginResult<BoardsResponse> {
        let value = self.call("leaderboard.getBoards", vec![]).await?;
        model::boards(&value, &self.platform)
    }

    async fn board_tracks(&self, request: IdPageRequest) -> PluginResult<BoardTracksResponse> {
        validate_id_page(&request)?;
        let whole = matches!(self.platform.as_str(), "wy" | "mg");
        let value = self
            .call(
                "leaderboard.getList",
                vec![
                    json!(request.id),
                    json!(if whole { 1 } else { request.page }),
                ],
            )
            .await?;
        check_page(&value, if whole { 1 } else { request.page })?;
        let page_size = if whole { 0 } else { model::page_size(&value)? };
        let items = if whole && request.page > 1 {
            vec![]
        } else {
            model::tracks(&self.platform, &value)?
        };
        let page = model::page(items, &value, request.page, page_size)?;
        Ok(BoardTracksResponse { page, page_size })
    }

    async fn songlist_tags(&self, _request: Empty) -> PluginResult<SonglistTagsResponse> {
        let value = self.call("songList.getTags", vec![]).await?;
        Ok(parse_songlist_tags(&value, &self.platform))
    }

    async fn songlists(&self, request: SonglistsRequest) -> PluginResult<SonglistsResponse> {
        validate_page(request.page)?;
        // 未指定排序时采用 SDK 的首个原生排序；不是把空串传给要求具体枚举的上游。
        let default_sort = match self.platform.as_str() {
            "wy" => "hot",
            "tx" | "kg" => "5",
            "kw" => "new",
            "mg" => "15127315",
            _ => unreachable!(),
        };
        let sort = request
            .sort_id
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default_sort.into());
        let value = self
            .call(
                "songList.getList",
                vec![
                    json!(sort),
                    json!(request.tag_id.unwrap_or_default()),
                    json!(request.page),
                ],
            )
            .await?;
        let mut seen = HashSet::new();
        let items = model::list(&value)?
            .iter()
            .filter_map(model::songlist_summary)
            .filter(|item| seen.insert(item.id.clone()))
            .collect();
        let limit = model::page_size(&value)?;
        model::page(items, &value, request.page, limit)
    }

    async fn songlist(&self, request: IdPageRequest) -> PluginResult<SonglistResponse> {
        validate_id_page(&request)?;
        let whole = self.platform == "tx";
        let mut args = vec![json!(request.id)];
        // QQ 的第二参数原本是重试次数，绝不是页码。
        if !whole {
            args.push(json!(request.page));
        }
        let value = self.call("songList.getListDetail", args).await?;
        let info = model::songlist_info(&value)?;
        let native_limit = model::page_size(&value)?;
        // 酷狗整包分支显式标记 limit=0，不能仅因第一页页长大就把真分页误判为整包。
        let whole = whole || self.platform == "kg" && native_limit == 0;
        check_page(&value, if whole { 1 } else { request.page })?;
        let page_size = if whole { 0 } else { native_limit };
        let items = if whole && request.page > 1 {
            vec![]
        } else {
            model::tracks(&self.platform, &value)?
        };
        let page = model::page(items, &value, request.page, page_size)?;
        Ok(SonglistResponse {
            page,
            info,
            page_size,
        })
    }

    async fn resolve_artist(&self, mut artist: ArtistRef) -> PluginResult<ArtistRef> {
        if artist.platform != self.platform {
            return Err(model::not_found("歌手所属平台不匹配"));
        }
        if artist
            .id
            .as_deref()
            .is_some_and(|id| !id.is_empty() && id != "0")
        {
            return Ok(artist);
        }
        let name = artist.name.trim();
        if name.is_empty() {
            return Err(model::not_found("歌手没有平台 ID 或名称"));
        }
        let value = if self.platform == "kg" {
            self.call("musicSearch.search", vec![json!(name), json!(1), json!(50)])
                .await?
        } else {
            self.call(
                "extendSearch.searchSinger",
                vec![json!(name), json!(1), json!(50)],
            )
            .await?
        };
        let resolved = if self.platform == "kg" {
            model::tracks(&self.platform, &value)?
                .into_iter()
                .find_map(|track| {
                    let first = track.artists.first()?;
                    (first.name.eq_ignore_ascii_case(name) && first.id.is_some()).then(|| {
                        ArtistRef {
                            platform: self.platform.clone(),
                            id: first.id.clone(),
                            name: first.name.clone(),
                            avatar: track.cover,
                            album_count: None,
                        }
                    })
                })
        } else {
            model::list(&value)?
                .iter()
                .filter_map(|value| model::artist(&self.platform, value))
                .find(|artist| artist.name.eq_ignore_ascii_case(name) && artist.id.is_some())
        };
        artist = resolved.ok_or_else(|| model::not_found("未找到精确匹配的歌手"))?;
        Ok(artist)
    }

    async fn artist(&self, request: ArtistRequest) -> PluginResult<ArtistResponse> {
        let artist = self.resolve_artist(request.artist).await?;
        let method = if self.platform == "kg" {
            "singer.getInfo"
        } else {
            "extendDetail.getArtistDetail"
        };
        let value = self.call(method, vec![json!(artist.id)]).await?;
        model::artist_detail(&self.platform, &value, artist)
    }

    async fn artist_albums(&self, request: ArtistAlbumsRequest) -> PluginResult<Page<AlbumRef>> {
        validate_page(request.page)?;
        if request.limit > 1000 {
            return Err(PluginError::new(
                ErrorCode::BadRequest,
                "歌手专辑页长不得超过 1000",
            ));
        }
        if request.limit == 0 {
            return Ok(empty_page());
        }
        let artist = self.resolve_artist(request.artist).await?;
        let method = if self.platform == "kg" {
            "singer.getAlbumList"
        } else {
            "extendDetail.getArtistAlbums"
        };
        let value = self
            .call(
                method,
                vec![json!(artist.id), json!(request.page), json!(request.limit)],
            )
            .await?;
        let mut seen = HashSet::new();
        let items = model::list(&value)?
            .iter()
            .take(request.limit as usize)
            .filter_map(|value| model::album(&self.platform, value, Some(&artist)))
            .filter(|album| album.id.as_ref().is_some_and(|id| seen.insert(id.clone())))
            .collect();
        model::page(items, &value, request.page, request.limit)
    }

    async fn album(&self, request: AlbumRequest) -> PluginResult<AlbumResponse> {
        let mut album = request.album;
        if album.platform != self.platform {
            return Err(model::not_found("专辑所属平台不匹配"));
        }
        let id = album
            .id
            .as_deref()
            .filter(|id| !id.is_empty() && *id != "0")
            .ok_or_else(|| model::not_found("专辑没有平台 ID"))?
            .to_owned();
        let method = match self.platform.as_str() {
            "wy" | "tx" => "extendDetail.getAlbumSongs",
            "kg" => "album.getAlbumDetail",
            "kw" => "album.getAlbumListDetail",
            "mg" => "album.getAlbumDetail",
            _ => unreachable!(),
        };
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        let mut first_total = None;
        let mut capacity = 0_u32;
        let mut raw_count = 0_u64;
        let mut seen_pages = HashSet::new();
        for page in 1..=100_u32 {
            let mut args = vec![json!(id)];
            if !matches!(self.platform.as_str(), "wy" | "tx") {
                args.push(json!(page));
            }
            if self.platform == "kg" {
                args.push(json!(200));
            }
            let value = self.call(method, args).await?;
            let total = model::total(&value)?;
            if page == 1 {
                first_total = total;
                if let Some(name) = model::field(&value["info"], &["name"])
                    .or_else(|| model::field(&value, &["name"]))
                {
                    album.name = name;
                }
                if let Some(author) = model::field(&value["info"], &["author"]) {
                    album.artist = author;
                }
                if let Some(cover) =
                    model::field(&value["info"], &["img"]).filter(|value| model::valid_url(value))
                {
                    album.cover = Some(cover);
                }
                album.publish_time =
                    model::publish_time(&value["publishTime"]).or(album.publish_time);
            } else if first_total != total {
                return Err(model::upstream("专辑在分页读取期间发生变化"));
            }
            check_page(&value, page)?;
            let raw_list = model::list(&value)?;
            let raw_len = raw_list.len();
            let whole = matches!(self.platform.as_str(), "wy" | "tx");
            if page == 1 && !whole {
                // 咪咕把 limit 错填为总数，固定使用首个原始页容量，不能随尾页缩小。
                capacity = if self.platform == "mg" {
                    raw_len as u32
                } else {
                    model::page_size(&value)?
                };
                if capacity == 0 && total.is_some_and(|total| total > 0) {
                    return Err(model::upstream("专辑分页容量为零但总数不为零"));
                }
            }
            let signature =
                serde_json::to_string(raw_list).map_err(|_| model::upstream("专辑分页无法编码"))?;
            if !raw_list.is_empty() && !seen_pages.insert(signature) {
                return Err(model::upstream("专辑返回重复的分页"));
            }
            raw_count = raw_count.saturating_add(raw_len as u64);
            items.extend(
                model::tracks(&self.platform, &value)?
                    .into_iter()
                    .filter(|track| seen.insert(track.key.clone())),
            );
            let complete = whole
                || capacity == 0
                || total.map_or(raw_len < capacity as usize, |total| raw_count >= total);
            if !complete && raw_len < capacity as usize {
                return Err(model::upstream("专辑在已知总数之前结束了分页"));
            }
            if complete {
                if items.is_empty() {
                    return Err(model::not_found("专辑没有可用曲目"));
                }
                if album.name.trim().is_empty() {
                    album.name = items[0]
                        .album
                        .as_ref()
                        .map(|album| album.name.clone())
                        .unwrap_or_default();
                }
                if album.artist.trim().is_empty() {
                    album.artist = items[0].artists[0].name.clone();
                }
                album.track_count = Some(items.len() as u64);
                return Ok(AlbumResponse { album, items });
            }
        }
        Err(model::upstream("专辑超过 100 页读取上限"))
    }

    async fn lyric(&self, request: TrackMediaRequest) -> PluginResult<Lyrics> {
        self.check_track(&request.track)?;
        let value = self
            .call("getLyric", vec![model::music_info(&request.track)?])
            .await?;
        model::lyrics(value)
    }

    async fn pic(&self, request: TrackMediaRequest) -> PluginResult<PicResponse> {
        self.check_track(&request.track)?;
        let value = self
            .call("getPic", vec![model::music_info(&request.track)?])
            .await?;
        model::pic(value)
    }

    fn check_track(&self, track: &Track) -> PluginResult<()> {
        if track.platform != self.platform {
            return Err(model::not_found("曲目所属平台不匹配"));
        }
        track
            .validate()
            .map_err(|_| model::not_found("曲目对象无效"))
    }
}

fn empty_page<T>() -> Page<T> {
    Page {
        items: vec![],
        total: None,
        has_more: false,
    }
}
fn validate_page(page: u32) -> PluginResult<()> {
    if page == 0 {
        Err(PluginError::new(ErrorCode::BadRequest, "页码从 1 开始"))
    } else {
        Ok(())
    }
}
fn validate_search(request: &SearchRequest) -> PluginResult<()> {
    validate_page(request.page)?;
    if request.limit > 1000 {
        return Err(PluginError::new(
            ErrorCode::BadRequest,
            "搜索页长不得超过 1000",
        ));
    }
    Ok(())
}
fn validate_id_page(request: &IdPageRequest) -> PluginResult<()> {
    validate_page(request.page)?;
    if request.id.trim().is_empty() || request.id == "0" {
        return Err(model::not_found("对象 ID 无效"));
    }
    Ok(())
}
fn check_page(value: &Value, page: u32) -> PluginResult<()> {
    if let Some(actual) = value.get("page").filter(|value| !value.is_null())
        && model::count(actual) != Some(u64::from(page))
    {
        return Err(model::upstream("平台返回了错误的页码"));
    }
    Ok(())
}

macro_rules! dispatch {
    ($(($method:ident, $capability:literal, $timeout:ident, $input:ty, $output:ty)),+ $(,)?) => {
        #[async_trait]
        impl PlatformPlugin for MusicSdk {
            $(async fn $method(&self, ctx: &PluginContext, platform: &str, request: $input) -> PluginResult<$output> {
                self.operation(ctx, platform, $capability, $timeout).await?.$method(request).await
            })+
        }
    };
}

dispatch!(
    (search_tracks, "search.tracks", SEARCH_TIMEOUT, SearchRequest, Page<Track>),
    (track, "track", DETAIL_TIMEOUT, TrackRequest, Track),
    (search_artists, "search.artists", SEARCH_TIMEOUT, SearchRequest, Page<ArtistRef>),
    (search_albums, "search.albums", SEARCH_TIMEOUT, SearchRequest, Page<AlbumRef>),
    (boards, "boards", DETAIL_TIMEOUT, Empty, BoardsResponse),
    (board_tracks, "boards", DETAIL_TIMEOUT, IdPageRequest, BoardTracksResponse),
    (songlist_tags, "songlists", DETAIL_TIMEOUT, Empty, SonglistTagsResponse),
    (songlists, "songlists", DETAIL_TIMEOUT, SonglistsRequest, SonglistsResponse),
    (songlist, "songlists", DETAIL_TIMEOUT, IdPageRequest, SonglistResponse),
    (artist, "artist", DETAIL_TIMEOUT, ArtistRequest, ArtistResponse),
    (artist_albums, "artist.albums", DETAIL_TIMEOUT, ArtistAlbumsRequest, Page<AlbumRef>),
    (album, "album", DETAIL_TIMEOUT, AlbumRequest, AlbumResponse),
    (lyric, "lyric", MEDIA_TIMEOUT, TrackMediaRequest, Lyrics),
    (pic, "pic", MEDIA_TIMEOUT, TrackMediaRequest, PicResponse),
);

#[test]
fn songlist_sort_options_match_each_platform_and_tag_payloads_are_normalized() {
    for (platform, expected) in [
        ("wy", vec![("hot", "最热")]),
        ("tx", vec![("5", "推荐"), ("2", "最新")]),
        ("kw", vec![("new", "最新"), ("hot", "最热")]),
        (
            "kg",
            vec![
                ("5", "推荐"),
                ("6", "最热"),
                ("7", "最新"),
                ("3", "热藏"),
                ("8", "飙升"),
            ],
        ),
        ("mg", vec![("15127315", "推荐")]),
    ] {
        let actual = sort_options(platform)
            .into_iter()
            .map(|item| (item.id, item.name))
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            expected
                .into_iter()
                .map(|(id, name)| (id.into(), name.into()))
                .collect::<Vec<_>>()
        );
    }
    let parsed = parse_songlist_tags(
        &json!({
            "hotTag":[{"id":12,"name":"热门"},{"id":"12","name":"重复"},{"id":"","name":"空 ID"},{"id":"x","name":" "}],
            "tags":[{"name":"语种","list":[{"id":7,"name":"华语"},{"id":"7","name":"重复"},{"id":"","name":"坏"}]},{"name":"空","list":[]}]
        }),
        "mg",
    );
    assert_eq!(
        parsed.hot_tags,
        vec![SonglistOption {
            id: "12".into(),
            name: "热门".into()
        }]
    );
    assert_eq!(
        parsed.categories,
        vec![SonglistTagGroup {
            name: "语种".into(),
            tags: vec![SonglistOption {
                id: "7".into(),
                name: "华语".into()
            }]
        }]
    );
    assert_eq!(parsed.sorts, sort_options("mg"));
    assert_eq!(
        parse_songlist_tags(&json!({}), "wy").hot_tags,
        Vec::<SonglistOption>::new()
    );
}

#[cfg(test)]
mod tests;
