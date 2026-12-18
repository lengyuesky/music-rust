//! 播放上报/进度/统计的离线回归，使用可控时间验证边界与事务防重。

use lxsc_proto::{ErrorCode, Quality, Track, TrackArtist, host::*};
use serde_json::json;

use super::*;
use crate::{AppState, db::now_ms};

fn at() -> i64 {
    date::day_start(date::parse("2025-06-10").unwrap()) + 12 * 3_600_000
}
fn track(key: &str, duration_ms: u64) -> Track {
    Track {
        id: Some(format!("tr-fx-{key}")),
        platform: "fx".into(),
        key: key.into(),
        name: format!("测试曲目{key}"),
        artists: vec![TrackArtist {
            name: "测试歌手".into(),
            id: Some("歌手1".into()),
        }],
        album: None,
        duration_ms,
        cover: None,
        qualities: Vec::new(),
        extra: Some(json!({"平台私有":"不得输出"})),
    }
}
async fn fixture() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    state
        .auth
        .create_user(
            "普通用户".into(),
            "普通用户口令123".into(),
            false,
            Quality::K320,
        )
        .await
        .unwrap();
    state
        .db
        .cache_catalog_tracks(
            vec![track("1", 120_000), track("2", 0), track("3", 60_000)],
            now_ms(),
        )
        .await
        .unwrap();
    (dir, state)
}
fn report(key: &str) -> PlaybackReportRequest {
    PlaybackReportRequest {
        user_id: 1,
        track_id: format!("tr-fx-{key}"),
        event: PlaybackEvent::Played,
        client: "测试播放器".into(),
        session_key: Some(format!("session-{key}")),
        played_at: Some(at() - 120_000),
        duration_ms: Some(120_000),
    }
}
fn all() -> RangeQuery {
    RangeQuery {
        range: "all".into(),
        ..RangeQuery::default()
    }
}
fn assert_code<T>(result: Result<T>, code: ErrorCode) {
    assert_eq!(result.err().expect("应拒绝错误上报").0.code, code);
}

#[test]
fn 客户端时钟正向漂移最多六十秒钳位而明显未来时间仍拒绝() {
    assert_eq!(client_time(at() + 10_000, at()).unwrap(), at());
    assert_eq!(client_time(at() + 60_000, at()).unwrap(), at());
    assert_eq!(client_time(at() - 10_000, at()).unwrap(), at() - 10_000);
    for value in [at() + 60_001, at() + 120_000, -1, i64::MAX] {
        assert_code(client_time(value, at()), ErrorCode::BadRequest);
    }
}

