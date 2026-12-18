//! 公开在线歌单、曲目 ID 文本与洛雪备份导入。解析不提前写长期曲目或歌单。

use std::io::Read as _;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use lxsc_proto::{
    ErrorCode, Quality, Track, TrackAlbum, TrackArtist,
    host::{Playlist, PlaylistsCreateRequest},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Library, LibraryError, Result, check_count, check_name, now_ms, subscriptions::parse_remote,
    unique,
};

pub(crate) const IMPORT_MAX_BYTES: usize = 32 * 1024 * 1024;
const INFLATE_MAX_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ImportRequest {
    pub(crate) platform: Option<String>,
    pub(crate) input: Option<String>,
    pub(crate) text: Option<String>,
    #[serde(rename = "dataB64")]
    pub(crate) data_b64: Option<String>,
    pub(crate) target_id: Option<String>,
    pub(crate) owner_id: Option<i64>,
    pub(crate) name: Option<String>,
    pub(crate) public: Option<bool>,
    pub(crate) indices: Option<Vec<usize>>,
    pub(crate) expected_revision: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImportResult {
    pub(crate) playlists: Vec<Playlist>,
    pub(crate) added: u32,
    pub(crate) skipped: u32,
}

pub(crate) struct ImportPlan {
    pub(crate) user_id: i64,
    pub(crate) target_id: Option<String>,
    pub(crate) expected: Option<u64>,
    pub(crate) lists: Vec<PlaylistsCreateRequest>,
}

struct ParsedList {
    name: String,
    ids: Vec<String>,
    tracks: Vec<Track>,
    skipped: u32,
}

impl Library {
    pub(super) async fn remember_imported(&self, mut tracks: Vec<Track>) -> Result<()> {
        for track in &mut tracks {
            track.id = Some(track.host_id());
            if track.extra.is_none() || track.validate().is_err() || track.name.trim().is_empty() {
                return Err(LibraryError::bad_request(
                    "导入曲目缺少可用元数据或平台附带数据",
                ));
            }
        }
        self.0
            .db
            .cache_catalog_tracks(tracks, now_ms())
            .await
            .map_err(LibraryError::database)
    }
    pub(crate) async fn import(&self, user_id: i64, input: ImportRequest) -> Result<ImportResult> {
        let actor = self.0.auth.user(user_id).await?;
        let target_owner = if let Some(id) = &input.target_id {
            let current = self.editable(user_id, id).await?;
            if input
                .expected_revision
                .is_some_and(|expected| expected != current.revision)
            {
                return Err(LibraryError::conflict());
            }
            user_id
        } else if let Some(owner_id) = input.owner_id {
            if owner_id <= 0 {
                return Err(LibraryError::bad_request("用户 ID 必须是正整数"));
            }
            if owner_id != user_id {
                if !actor.is_admin {
                    return Err(LibraryError::forbidden());
                }
                self.0.auth.user(owner_id).await?;
            }
            owner_id
        } else {
            user_id
        };
        let count = usize::from(input.input.is_some())
            + usize::from(input.text.is_some())
            + usize::from(input.data_b64.is_some());
        if count != 1 {
            return Err(LibraryError::bad_request(
                "导入须且只能提供 input、text、dataB64 中的一种",
            ));
        }
        let mut parsed = if let Some(remote_input) = &input.input {
            let (platform, id) = parse_remote(input.platform.as_deref(), remote_input)?;
            let remote = self.fetch_remote(&platform, &id).await?;
            vec![ParsedList {
                name: remote.name,
                ids: remote.tracks.iter().map(Track::host_id).collect(),
                tracks: remote.tracks,
                skipped: remote.skipped,
            }]
        } else {
            let text = input.text.clone();
            let encoded = input.data_b64.clone();
            tokio::task::spawn_blocking(move || {
                let bytes = if let Some(text) = text {
                    text.into_bytes()
                } else {
                    let encoded = encoded.unwrap_or_default();
                    let length = lxsc_proto::base64_decoded_len(&encoded)
                        .ok_or_else(|| LibraryError::bad_request("导入文件不是标准 Base64"))?;
                    if length > IMPORT_MAX_BYTES {
                        return Err(LibraryError::new(
                            ErrorCode::LimitExceeded,
                            "导入文件不得超过 32 MiB",
                        ));
                    }
                    STANDARD
                        .decode(encoded)
                        .map_err(|_| LibraryError::bad_request("导入文件不是标准 Base64"))?
                };
                parse_file(&bytes)
            })
            .await
            .map_err(|_| LibraryError::new(ErrorCode::Internal, "导入解析任务失败"))??
        };
        if let Some(indices) = &input.indices {
            if indices.is_empty()
                || indices.iter().any(|index| *index >= parsed.len())
                || indices
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    != indices.len()
            {
                return Err(LibraryError::bad_request(
                    "indices 必须是非空、不重复且存在的列表索引",
                ));
            }
            let selected: std::collections::HashSet<_> = indices.iter().copied().collect();
            parsed = parsed
                .into_iter()
                .enumerate()
                .filter(|(index, _)| selected.contains(index))
                .map(|(_, list)| list)
                .collect();
        }
        let mut lists = Vec::new();
        let mut all_tracks = Vec::new();
        let mut skipped = 0u32;
        let public = input
            .public
            .unwrap_or(self.0.settings.snapshot().public_playlists);
        for list in parsed {
            let ids = unique(list.ids);
            if ids.is_empty() {
                return Err(LibraryError::bad_request("所选列表没有可导入的曲目"));
            }
            check_count(&ids)?;
            let name = if input.target_id.is_some() {
                String::new()
            } else if let Some(custom) = input.name.as_deref() {
                check_name(custom)?
            } else {
                normalize_imported_name(&list.name)
            };
            lists.push(PlaylistsCreateRequest {
                user_id: target_owner,
                name,
                comment: Some("由宿主导入".into()),
                public: Some(public),
                track_ids: Some(ids),
                cover_id: None,
            });
            all_tracks.extend(list.tracks);
            skipped = skipped.saturating_add(list.skipped);
        }
        let ids = unique(
            lists
                .iter()
                .flat_map(|list| list.track_ids.as_deref().unwrap_or_default())
                .cloned(),
        );
        if ids.len() > 10_000 {
            return Err(LibraryError::new(
                ErrorCode::LimitExceeded,
                "一次导入最多一万首不同曲目",
            ));
        }
        self.remember_imported(all_tracks).await?;
        let prepared = self.0.catalog.prepare_tracks(&ids).await?;
        let plan = ImportPlan {
            user_id,
            target_id: input.target_id,
            expected: input.expected_revision,
            lists,
        };
        let mut result = self
            .0
            .db
            .library_import(plan, prepared)
            .await
            .map_err(LibraryError::database)?;
        result.skipped = skipped;
        Ok(result)
    }
}

fn normalize_imported_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let shortened: String = cleaned.trim().chars().take(100).collect();
    let name = shortened.trim();
    if name.is_empty() {
        "导入歌单".into()
    } else {
        name.into()
    }
}

