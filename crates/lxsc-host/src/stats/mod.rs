//! 播放上报、幂等网页进度与听歌统计。元数据和历史/会话/每日统计同事务提交。

pub(crate) mod date;
#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, sync::Arc};

use lxsc_proto::{ArtistRef, ErrorCode, PluginError, Track, host::*};
use serde::{Deserialize, Serialize};

use crate::{
    auth::AuthService,
    catalog::{Catalog, CatalogError},
    db::{Db, now_ms},
    library::LibraryError,
};

pub(crate) type Result<T> = std::result::Result<T, StatsError>;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct StatsError(pub(crate) PluginError);
impl StatsError {
    pub(crate) fn new(code: ErrorCode, message: &'static str) -> Self {
        Self(PluginError::new(code, message))
    }
    pub(crate) fn bad_request(message: &'static str) -> Self {
        Self::new(ErrorCode::BadRequest, message)
    }
    pub(crate) fn database(error: anyhow::Error) -> Self {
        match error.downcast::<Self>() {
            Ok(error) => error,
            Err(error) => match error.downcast::<LibraryError>() {
                Ok(error) => Self(error.0),
                Err(error) => {
                    tracing::error!(%error, "听歌统计数据操作失败");
                    Self::new(ErrorCode::Internal, "听歌统计数据操作失败")
                }
            },
        }
    }
}
impl From<CatalogError> for StatsError {
    fn from(error: CatalogError) -> Self {
        Self(error.protocol())
    }
}
impl From<crate::auth::AuthError> for StatsError {
    fn from(error: crate::auth::AuthError) -> Self {
        Self(error.into_protocol())
    }
}

/// 容忍客户端最多一分钟的正向漂移，但落库时间不得晚于宿主当前时刻。
fn client_time(value: i64, at: i64) -> Result<i64> {
    if value < 0 || value > at.saturating_add(60_000) || date::civil(date::day_at(value)).0 > 9999 {
        return Err(StatsError::bad_request(
            "播放时间必须是合法 Unix 毫秒时间戳，且不能超过宿主时刻一分钟",
        ));
    }
    Ok(value.min(at))
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    Web,
    Client,
}
impl Origin {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Client => "client",
        }
    }
}