#[tokio::test]
async fn 微小时钟漂移的played与网页进度起点均按宿主时间落库() {
    let (_dir, state) = fixture().await;
    let mut played = report("1");
    played.played_at = Some(at() + 10_000);
    played.duration_ms = Some(1_000);
    state
        .stats
        .report_at(played, Origin::Web, at())
        .await
        .unwrap();
    state
        .stats
        .progress_at(1, progress(at() + 10_000, 0), at())
        .await
        .unwrap();
    let (history, _) = state.stats.history(1, 10, 0).await.unwrap();
    assert_eq!(history[0].played_at, at());
    state
        .db
        .main_read_tx(|tx| {
            let mut statement = tx.prepare("SELECT started_at FROM listening_sessions")?;
            let starts = statement
                .query_map([], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(starts, vec![at(), at()]);
            Ok(())
        })
        .await
        .unwrap();
    let mut future = report("3");
    future.played_at = Some(at() + 120_000);
    assert_code(
        state.stats.report_at(future, Origin::Web, at()).await,
        ErrorCode::BadRequest,
    );
    assert_code(
        state
            .stats
            .progress_at(1, progress(at() + 120_000, 0), at())
            .await,
        ErrorCode::BadRequest,
    );
}

#[tokio::test]
async fn 漂移网页起点跨重试和正式上报仍复用首次钳位且拒绝更换起点() {
    let (_dir, state) = fixture().await;
    let submitted = at() + 10_000;
    state
        .stats
        .progress_at(1, progress(submitted, 0), at())
        .await
        .unwrap();
    // 两个未来值虽然都会钳到同一时刻，仍不能借此更换会话起点。
    assert_code(
        state
            .stats
            .progress_at(1, progress(submitted + 1, 0), at())
            .await,
        ErrorCode::BadRequest,
    );
    // 新建服务对象不携带内存映射，重试仍以数据库里的首次起点为准。
    let restarted = Stats::new(state.db.clone(), state.auth.clone(), state.catalog.clone());
    for (elapsed, milliseconds) in [(5_000, 5_000), (20_000, 15_000), (25_000, 6_000)] {
        restarted
            .progress_at(1, progress(submitted, milliseconds), at() + elapsed)
            .await
            .unwrap();
    }
    let mut played = report("1");
    played.session_key = Some("web-session-1".into());
    played.played_at = Some(submitted);
    restarted
        .report_at(played.clone(), Origin::Web, at() + 25_000)
        .await
        .unwrap();
    played.played_at = Some(submitted + 1);
    assert_code(
        restarted
            .report_at(played, Origin::Web, at() + 25_000)
            .await,
        ErrorCode::BadRequest,
    );
    let stats = restarted.summary_at(1, all(), at() + 25_000).await.unwrap();
    assert_eq!(stats.totals.web_ms, 15_000);
    assert_eq!(stats.totals.plays, 1);
    assert_eq!(stats.totals.client_ms, 0);
    assert_eq!(
        state
            .db
            .stats_web_started_at(1, "web-session-1", submitted)
            .await
            .unwrap(),
        Some(at())
    );
    let (history, total) = restarted.history(1, 10, 0).await.unwrap();
    assert_eq!(total, 1);
    assert_eq!(history[0].played_at, at());
}

#[tokio::test]
async fn 未标记原始起点的旧网页会话仍按既有起点严格校验() {
    for old_key in [None, Some("0".repeat(64))] {
        let (_dir, state) = fixture().await;
        let start = at() - 60_000;
        state
            .stats
            .progress_at(1, progress(start, 1_000), at())
            .await
            .unwrap();
        state
            .db
            .main_write_tx(move |tx| {
                tx.execute(
                    "UPDATE listening_sessions SET report_key=?1 WHERE session_key='web:web-session-1'",
                    [old_key],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .stats
            .progress_at(1, progress(start, 2_000), at())
            .await
            .unwrap();
        assert_code(
            state
                .stats
                .progress_at(1, progress(start + 1, 2_000), at())
                .await,
            ErrorCode::BadRequest,
        );
        let mut played = report("1");
        played.session_key = Some("web-session-1".into());
        played.played_at = Some(start);
        state
            .stats
            .report_at(played, Origin::Web, at())
            .await
            .unwrap();
        let totals = state.stats.summary_at(1, all(), at()).await.unwrap().totals;
        assert_eq!(totals.web_ms, 2_000);
        assert_eq!(totals.plays, 1);
    }
}

#[tokio::test]
async fn 正在播放严格限制十分钟并显示当前用户名() {
    let (_dir, state) = fixture().await;
    let mut input = report("1");
    input.event = PlaybackEvent::Started;
    state
        .stats
        .report_at(input.clone(), Origin::Client, at())
        .await
        .unwrap();
    let entries = state.db.stats_now_playing(at() + 599_999).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].user_name, "admin");
    assert_eq!(entries[0].track_id, "tr-fx-1");
    assert!(
        state
            .db
            .stats_now_playing(at() + 600_000)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        state
            .stats
            .summary_at(1, all(), at())
            .await
            .unwrap()
            .totals
            .plays,
        0
    );
    input.track_id = "tr-fx-3".into();
    state
        .stats
        .report_at(input, Origin::Client, at() + 60_000)
        .await
        .unwrap();
    assert_eq!(
        state.db.stats_now_playing(at() + 60_000).await.unwrap()[0].track_id,
        "tr-fx-3"
    );
}

#[tokio::test]
async fn 正式播放同会话五秒窗口防重而不阻止下一次播放() {
    let (_dir, state) = fixture().await;
    let input = report("1");
    state
        .stats
        .report_at(input.clone(), Origin::Client, at())
        .await
        .unwrap();
    state
        .stats
        .report_at(input.clone(), Origin::Client, at() + 4999)
        .await
        .unwrap();
    assert_eq!(
        state
            .stats
            .summary_at(1, all(), at())
            .await
            .unwrap()
            .totals
            .plays,
        1
    );
    state
        .stats
        .report_at(input, Origin::Client, at() + 5000)
        .await
        .unwrap();
    let stats = state.stats.summary_at(1, all(), at()).await.unwrap();
    assert_eq!(stats.totals.plays, 2);
    assert_eq!(stats.totals.total_ms, 240_000);
    assert_eq!(state.stats.history(1, 50, 0).await.unwrap().1, 2);
}

#[tokio::test]
async fn 并发重复正式播放只提交一次且离线不同时间不误防重() {
    let (_dir, state) = fixture().await;
    let input = report("1");
    let (a, b) = tokio::join!(
        state.stats.report_at(input.clone(), Origin::Client, at()),
        state.stats.report_at(input.clone(), Origin::Client, at())
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(state.stats.history(1, 50, 0).await.unwrap().1, 1);
    let mut older = input;
    older.played_at = Some(at() - 600_000);
    state
        .stats
        .report_at(older, Origin::Client, at())
        .await
        .unwrap();
    assert_eq!(state.stats.history(1, 50, 0).await.unwrap().1, 2);
}

#[tokio::test]
async fn 不同曲目和客户端会话不互相冲突() {
    let (_dir, state) = fixture().await;
    let input = report("1");
    state
        .stats
        .report_at(input.clone(), Origin::Client, at())
        .await
        .unwrap();
    state
        .stats
        .report_at(
            PlaybackReportRequest {
                track_id: "tr-fx-3".into(),
                ..input.clone()
            },
            Origin::Client,
            at(),
        )
        .await
        .unwrap();
    state
        .stats
        .report_at(
            PlaybackReportRequest {
                client: "另一个客户端".into(),
                ..input
            },
            Origin::Client,
            at(),
        )
        .await
        .unwrap();
    assert_eq!(state.stats.history(1, 50, 0).await.unwrap().1, 3);
}

#[tokio::test]
async fn 客户端时长兜底未知时长与最近最常听排序() {
    let (_dir, state) = fixture().await;
    for key in ["1", "2", "3"] {
        let mut input = report(key);
        input.duration_ms = None;
        state
            .stats
            .report_at(input, Origin::Client, at())
            .await
            .unwrap();
    }
    let stats = state.stats.summary_at(1, all(), at()).await.unwrap();
    assert_eq!(stats.totals.client_ms, 180_000);
    assert_eq!(stats.totals.web_ms, 0);
    assert_eq!(stats.totals.plays, 3);
    assert_eq!(stats.totals.unknown_duration, 1);
    assert_eq!(stats.tracks, 3);
    state
        .stats
        .report_at(report("1"), Origin::Client, at() + 5000)
        .await
        .unwrap();
    assert_eq!(
        state
            .stats
            .frequent(HistoryRequest {
                user_id: 1,
                limit: 1
            })
            .await
            .unwrap(),
        vec!["tr-fx-1"]
    );
    assert_eq!(
        state
            .stats
            .recent(HistoryRequest {
                user_id: 1,
                limit: 1
            })
            .await
            .unwrap(),
        vec!["tr-fx-1"]
    );
    assert_code(
        state
            .stats
            .recent(HistoryRequest {
                user_id: 999,
                limit: 1,
            })
            .await,
        ErrorCode::NotFound,
    );
}

#[tokio::test]
async fn 北京时间跨日拆分并在总计中只算一个会话() {
    let (_dir, state) = fixture().await;
    let start = date::day_start(date::parse("2025-06-10").unwrap()) - 30_000;
    let input = PlaybackReportRequest {
        played_at: Some(start),
        duration_ms: Some(120_000),
        ..report("1")
    };
    state
        .stats
        .report_at(input, Origin::Client, at())
        .await
        .unwrap();
    let query = RangeQuery {
        range: "custom".into(),
        from: Some("2025-06-09".into()),
        to: Some("2025-06-10".into()),
        ..RangeQuery::default()
    };
    let stats = state.stats.summary_at(1, query, at()).await.unwrap();
    assert_eq!(stats.daily.len(), 2);
    assert_eq!(stats.daily[0].totals.total_ms, 30_000);
    assert_eq!(stats.daily[1].totals.total_ms, 90_000);
    assert_eq!(stats.daily[0].totals.plays + stats.daily[1].totals.plays, 2);
    assert_eq!(stats.totals.plays, 1);
    assert_eq!(stats.totals.total_ms, 120_000);
    assert_eq!(stats.average_ms, 60_000);
    assert_eq!(stats.top_tracks[0].totals.plays, 1);
    assert_eq!(stats.top_artists[0].totals.total_ms, 120_000);
    assert_eq!(stats.platforms[0].totals.total_ms, 120_000);
    assert!(stats.top_tracks[0].track.extra.is_none());
    assert!(stats.recent[0].track.extra.is_none());
}

fn progress(started_at: i64, milliseconds: u64) -> ProgressRequest {
    ProgressRequest {
        session_key: "web-session-1".into(),
        track_id: "tr-fx-1".into(),
        started_at,
        days: BTreeMap::from([("2025-06-10".into(), milliseconds)]),
    }
}
#[tokio::test]
async fn 网页进度使用每日累计最大值并与正式播放共用一次计数() {
    let (_dir, state) = fixture().await;
    let start = at() - 600_000;
    state
        .stats
        .progress_at(1, progress(start, 0), at())
        .await
        .unwrap();
    assert_eq!(
        state
            .stats
            .summary_at(1, all(), at())
            .await
            .unwrap()
            .totals
            .plays,
        0
    );
    state
        .stats
        .progress_at(1, progress(start, 60_000), at())
        .await
        .unwrap();
    state
        .stats
        .progress_at(1, progress(start, 50_000), at())
        .await
        .unwrap();
    assert_eq!(
        state
            .stats
            .summary_at(1, all(), at())
            .await
            .unwrap()
            .totals
            .web_ms,
        60_000
    );
    state
        .stats
        .progress_at(1, progress(start, 120_000), at())
        .await
        .unwrap();
    let mut input = report("1");
    input.session_key = Some("web-session-1".into());
    input.played_at = Some(start);
    state
        .stats
        .report_at(input, Origin::Web, at())
        .await
        .unwrap();
    let stats = state.stats.summary_at(1, all(), at()).await.unwrap();
    assert_eq!(stats.totals.web_ms, 120_000);
    assert_eq!(stats.totals.plays, 1);
    assert_eq!(state.stats.history(1, 50, 0).await.unwrap().1, 1);
}

#[tokio::test]
async fn 网页进度严格绑定会话曲目起点且拒绝超时长() {
    let (_dir, state) = fixture().await;
    let start = at() - 600_000;
    state
        .stats
        .progress_at(1, progress(start, 60_000), at())
        .await
        .unwrap();
    let mut changed = progress(start, 120_000);
    changed.track_id = "tr-fx-3".into();
    assert_code(
        state.stats.progress_at(1, changed, at()).await,
        ErrorCode::BadRequest,
    );
    assert_code(
        state
            .stats
            .progress_at(1, progress(start + 1, 120_000), at())
            .await,
        ErrorCode::BadRequest,
    );
    assert_code(
        state
            .stats
            .progress_at(1, progress(start, 600_001), at())
            .await,
        ErrorCode::BadRequest,
    );
    let mut wrong_report = report("1");
    wrong_report.session_key = Some("web-session-1".into());
    wrong_report.played_at = Some(start + 1);
    assert_code(
        state.stats.report_at(wrong_report, Origin::Web, at()).await,
        ErrorCode::BadRequest,
    );
    state
        .db
        .main_read_tx(|tx| {
            assert_eq!(
                tx.query_row(
                    "SELECT count(*) FROM tracks WHERE id='tr-fx-3'",
                    [],
                    |row| row.get::<_, i64>(0)
                )?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn 缺失播放曲目不留历史会话或每日半成品() {
    let (_dir, state) = fixture().await;
    assert_code(
        state
            .stats
            .report_at(report("missing"), Origin::Client, at())
            .await,
        ErrorCode::NotFound,
    );
    state
        .db
        .main_read_tx(|tx| {
            for table in [
                "tracks",
                "history",
                "listening_sessions",
                "listening_days",
                "now_playing",
            ] {
                assert_eq!(
                    tx.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                        .get::<_, i64>(0))?,
                    0
                );
            }
            Ok(())
        })
        .await
        .unwrap();
    let future = PlaybackReportRequest {
        played_at: Some(at() + 120_000),
        ..report("1")
    };
    assert_code(
        state.stats.report_at(future, Origin::Client, at()).await,
        ErrorCode::BadRequest,
    );
}

#[tokio::test]
async fn 统计范围零日补全与管理员可见性() {
    let (_dir, state) = fixture().await;
    state
        .stats
        .report_at(report("1"), Origin::Client, at())
        .await
        .unwrap();
    state
        .stats
        .report_at(
            PlaybackReportRequest {
                user_id: 2,
                ..report("3")
            },
            Origin::Client,
            at(),
        )
        .await
        .unwrap();
    for (range, days) in [("7d", 7), ("30d", 30), ("year", 161)] {
        let stats = state
            .stats
            .summary_at(
                1,
                RangeQuery {
                    range: range.into(),
                    ..RangeQuery::default()
                },
                at(),
            )
            .await
            .unwrap();
        assert_eq!(stats.counted_days, days);
        assert_eq!(stats.daily.len() as u64, days);
    }
    let all_users = state
        .stats
        .summary_at(
            1,
            RangeQuery {
                scope: "all".into(),
                ..all()
            },
            at(),
        )
        .await
        .unwrap();
    assert_eq!(all_users.totals.plays, 2);
    assert_code(
        state
            .stats
            .summary_at(
                2,
                RangeQuery {
                    scope: "all".into(),
                    ..all()
                },
                at(),
            )
            .await,
        ErrorCode::Forbidden,
    );
    assert_code(
        state
            .stats
            .summary_at(
                2,
                RangeQuery {
                    scope: "user".into(),
                    user_id: Some(1),
                    ..all()
                },
                at(),
            )
            .await,
        ErrorCode::Forbidden,
    );
    assert_code(
        state
            .stats
            .summary_at(
                1,
                RangeQuery {
                    range: "custom".into(),
                    from: Some("2025-02-29".into()),
                    to: Some("2025-06-10".into()),
                    ..RangeQuery::default()
                },
                at(),
            )
            .await,
        ErrorCode::BadRequest,
    );
}