fn parse_file(bytes: &[u8]) -> Result<Vec<ParsedList>> {
    if bytes.is_empty() {
        return Err(LibraryError::bad_request("导入文件不能为空"));
    }
    if bytes.len() > IMPORT_MAX_BYTES {
        return Err(LibraryError::new(
            ErrorCode::LimitExceeded,
            "导入文件不得超过 32 MiB",
        ));
    }
    let inflated;
    let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
        let decoder = flate2::read::GzDecoder::new(bytes);
        let mut bounded = decoder.take((INFLATE_MAX_BYTES + 1) as u64);
        let mut data = Vec::new();
        bounded
            .read_to_end(&mut data)
            .map_err(|_| LibraryError::bad_request("洛雪备份解压失败"))?;
        if data.len() > INFLATE_MAX_BYTES {
            return Err(LibraryError::new(
                ErrorCode::LimitExceeded,
                "洛雪备份解压后不得超过 128 MiB",
            ));
        }
        inflated = data;
        inflated.as_slice()
    } else {
        bytes
    };
    let text = std::str::from_utf8(bytes)
        .map_err(|_| LibraryError::bad_request("导入文本必须是 UTF-8"))?
        .trim_start_matches('\u{feff}')
        .trim();
    if !text.starts_with(['{', '[']) {
        let ids = text
            .split(|ch: char| ch.is_whitespace() || ch == ',')
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        return Ok(vec![ParsedList {
            name: "导入歌单".into(),
            ids,
            tracks: Vec::new(),
            skipped: 0,
        }]);
    }
    let root: Value =
        serde_json::from_str(text).map_err(|_| LibraryError::bad_request("导入 JSON 无效"))?;
    if let Some(ids) = root.get("trackIds") {
        return Ok(vec![ParsedList {
            name: root["name"].as_str().unwrap_or("导入歌单").into(),
            ids: serde_json::from_value(ids.clone())
                .map_err(|_| LibraryError::bad_request("trackIds 必须是字符串列表"))?,
            tracks: Vec::new(),
            skipped: 0,
        }]);
    }
    if root.is_array() || root.get("tracks").is_some() {
        let tracks: Vec<Track> =
            serde_json::from_value(root.get("tracks").unwrap_or(&root).clone())
                .map_err(|_| LibraryError::bad_request("tracks 必须包含完整的协议曲目对象"))?;
        return Ok(vec![ParsedList {
            name: root["name"].as_str().unwrap_or("导入歌单").into(),
            ids: tracks.iter().map(Track::host_id).collect(),
            tracks,
            skipped: 0,
        }]);
    }
    let kind = root["type"].as_str().unwrap_or_default();
    if !["", "playList_v2", "playList", "allData", "allData_v2"].contains(&kind) {
        return Err(LibraryError::bad_request("不支持的洛雪备份类型"));
    }
    let data = root
        .get("data")
        .ok_or_else(|| LibraryError::bad_request("洛雪备份缺少 data"))?;
    let mut raw = Vec::new();
    if let Some(lists) = data.as_array() {
        raw.extend(lists.iter().cloned());
    } else if let Some(object) = data.as_object() {
        for (key, default_id) in [("defaultList", "default"), ("loveList", "love")] {
            if let Some(list) = object.get(key) {
                let mut list = list.clone();
                if let Some(object) = list.as_object_mut() {
                    object.entry("id").or_insert(json!(default_id));
                }
                raw.push(list);
            }
        }
        for key in ["userList", "playList"] {
            if let Some(lists) = object.get(key).and_then(Value::as_array) {
                raw.extend(lists.iter().cloned());
            }
        }
    }
    if raw.is_empty() || raw.len() > 100 {
        return Err(LibraryError::bad_request("洛雪备份必须包含 1–100 个列表"));
    }
    raw.into_iter()
        .enumerate()
        .map(|(index, list)| {
            let songs = list["list"]
                .as_array()
                .ok_or_else(|| LibraryError::bad_request("洛雪歌单缺少 list 数组"))?;
            let name = match list["name"].as_str().unwrap_or_default() {
                "list__name_default" => "默认列表".into(),
                "list__name_love" => "我的收藏".into(),
                "list__name_temp" => "临时列表".into(),
                name if !name.trim().is_empty() => name.trim().into(),
                _ => match list["id"].as_str() {
                    Some("default") => "默认列表".into(),
                    Some("love") => "我的收藏".into(),
                    _ => format!("导入列表 {}", index + 1),
                },
            };
            let mut tracks = Vec::new();
            let mut skipped = 0;
            for song in songs {
                if let Some(track) = lx_track(song) {
                    tracks.push(track);
                } else {
                    skipped += 1;
                }
            }
            Ok(ParsedList {
                name,
                ids: tracks.iter().map(Track::host_id).collect(),
                tracks,
                skipped,
            })
        })
        .collect()
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Number(value) => value.to_string(),
        _ => String::new(),
    }
}
fn interval_ms(value: &Value) -> u64 {
    let text = scalar(value);
    text.split(':')
        .try_fold(0u64, |seconds, part| {
            seconds
                .checked_mul(60)?
                .checked_add(part.parse::<u64>().ok()?)
        })
        .unwrap_or(0)
        .saturating_mul(1000)
}
/// 洛雪 v2 的 meta 回填为旧扁平 musicInfo，平台私有字段原样进入 extra。
fn lx_track(song: &Value) -> Option<Track> {
    let platform = song["source"].as_str()?;
    if !["wy", "tx", "kw", "kg", "mg"].contains(&platform) {
        return None;
    }
    let mut flat = song.as_object()?.clone();
    if let Some(meta) = song.get("meta").and_then(Value::as_object) {
        flat.remove("meta");
        for (from, to) in [
            ("songId", "songmid"),
            ("albumId", "albumId"),
            ("albumName", "albumName"),
            ("picUrl", "img"),
            ("qualitys", "types"),
            ("_qualitys", "_types"),
            ("hash", "hash"),
            ("strMediaMid", "strMediaMid"),
            ("albumMid", "albumMid"),
            ("copyrightId", "copyrightId"),
            ("lrcUrl", "lrcUrl"),
            ("mrcUrl", "mrcUrl"),
            ("trcUrl", "trcUrl"),
        ] {
            if let Some(value) = meta.get(from) {
                flat.insert(to.into(), value.clone());
            }
        }
        if platform == "tx"
            && let Some(value) = meta.get("id")
        {
            flat.insert("songId".into(), value.clone());
        }
        flat.entry("typeUrl").or_insert(json!({}));
    }
    let flat = Value::Object(flat);
    let key = if platform == "kg" && !scalar(&flat["hash"]).is_empty() {
        scalar(&flat["hash"]).to_uppercase()
    } else {
        scalar(&flat["songmid"])
    };
    let name = scalar(&flat["name"]);
    let singer = scalar(&flat["singer"]);
    if name.trim().is_empty() || key.is_empty() || key == "0" {
        return None;
    }
    let artists = singer
        .split(['、', '/', '&', ','])
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| TrackArtist {
            name: name.into(),
            id: None,
        })
        .collect::<Vec<_>>();
    let artists = if artists.is_empty() {
        vec![TrackArtist {
            name: "未知歌手".into(),
            id: None,
        }]
    } else {
        artists
    };
    let album_name = scalar(&flat["albumName"]);
    let album_id = scalar(&flat["albumId"]);
    let cover = scalar(&flat["img"]);
    let duration_ms = flat["_interval"]
        .as_f64()
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0 && *seconds < 86_400.0)
        .map(|seconds| (seconds * 1000.0) as u64)
        .unwrap_or_else(|| interval_ms(&flat["interval"]));
    let mut qualities = Vec::new();
    if let Some(types) = flat["types"].as_array() {
        for quality in types {
            if let Ok(quality) = serde_json::from_value::<Quality>(quality["type"].clone())
                && !qualities.contains(&quality)
            {
                qualities.push(quality);
            }
        }
    }
    if qualities.is_empty()
        && let Some(types) = flat["_types"].as_object()
    {
        for key in types.keys() {
            if let Ok(quality) = serde_json::from_value::<Quality>(json!(key)) {
                qualities.push(quality);
            }
        }
    }
    let mut track = Track {
        id: None,
        platform: platform.into(),
        key,
        name,
        artists,
        album: (!album_name.is_empty()).then_some(TrackAlbum {
            name: album_name,
            id: (!album_id.is_empty() && album_id != "0").then_some(album_id),
        }),
        duration_ms,
        cover: (!cover.is_empty()).then_some(cover),
        qualities,
        extra: Some(flat),
    };
    track.id = Some(track.host_id());
    track.validate().ok()?;
    Some(track)
}