pub(crate) struct ReportWrite {
    pub(crate) request: PlaybackReportRequest,
    pub(crate) submitted_played_at: i64,
    pub(crate) origin: Origin,
    pub(crate) at: i64,
    pub(crate) duration_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProgressRequest {
    pub(crate) session_key: String,
    pub(crate) track_id: String,
    pub(crate) started_at: i64,
    /// 各日累计值，不是增量；乱序、重试按每日最大值合并。
    pub(crate) days: BTreeMap<String, u64>,
}

pub(crate) struct ProgressWrite {
    pub(crate) user_id: i64,
    pub(crate) session_key: String,
    pub(crate) track_id: String,
    pub(crate) started_at: i64,
    pub(crate) submitted_started_at: i64,
    pub(crate) days: Vec<(i64, u64)>,
    pub(crate) at: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct RangeQuery {
    pub(crate) range: String,
    pub(crate) days: Option<u32>,
    pub(crate) from: Option<String>,
    pub(crate) to: Option<String>,
    pub(crate) scope: String,
    pub(crate) user_id: Option<i64>,
}
impl Default for RangeQuery {
    fn default() -> Self {
        Self {
            range: "30d".into(),
            days: None,
            from: None,
            to: None,
            scope: "me".into(),
            user_id: None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Scope {
    pub(crate) actor_id: i64,
    pub(crate) user_id: Option<i64>,
}
#[derive(Clone, Copy)]
pub(crate) struct Window {
    pub(crate) from: i64,
    pub(crate) to: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Totals {
    pub(crate) web_ms: u64,
    pub(crate) client_ms: u64,
    pub(crate) total_ms: u64,
    pub(crate) plays: u64,
    pub(crate) unknown_duration: u64,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListeningDay {
    pub(crate) day: String,
    #[serde(flatten)]
    pub(crate) totals: Totals,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackRank {
    pub(crate) track: Track,
    #[serde(flatten)]
    pub(crate) totals: Totals,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ArtistRank {
    pub(crate) artist: ArtistRef,
    #[serde(flatten)]
    pub(crate) totals: Totals,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlatformRank {
    pub(crate) platform: String,
    #[serde(flatten)]
    pub(crate) totals: Totals,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HistoryItem {
    pub(crate) id: i64,
    pub(crate) played_at: i64,
    pub(crate) track: Track,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListeningStats {
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) timezone: &'static str,
    #[serde(flatten)]
    pub(crate) totals: Totals,
    pub(crate) tracks: u64,
    pub(crate) active_days: u64,
    pub(crate) counted_days: u64,
    pub(crate) average_ms: u64,
    pub(crate) daily: Vec<ListeningDay>,
    pub(crate) top_tracks: Vec<TrackRank>,
    pub(crate) top_artists: Vec<ArtistRank>,
    pub(crate) platforms: Vec<PlatformRank>,
    pub(crate) recent: Vec<HistoryItem>,
}

#[derive(Clone)]
pub(crate) struct Stats(Arc<Shared>);
struct Shared {
    db: Db,
    auth: AuthService,
    catalog: Catalog,
}
impl Stats {
    pub(crate) fn new(db: Db, auth: AuthService, catalog: Catalog) -> Self {
        Self(Arc::new(Shared { db, auth, catalog }))
    }
    pub(crate) async fn report(&self, input: PlaybackReportRequest, origin: Origin) -> Result<()> {
        self.report_at(input, origin, now_ms()).await
    }
    pub(super) async fn report_at(
        &self,
        mut input: PlaybackReportRequest,
        origin: Origin,
        at: i64,
    ) -> Result<()> {
        self.0.auth.user(input.user_id).await?;
        if input.client.len() > 256
            || input.client.chars().any(char::is_control)
            || input.session_key.as_ref().is_some_and(|key| {
                key.is_empty() || key.len() > 256 || key.chars().any(char::is_control)
            })
        {
            return Err(StatsError::bad_request("客户端名或播放会话标识无效"));
        }
        input.client = input.client.trim().to_owned();
        if input.client.is_empty() {
            input.client = "未知客户端".into();
        }
        let submitted_played_at = input.played_at.unwrap_or(at);
        let played_at = client_time(submitted_played_at, at)?;
        input.played_at = Some(played_at);
        let prepared = self
            .0
            .catalog
            .prepare_tracks(std::slice::from_ref(&input.track_id))
            .await?;
        let fallback = prepared
            .items()
            .first()
            .map(|track| track.duration_ms)
            .unwrap_or(0);
        let duration_ms = input
            .duration_ms
            .filter(|duration| *duration > 0)
            .unwrap_or(fallback);
        if duration_ms > date::DAY_MS as u64 {
            return Err(StatsError::bad_request("单次收听时长不得超过 24 小时"));
        }
        let write = ReportWrite {
            request: input,
            submitted_played_at,
            origin,
            at,
            duration_ms,
        };
        self.0
            .db
            .stats_report(write, prepared)
            .await
            .map_err(StatsError::database)
    }
    pub(crate) async fn progress(&self, user_id: i64, input: ProgressRequest) -> Result<()> {
        self.progress_at(user_id, input, now_ms()).await
    }
    pub(super) async fn progress_at(
        &self,
        user_id: i64,
        mut input: ProgressRequest,
        at: i64,
    ) -> Result<()> {
        self.0.auth.user(user_id).await?;
        let submitted_started_at = input.started_at;
        input.started_at = client_time(submitted_started_at, at)?;
        if !(8..=128).contains(&input.session_key.len())
            || !input
                .session_key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            || input.days.is_empty()
            || input.days.len() > 367
        {
            return Err(StatsError::bad_request(
                "网页播放进度的会话、起点或日期数量无效",
            ));
        }
        // 重试必须复用首次钳位后的起点，不能随当前宿主时间继续向后漂移。
        if let Some(started_at) = self
            .0
            .db
            .stats_web_started_at(user_id, &input.session_key, submitted_started_at)
            .await
            .map_err(StatsError::database)?
        {
            input.started_at = started_at;
        }
        if at - input.started_at > 366 * date::DAY_MS {
            return Err(StatsError::bad_request(
                "网页播放进度的会话、起点或日期数量无效",
            ));
        }
        let mut days = Vec::new();
        for (label, milliseconds) in input.days {
            let day = date::parse(&label)
                .ok_or_else(|| StatsError::bad_request("听歌日期必须是有效的 YYYY-MM-DD"))?;
            let begin = date::day_start(day).max(input.started_at);
            let end = date::day_start(day + 1).min(at);
            if end < begin || milliseconds > (end - begin) as u64 {
                return Err(StatsError::bad_request(
                    "每日听歌累计值不能超过会话实际可用时间",
                ));
            }
            days.push((day, milliseconds));
        }
        let prepared = self
            .0
            .catalog
            .prepare_tracks(std::slice::from_ref(&input.track_id))
            .await?;
        let write = ProgressWrite {
            user_id,
            session_key: input.session_key,
            track_id: input.track_id,
            started_at: input.started_at,
            submitted_started_at,
            days,
            at,
        };
        self.0
            .db
            .stats_progress(write, prepared)
            .await
            .map_err(StatsError::database)
    }
    pub(crate) async fn now_playing(&self) -> Result<Vec<NowPlayingItem>> {
        self.0
            .db
            .stats_now_playing(now_ms())
            .await
            .map_err(StatsError::database)
    }
    pub(crate) async fn recent(&self, input: HistoryRequest) -> Result<Vec<String>> {
        check_limit(input.limit)?;
        self.0
            .db
            .stats_history_ids(input.user_id, input.limit, false)
            .await
            .map_err(StatsError::database)
    }
    pub(crate) async fn frequent(&self, input: HistoryRequest) -> Result<Vec<String>> {
        check_limit(input.limit)?;
        self.0
            .db
            .stats_history_ids(input.user_id, input.limit, true)
            .await
            .map_err(StatsError::database)
    }
    pub(crate) async fn history(
        &self,
        user_id: i64,
        limit: u32,
        offset: u64,
    ) -> Result<(Vec<HistoryItem>, u64)> {
        if !(1..=200).contains(&limit) || offset > i64::MAX as u64 {
            return Err(StatsError::bad_request("播放历史分页无效"));
        }
        self.0
            .db
            .stats_history(user_id, limit, offset)
            .await
            .map_err(StatsError::database)
    }
    pub(crate) async fn summary(&self, user_id: i64, query: RangeQuery) -> Result<ListeningStats> {
        self.summary_at(user_id, query, now_ms()).await
    }
    pub(super) async fn summary_at(
        &self,
        user_id: i64,
        query: RangeQuery,
        at: i64,
    ) -> Result<ListeningStats> {
        let actor = self.0.auth.user(user_id).await?;
        let scope = match query.scope.as_str() {
            "me" | "" if query.user_id.is_none() => Scope {
                actor_id: user_id,
                user_id: Some(user_id),
            },
            "all" if actor.is_admin && query.user_id.is_none() => Scope {
                actor_id: user_id,
                user_id: None,
            },
            "user" if actor.is_admin => {
                let id = query
                    .user_id
                    .ok_or_else(|| StatsError::bad_request("查看用户统计必须指定 userId"))?;
                self.0.auth.user(id).await?;
                Scope {
                    actor_id: user_id,
                    user_id: Some(id),
                }
            }
            "all" | "user" if !actor.is_admin => {
                return Err(StatsError::new(
                    ErrorCode::Forbidden,
                    "只有管理员可查看其他用户或全站统计",
                ));
            }
            _ => return Err(StatsError::bad_request("统计 scope 或 userId 无效")),
        };
        let today = date::day_at(at);
        let to = if query.range == "custom" {
            date::parse(query.to.as_deref().unwrap_or_default())
                .ok_or_else(|| StatsError::bad_request("自定义范围缺少有效 to 日期"))?
        } else {
            today
        };
        let from = if let Some(days) = query.days {
            if ![7, 30, 90, 365].contains(&days)
                || query.range != "30d"
                || query.from.is_some()
                || query.to.is_some()
            {
                return Err(StatsError::bad_request(
                    "days 仅允许 7、30、90、365，不能与 range/from/to 混用",
                ));
            }
            today - i64::from(days) + 1
        } else {
            if query.range != "custom" && (query.from.is_some() || query.to.is_some()) {
                return Err(StatsError::bad_request("from/to 只能用于 custom 范围"));
            }
            match query.range.as_str() {
                "7d" => today - 6,
                "30d" | "" => today - 29,
                "year" => date::from_civil(date::civil(today).0, 1, 1),
                "all" => self
                    .0
                    .db
                    .stats_first_day(scope)
                    .await
                    .map_err(StatsError::database)?
                    .unwrap_or(today),
                "custom" => date::parse(query.from.as_deref().unwrap_or_default())
                    .ok_or_else(|| StatsError::bad_request("自定义范围缺少有效 from 日期"))?,
                _ => {
                    return Err(StatsError::bad_request(
                        "range 仅允许 7d、30d、year、all、custom",
                    ));
                }
            }
        };
        if from > to || to > today {
            return Err(StatsError::bad_request("统计起止日期无效或在未来"));
        }
        if to - from > 36_600 {
            return Err(StatsError::new(
                ErrorCode::LimitExceeded,
                "一次统计最多查询约一百年",
            ));
        }
        self.0
            .db
            .stats_summary(scope, Window { from, to })
            .await
            .map_err(StatsError::database)
    }
}
fn check_limit(limit: u32) -> Result<()> {
    if limit > 1000 {
        return Err(StatsError::bad_request("历史查询 limit 不能超过 1000"));
    }
    Ok(())
}
