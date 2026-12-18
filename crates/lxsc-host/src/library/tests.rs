//! 无公网的资料库领域回归；夹具元数据只进入一小时窗口，测试真实预检与组合事务。

use std::{
    collections::HashSet,
    io::Cursor,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use lxsc_proto::{
    AlbumRef, ArtistRef, ErrorCode, Page, Quality, Track, TrackArtist,
    host::*,
    platform::{SonglistInfo, SonglistResponse},
};
use serde_json::json;

use super::{
    subscriptions::{CatalogSonglists, RemotePlaylist, parse_remote},
    *,
};
use crate::{AppState, catalog::songlist_catalog};

fn track(key: &str) -> Track {
    Track {
        id: Some(format!("tr-fx-{key}")),
        platform: "fx".into(),
        key: key.into(),
        name: format!("测试歌曲{key}"),
        artists: vec![TrackArtist {
            name: "测试歌手".into(),
            id: Some("1".into()),
        }],
        album: None,
        duration_ms: 120_000,
        cover: None,
        qualities: Vec::new(),
        extra: Some(json!({"私有":"不能输出"})),
    }
}
fn ids(keys: &[&str]) -> Vec<String> {
    keys.iter().map(|key| format!("tr-fx-{key}")).collect()
}
async fn fixture() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    for name in ["甲", "乙"] {
        state
            .auth
            .create_user(name.into(), "测试用户口令123".into(), false, Quality::K320)
            .await
            .unwrap();
    }
    state
        .db
        .cache_catalog_tracks(
            ["1", "2", "3", "4", "5"]
                .iter()
                .map(|key| track(key))
                .collect(),
            now_ms(),
        )
        .await
        .unwrap();
    (dir, state)
}
fn create(user_id: i64, track_ids: Vec<String>) -> PlaylistsCreateRequest {
    PlaylistsCreateRequest {
        user_id,
        name: "我的歌单".into(),
        comment: None,
        public: Some(false),
        track_ids: Some(track_ids),
        cover_id: None,
    }
}
fn replace(
    user_id: i64,
    playlist: &Playlist,
    track_ids: Vec<String>,
) -> PlaylistsTracksReplaceRequest {
    PlaylistsTracksReplaceRequest {
        user_id,
        id: playlist.id.clone(),
        track_ids,
        expected_revision: Some(playlist.revision),
    }
}
fn update(user_id: i64, id: &str) -> PlaylistsUpdateRequest {
    PlaylistsUpdateRequest {
        user_id,
        id: id.into(),
        name: None,
        comment: None,
        public: None,
        cover_id: None,
    }
}
fn assert_code<T>(result: Result<T>, code: ErrorCode) {
    assert_eq!(result.err().expect("应返回领域错误").0.code, code);
}
fn png() -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut output, ImageFormat::Png)
        .unwrap();
    output.into_inner()
}
fn cover(user_id: i64, content_type: &str, bytes: &[u8]) -> PlaylistsCoverPutRequest {
    PlaylistsCoverPutRequest {
        user_id,
        content_type: content_type.into(),
        data_b64: STANDARD.encode(bytes),
    }
}

#[tokio::test]
async fn 歌单增删改查与元数据汇总() {
    let (_dir, state) = fixture().await;
    let playlist = state
        .library
        .create(create(2, ids(&["1", "2", "1"])))
        .await
        .unwrap();
    assert!(playlist.id.starts_with("pl-"));
    assert_eq!(playlist.track_count, 3);
    assert_eq!(playlist.duration_ms, 360_000);
    assert!(playlist.track_ids.is_none());
    assert_eq!(
        state.library.get(2, &playlist.id).await.unwrap().track_ids,
        Some(ids(&["1", "2", "1"]))
    );
    let mut patch = update(2, &playlist.id);
    patch.name = Some("改名".into());
    patch.comment = Some("备注".into());
    let updated = state.library.update(patch).await.unwrap();
    assert_eq!(updated.name, "改名");
    assert_eq!(updated.revision, playlist.revision);
    assert!(state.library.list(2).await.unwrap()[0].track_ids.is_none());
    state.library.delete(2, &playlist.id).await.unwrap();
    assert_code(
        state.library.get(2, &playlist.id).await,
        ErrorCode::NotFound,
    );
}

#[tokio::test]
async fn 私有歌单禁止越权且公开歌单仅可读() {
    let (_dir, state) = fixture().await;
    let playlist = state.library.create(create(2, ids(&["1"]))).await.unwrap();
    assert_code(
        state.library.get(3, &playlist.id).await,
        ErrorCode::Forbidden,
    );
    assert_code(
        state.library.update(update(3, &playlist.id)).await,
        ErrorCode::Forbidden,
    );
    assert_code(
        state.library.delete(3, &playlist.id).await,
        ErrorCode::Forbidden,
    );
    assert!(state.library.get(1, &playlist.id).await.is_ok());
    let mut patch = update(2, &playlist.id);
    patch.public = Some(true);
    state.library.update(patch).await.unwrap();
    assert!(state.library.get(3, &playlist.id).await.is_ok());
    assert_eq!(state.library.list(3).await.unwrap().len(), 1);
    assert_code(
        state
            .library
            .replace(replace(3, &playlist, ids(&["2"])))
            .await,
        ErrorCode::Forbidden,
    );
    assert_code(
        state.library.history(3, &playlist.id).await,
        ErrorCode::Forbidden,
    );
    state.library.update(update(1, &playlist.id)).await.unwrap();
    assert_code(
        state.library.create(create(999, Vec::new())).await,
        ErrorCode::NotFound,
    );
}

#[tokio::test]
async fn 默认公开设置与省略空值更新语义() {
    let (_dir, state) = fixture().await;
    state
        .settings
        .update(serde_json::from_value(json!({"publicPlaylists":true})).unwrap())
        .await
        .unwrap();
    let mut input = create(2, Vec::new());
    input.public = None;
    let playlist = state.library.create(input).await.unwrap();
    assert!(playlist.public);
    let patch: PlaylistsUpdateRequest = serde_json::from_value(json!({"userId":2,"id":playlist.id,"name":null,"comment":null,"public":null,"coverId":null})).unwrap();
    let updated = state.library.update(patch).await.unwrap();
    assert_eq!(updated.name, playlist.name);
    assert!(updated.public);
    assert_eq!(updated.revision, playlist.revision);
}

#[tokio::test]
async fn 单歌单两千首上限与替换冲突() {
    let (_dir, state) = fixture().await;
    assert_code(
        state
            .library
            .create(create(2, vec!["tr-fx-1".into(); 2001]))
            .await,
        ErrorCode::LimitExceeded,
    );
    let playlist = state
        .library
        .create(create(2, vec!["tr-fx-1".into(); 2000]))
        .await
        .unwrap();
    assert_eq!(playlist.track_count, 2000);
    let input = PlaylistsTracksAddRequest {
        user_id: 2,
        id: playlist.id.clone(),
        track_ids: ids(&["2"]),
        at: PlaylistInsertAt::End,
    };
    assert_code(state.library.add(input).await, ErrorCode::LimitExceeded);
    let mut stale = replace(2, &playlist, ids(&["2"]));
    stale.expected_revision = Some(playlist.revision ^ 1);
    assert_code(state.library.replace(stale).await, ErrorCode::Conflict);
    assert_eq!(
        state
            .library
            .get(2, &playlist.id)
            .await
            .unwrap()
            .track_count,
        2000
    );
    assert!(
        state
            .library
            .history(2, &playlist.id)
            .await
            .unwrap()
            .is_empty()
    );
    state
        .db
        .main_read_tx(|tx| {
            assert_eq!(
                tx.query_row(
                    "SELECT count(*) FROM tracks WHERE id='tr-fx-2'",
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
async fn 追加去重置顶与移除全部重复位置() {
    let (_dir, state) = fixture().await;
    let playlist = state
        .library
        .create(create(2, ids(&["1", "1"])))
        .await
        .unwrap();
    let input = PlaylistsTracksAddRequest {
        user_id: 2,
        id: playlist.id.clone(),
        track_ids: ids(&["1", "2", "2", "3"]),
        at: PlaylistInsertAt::Start,
    };
    assert_eq!(state.library.add(input.clone()).await.unwrap(), 2);
    let current = state.library.get(2, &playlist.id).await.unwrap();
    assert_eq!(current.track_ids, Some(ids(&["2", "3", "1", "1"])));
    assert_eq!(state.library.add(input).await.unwrap(), 0);
    assert_eq!(
        state.library.get(2, &playlist.id).await.unwrap().updated_at,
        current.updated_at
    );
    assert_eq!(
        state
            .library
            .remove(PlaylistsTracksRemoveRequest {
                user_id: 2,
                id: playlist.id.clone(),
                track_ids: ids(&["1", "1", "5"])
            })
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        state.library.get(2, &playlist.id).await.unwrap().track_ids,
        Some(ids(&["2", "3"]))
    );
}

#[tokio::test]
async fn 并发增量追加不会丢失已提交曲目() {
    let (_dir, state) = fixture().await;
    let playlist = state.library.create(create(2, ids(&["1"]))).await.unwrap();
    let a = PlaylistsTracksAddRequest {
        user_id: 2,
        id: playlist.id.clone(),
        track_ids: ids(&["2"]),
        at: PlaylistInsertAt::End,
    };
    let b = PlaylistsTracksAddRequest {
        track_ids: ids(&["3"]),
        ..a.clone()
    };
    let (a, b) = tokio::join!(state.library.add(a), state.library.add(b));
    assert_eq!((a.unwrap(), b.unwrap()), (1, 1));
    let current = state.library.get(2, &playlist.id).await.unwrap();
    assert_eq!(current.track_count, 3);
    assert_eq!(
        current
            .track_ids
            .unwrap()
            .into_iter()
            .collect::<HashSet<_>>(),
        ids(&["1", "2", "3"]).into_iter().collect()
    );
}

#[tokio::test]
async fn 歌单历史仅保留十次实际变更且可原子恢复() {
    let (_dir, state) = fixture().await;
    let mut playlist = state.library.create(create(2, ids(&["1"]))).await.unwrap();
    state
        .library
        .replace(replace(2, &playlist, ids(&["1"])))
        .await
        .unwrap();
    assert!(
        state
            .library
            .history(2, &playlist.id)
            .await
            .unwrap()
            .is_empty()
    );
    for i in 0..15 {
        playlist = state
            .library
            .replace(replace(
                2,
                &playlist,
                ids(&[if i % 2 == 0 { "2" } else { "1" }]),
            ))
            .await
            .unwrap();
    }
    let history = state.library.history(2, &playlist.id).await.unwrap();
    assert_eq!(history.len(), 10);
    assert!(history[0].id > history[9].id);
    let restored = state
        .library
        .restore(2, &playlist.id, history[0].id, Some(playlist.revision))
        .await
        .unwrap();
    assert_eq!(restored.revision, revision(&history[0].track_ids));
    assert_eq!(
        state.library.get(2, &playlist.id).await.unwrap().track_ids,
        Some(history[0].track_ids.clone())
    );
    assert_eq!(
        state.library.history(2, &playlist.id).await.unwrap().len(),
        10
    );
    assert_code(
        state
            .library
            .restore(2, &playlist.id, history[9].id, None)
            .await,
        ErrorCode::NotFound,
    );
}

#[tokio::test]
async fn 缺失曲目时整笔操作不留部分元数据或引用() {
    let (_dir, state) = fixture().await;
    assert_code(
        state
            .library
            .create(create(2, ids(&["1", "missing"])))
            .await,
        ErrorCode::NotFound,
    );
    state
        .db
        .main_read_tx(|tx| {
            for table in ["tracks", "playlists", "playlist_tracks"] {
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
    let playlist = state.library.create(create(2, ids(&["1"]))).await.unwrap();
    assert_code(
        state
            .library
            .replace(replace(2, &playlist, ids(&["2", "missing"])))
            .await,
        ErrorCode::NotFound,
    );
    assert_code(
        state
            .library
            .set_stars(StarsSetRequest {
                user_id: 2,
                starred: true,
                items: vec![
                    StarItem::Track {
                        track_id: "tr-fx-2".into(),
                    },
                    StarItem::Track {
                        track_id: "tr-fx-missing".into(),
                    },
                ],
            })
            .await,
        ErrorCode::NotFound,
    );
    assert!(state.library.stars(2, None).await.unwrap().is_empty());
    assert_eq!(
        state.library.get(2, &playlist.id).await.unwrap().revision,
        playlist.revision
    );
    assert!(
        state
            .library
            .history(2, &playlist.id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn 写事务后段错误同时回滚已预检曲目() {
    let (_dir, state) = fixture().await;
    let mut input = create(2, ids(&["1"]));
    input.cover_id = Some("不存在封面".into());
    assert_code(state.library.create(input).await, ErrorCode::NotFound);
    state
        .db
        .main_read_tx(|tx| {
            assert_eq!(
                tx.query_row("SELECT count(*) FROM tracks", [], |row| row
                    .get::<_, i64>(0))?,
                0
            );
            assert_eq!(
                tx.query_row("SELECT count(*) FROM playlists", [], |row| row
                    .get::<_, i64>(0))?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn 上传封面校验魔数解码大小及归属() {
    let (_dir, state) = fixture().await;
    let cover_id = state
        .library
        .put_cover(cover(2, "image/png", &png()))
        .await
        .unwrap();
    let mut jpeg = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut jpeg, ImageFormat::Jpeg)
        .unwrap();
    assert!(
        state
            .library
            .put_cover(cover(2, "image/jpeg", jpeg.get_ref()))
            .await
            .is_ok()
    );
    let mut input = create(3, Vec::new());
    input.cover_id = Some(cover_id.clone());
    assert_code(state.library.create(input).await, ErrorCode::Forbidden);
    let mut input = create(2, Vec::new());
    input.cover_id = Some(cover_id.clone());
    let playlist = state.library.create(input).await.unwrap();
    assert_eq!(playlist.cover_id, Some(cover_id.clone()));
    let mut patch = update(2, &playlist.id);
    patch.cover_id = Some(String::new());
    assert_eq!(state.library.update(patch).await.unwrap().cover_id, None);
    assert_code(
        state
            .library
            .put_cover(cover(2, "image/jpeg", &png()))
            .await,
        ErrorCode::BadRequest,
    );
    assert_code(
        state
            .library
            .put_cover(cover(2, "image/png", b"GIF89a-bad"))
            .await,
        ErrorCode::BadRequest,
    );
    assert_code(
        state
            .library
            .put_cover(cover(2, "image/png", b"\x89PNG\r\n\x1a\nbad"))
            .await,
        ErrorCode::BadRequest,
    );
    let mut large = png();
    large.resize(PLAYLIST_COVER_MAX_BYTES, 0);
    assert!(
        state
            .library
            .put_cover(cover(2, "image/png", &large))
            .await
            .is_ok()
    );
    large.push(0);
    assert_code(
        state.library.put_cover(cover(2, "image/png", &large)).await,
        ErrorCode::LimitExceeded,
    );
    let actor = state.db.cover_actor(2).await.unwrap().unwrap();
    assert!(
        state
            .db
            .read_cover(&cover_id, actor)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn 收藏三类身份互不冲突并保留完整引用() {
    let (_dir, state) = fixture().await;
    let album = AlbumRef {
        platform: "fx".into(),
        id: Some("1".into()),
        name: "同名".into(),
        artist: "歌手".into(),
        artist_id: Some("1".into()),
        cover: Some("https://example.invalid/封面".into()),
        publish_time: Some(1),
        track_count: Some(2),
    };
    let artist = ArtistRef {
        platform: "fx".into(),
        id: Some("1".into()),
        name: "同名".into(),
        avatar: Some("https://example.invalid/头像".into()),
        album_count: Some(3),
    };
    let items = vec![
        StarItem::Track {
            track_id: "tr-fx-1".into(),
        },
        StarItem::Album {
            album: album.clone(),
        },
        StarItem::Artist {
            artist: artist.clone(),
        },
    ];
    state
        .library
        .set_stars(StarsSetRequest {
            user_id: 2,
            starred: true,
            items: items.clone(),
        })
        .await
        .unwrap();
    assert_eq!(state.library.stars(2, None).await.unwrap().len(), 3);
    assert_eq!(state.library.stars(3, None).await.unwrap().len(), 0);
    assert_eq!(
        state.library.stars(2, Some(StarKind::Album)).await.unwrap()[0].item,
        StarItem::Album { album }
    );
    assert_eq!(
        state
            .library
            .stars(2, Some(StarKind::Artist))
            .await
            .unwrap()[0]
            .item,
        StarItem::Artist { artist }
    );
    state
        .library
        .set_stars(StarsSetRequest {
            user_id: 2,
            starred: false,
            items,
        })
        .await
        .unwrap();
    assert!(state.library.stars(2, None).await.unwrap().is_empty());
}

#[tokio::test]
async fn 无标识引用按归一化名称收藏且评分零到五() {
    let (_dir, state) = fixture().await;
    for name in ["  Same   Name ", "same name"] {
        state
            .library
            .set_stars(StarsSetRequest {
                user_id: 2,
                starred: true,
                items: vec![StarItem::Artist {
                    artist: ArtistRef {
                        platform: "fx".into(),
                        id: None,
                        name: name.into(),
                        avatar: None,
                        album_count: None,
                    },
                }],
            })
            .await
            .unwrap();
    }
    assert_eq!(state.library.stars(2, None).await.unwrap().len(), 1);
    for rating in 1..=5 {
        state
            .library
            .set_rating(RatingsSetRequest {
                user_id: 2,
                track_id: "tr-fx-1".into(),
                rating,
            })
            .await
            .unwrap();
        assert_eq!(state.library.ratings(2).await.unwrap()[0].rating, rating);
    }
    assert_code(
        state
            .library
            .set_rating(RatingsSetRequest {
                user_id: 2,
                track_id: "tr-fx-1".into(),
                rating: 6,
            })
            .await,
        ErrorCode::BadRequest,
    );
    state
        .library
        .set_rating(RatingsSetRequest {
            user_id: 2,
            track_id: "tr-fx-1".into(),
            rating: 0,
        })
        .await
        .unwrap();
    assert!(state.library.ratings(2).await.unwrap().is_empty());
}

#[tokio::test]
async fn 队列轻量进度更新拒绝缺失和过期曲目且不重写曲目列表() {
    let (_dir, state) = fixture().await;
    assert!(
        !state
            .library
            .update_queue_position(2, None, 50, "web".into())
            .await
            .unwrap()
    );
    let queue = Queue {
        track_ids: ids(&["1", "2"]),
        current_id: Some("tr-fx-1".into()),
        position_ms: 10,
        changed_at: 0,
        changed_by: "old".into(),
    };
    state
        .library
        .put_queue(QueuePutRequest { user_id: 2, queue })
        .await
        .unwrap();
    assert!(
        !state
            .library
            .update_queue_position(2, Some("tr-fx-stale".into()), 999, "web".into())
            .await
            .unwrap()
    );
    assert!(
        state
            .library
            .update_queue_position(2, Some("tr-fx-2".into()), 500, "web".into())
            .await
            .unwrap()
    );
    let saved = state.library.queue(2).await.unwrap().unwrap();
    assert_eq!(saved.track_ids, ids(&["1", "2"]));
    assert_eq!(saved.current_id.as_deref(), Some("tr-fx-2"));
    assert_eq!(saved.position_ms, 500);
}

#[tokio::test]
async fn 收藏批量包含检查保持顺序并限制数量() {
    let (_dir, state) = fixture().await;
    let items = vec![
        StarItem::Track {
            track_id: "tr-fx-1".into(),
        },
        StarItem::Track {
            track_id: "tr-fx-2".into(),
        },
    ];
    state
        .library
        .set_stars(StarsSetRequest {
            user_id: 2,
            starred: true,
            items: vec![items[1].clone()],
        })
        .await
        .unwrap();
    assert_eq!(
        state
            .library
            .stars_contains(2, items.clone())
            .await
            .unwrap(),
        vec![false, true]
    );
    assert_code(
        state
            .library
            .stars_contains(2, vec![items[0].clone(); 201])
            .await,
        ErrorCode::BadRequest,
    );
}

#[tokio::test]
async fn 播放队列私有可为空且缺失曲目整笔拒绝() {
    let (_dir, state) = fixture().await;
    assert!(state.library.queue(2).await.unwrap().is_none());
    let queue = Queue {
        track_ids: ids(&["1", "2"]),
        current_id: Some("tr-fx-2".into()),
        position_ms: 1234,
        changed_at: -1,
        changed_by: "播放器".into(),
    };
    state
        .library
        .put_queue(QueuePutRequest {
            user_id: 2,
            queue: queue.clone(),
        })
        .await
        .unwrap();
    let saved = state.library.queue(2).await.unwrap().unwrap();
    assert_eq!(saved.track_ids, queue.track_ids);
    assert_eq!(saved.position_ms, 1234);
    assert!(saved.changed_at > 0);
    assert!(state.library.queue(3).await.unwrap().is_none());
    let invalid = Queue {
        track_ids: ids(&["1", "missing"]),
        current_id: None,
        ..queue.clone()
    };
    assert_code(
        state
            .library
            .put_queue(QueuePutRequest {
                user_id: 2,
                queue: invalid,
            })
            .await,
        ErrorCode::NotFound,
    );
    let invalid = Queue {
        current_id: Some("tr-fx-5".into()),
        ..queue.clone()
    };
    assert_code(
        state
            .library
            .put_queue(QueuePutRequest {
                user_id: 2,
                queue: invalid,
            })
            .await,
        ErrorCode::BadRequest,
    );
    assert_eq!(
        state.library.queue(2).await.unwrap().unwrap().track_ids,
        queue.track_ids
    );
}

#[tokio::test]
async fn 资料库聚合最近两百条原始记录并区分全局搜索与用户搜索() {
    let (_dir, state) = fixture().await;
    state.library.create(create(2, ids(&["1"]))).await.unwrap();
    state.library.create(create(3, ids(&["2"]))).await.unwrap();
    let mut public = create(3, ids(&["3"]));
    public.public = Some(true);
    state.library.create(public).await.unwrap();
    let prepared = state
        .catalog
        .prepare_tracks(&ids(&["4", "5"]))
        .await
        .unwrap();
    state
        .db
        .main_write_tx(move |tx| {
            prepared.persist_in(tx)?;
            tx.execute(
                "INSERT INTO history(user_id,track_id,played_at) VALUES(2,'tr-fx-4',1)",
                [],
            )?;
            for at in 2..=201 {
                tx.execute(
                    "INSERT INTO history(user_id,track_id,played_at) VALUES(2,'tr-fx-5',?1)",
                    [at],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        state.library.tracks(2).await.unwrap(),
        ids(&["1", "3", "5"])
    );
    assert_eq!(
        state
            .library
            .contains(2, ids(&["5", "2", "1", "1"]))
            .await
            .unwrap(),
        ids(&["5", "1"])
    );
    assert_eq!(
        state
            .library
            .search(LibrarySearchRequest {
                query: "测试".into(),
                limit: 50,
                offset: 0
            })
            .await
            .unwrap()
            .len(),
        5
    );
    let scoped = state.library.search_for(2, "测试", 1, 0).await.unwrap();
    assert_eq!(scoped.total, Some(3));
    assert!(scoped.items.iter().all(|track| track.extra.is_none()));
    assert!(
        state
            .library
            .search_for(2, "测试", 1, 3)
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[derive(Default)]
struct FakeSonglists {
    tracks: Mutex<Vec<Track>>,
    failed: AtomicBool,
}
#[async_trait]
impl Songlists for FakeSonglists {
    async fn fetch(&self, _platform: &str, _id: &str) -> Result<RemotePlaylist> {
        if self.failed.load(Ordering::Acquire) {
            return Err(LibraryError::new(ErrorCode::Upstream, "测试失败"));
        }
        Ok(RemotePlaylist {
            name: "远端测试歌单".into(),
            tracks: self.tracks.lock().unwrap().clone(),
            skipped: 0,
        })
    }
}
fn import_input() -> ImportRequest {
    serde_json::from_value(json!({"platform":"fx","input":"list-1"})).unwrap()
}
fn songlist_page(
    keys: &[&str],
    total: Option<u64>,
    page_size: u32,
    has_more: bool,
) -> SonglistResponse {
    SonglistResponse {
        page: Page {
            items: keys
                .iter()
                .map(|key| Track {
                    id: None,
                    ..track(key)
                })
                .collect(),
            total,
            has_more,
        },
        info: SonglistInfo {
            name: "远端测试歌单".into(),
            cover: None,
            author: None,
            description: None,
        },
        page_size,
    }
}
async fn import_pages(
    state: &AppState,
    pages: Vec<SonglistResponse>,
    input: ImportRequest,
) -> Result<ImportResult> {
    let catalog = songlist_catalog(state.db.clone(), pages);
    state
        .library
        .set_songlists(Arc::new(CatalogSonglists(catalog.clone())));
    let result = state.library.import(2, input).await;
    catalog.shutdown().await;
    result
}

#[tokio::test]
async fn 整包在线歌单过滤与去重后仍完整导入并记录跳过数() {
    let (_dir, state) = fixture().await;
    let result = import_pages(
        &state,
        vec![songlist_page(&["1", "2", "1"], Some(6), 0, false)],
        import_input(),
    )
    .await
    .unwrap();
    assert_eq!(result.added, 2);
    assert_eq!(result.skipped, 4);
    assert_eq!(result.playlists[0].track_count, 2);
    assert_eq!(
        state
            .library
            .get(2, &result.playlists[0].id)
            .await
            .unwrap()
            .track_ids,
        Some(ids(&["1", "2"]))
    );
}

#[tokio::test]
async fn 多页歌单过滤且尾页全重复时按覆盖页数判定完整() {
    let (_dir, state) = fixture().await;
    let result = import_pages(
        &state,
        vec![
            songlist_page(&["1", "2"], Some(9), 3, true),
            songlist_page(&["2", "3"], Some(9), 3, true),
            // 覆盖计算使用第一页的分页大小，而非尾页返回的有效条数。
            songlist_page(&["1", "3"], Some(9), 2, false),
        ],
        import_input(),
    )
    .await
    .unwrap();
    assert_eq!(result.added, 3);
    assert_eq!(result.skipped, 6);
    assert_eq!(
        state
            .library
            .get(2, &result.playlists[0].id)
            .await
            .unwrap()
            .track_ids,
        Some(ids(&["1", "2", "3"]))
    );
}

#[tokio::test]
async fn 在线歌单总数未知时仅统计实际丢弃的重复项() {
    let (_dir, state) = fixture().await;
    for pages in [
        vec![songlist_page(&["1", "2", "1"], None, 0, false)],
        vec![
            songlist_page(&["1", "2"], None, 2, true),
            songlist_page(&["2", "3"], None, 2, false),
        ],
    ] {
        let expected = if pages.len() == 1 { 2 } else { 3 };
        let result = import_pages(&state, pages, import_input()).await.unwrap();
        assert_eq!(result.added, expected);
        assert_eq!(result.skipped, 1);
    }
}

#[tokio::test]
async fn 分页覆盖总数时允许空页或顺序不同的全重复尾页() {
    let (_dir, state) = fixture().await;
    for tail in [Vec::new(), vec!["2", "1"]] {
        let result = import_pages(
            &state,
            vec![
                songlist_page(&["1", "2"], Some(4), 2, true),
                songlist_page(&tail, Some(4), 2, false),
            ],
            import_input(),
        )
        .await
        .unwrap();
        assert_eq!(result.added, 2);
        assert_eq!(result.skipped, 2);
    }
}

#[tokio::test]
async fn 在线空歌单在总数未知或为零时允许抓取完成() {
    let (_dir, state) = fixture().await;
    for total in [None, Some(0)] {
        let catalog = songlist_catalog(state.db.clone(), vec![songlist_page(&[], total, 0, false)]);
        let result = CatalogSonglists(catalog.clone())
            .fetch("fx", "list-1")
            .await;
        catalog.shutdown().await;
        let remote = result.unwrap();
        assert!(remote.tracks.is_empty());
        assert_eq!(remote.skipped, 0);
    }
}

#[tokio::test]
async fn 在线歌单提前结束重复分页或无效续页整笔拒绝() {
    let (_dir, state) = fixture().await;
    let incomplete = "平台未完整返回在线歌单，未保存任何变更";
    let repeated = "在线歌单返回重复分页，未保存任何变更";
    let no_new_tracks = "在线歌单返回空页或重复分页，未保存任何变更";
    let invalid_page = "在线歌单分页信息无效";
    let cases = [
        (
            "未覆盖总数便结束",
            vec![
                songlist_page(&["1", "2"], Some(7), 3, true),
                songlist_page(&["3"], Some(7), 3, false),
            ],
            incomplete,
        ),
        (
            "尾页原样重复第一页",
            vec![
                songlist_page(&["1", "2"], Some(4), 2, true),
                songlist_page(&["1", "2"], Some(4), 2, false),
            ],
            repeated,
        ),
        (
            "中间页原样重复第一页",
            vec![
                songlist_page(&["1", "2"], Some(6), 2, true),
                songlist_page(&["1", "2"], Some(6), 2, true),
            ],
            repeated,
        ),
        (
            "重复非相邻旧页",
            vec![
                songlist_page(&["1"], Some(6), 1, true),
                songlist_page(&["2"], Some(6), 1, true),
                songlist_page(&["1"], Some(6), 1, true),
            ],
            repeated,
        ),
        (
            "顺序不同但无新增仍声称有下一页",
            vec![
                songlist_page(&["1", "2"], Some(6), 2, true),
                songlist_page(&["2", "1"], Some(6), 2, true),
            ],
            no_new_tracks,
        ),
        (
            "第一页为空却有下一页",
            vec![songlist_page(&[], Some(4), 2, true)],
            no_new_tracks,
        ),
        (
            "后续页为空却有下一页",
            vec![
                songlist_page(&["1", "2"], Some(6), 2, true),
                songlist_page(&[], Some(6), 2, true),
            ],
            no_new_tracks,
        ),
        (
            "整包歌单声称有下一页",
            vec![songlist_page(&["1"], Some(4), 0, true)],
            invalid_page,
        ),
        (
            "后续续页的分页大小为零",
            vec![
                songlist_page(&["1"], Some(6), 2, true),
                songlist_page(&["2"], Some(6), 0, true),
            ],
            invalid_page,
        ),
        (
            "整包总数为正却没有曲目",
            vec![songlist_page(&[], Some(1), 0, false)],
            incomplete,
        ),
        (
            "分页覆盖总数却没有曲目",
            vec![songlist_page(&[], Some(1), 1, false)],
            incomplete,
        ),
        (
            "分页期间总数变化",
            vec![
                songlist_page(&["1"], Some(4), 2, true),
                songlist_page(&["2"], Some(5), 2, false),
            ],
            "在线歌单在分页期间发生变化",
        ),
    ];
    for (case, pages, message) in cases {
        let error = match import_pages(&state, pages, import_input()).await {
            Err(error) => error,
            Ok(_) => panic!("无效分页必须拒绝"),
        };
        assert_eq!(error.0.code, ErrorCode::Upstream, "{case}");
        assert_eq!(error.0.message, message, "{case}");
        assert!(state.library.list(2).await.unwrap().is_empty(), "{case}");
    }
    state
        .db
        .main_read_tx(|tx| {
            assert_eq!(
                tx.query_row("SELECT count(*) FROM tracks", [], |row| row
                    .get::<_, i64>(0))?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn 在线歌单超过两千首明确拒绝而不静默截断() {
    let (_dir, state) = fixture().await;
    let mut page = songlist_page(&[], Some((PLAYLIST_TRACKS_MAX + 1) as u64), 0, false);
    page.page.items = (0..=PLAYLIST_TRACKS_MAX)
        .map(|index| Track {
            id: None,
            ..track(&index.to_string())
        })
        .collect();
    assert_code(
        import_pages(&state, vec![page], import_input()).await,
        ErrorCode::LimitExceeded,
    );
    assert!(state.library.list(2).await.unwrap().is_empty());
    state
        .db
        .main_read_tx(|tx| {
            assert_eq!(
                tx.query_row("SELECT count(*) FROM tracks", [], |row| row
                    .get::<_, i64>(0))?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn 远端与文件自带名称自动清理控制字符并按字符限长() {
    let (_dir, state) = fixture().await;
    for (raw, expected) in [
        (" \n远端\u{1}歌单\t ".into(), "远端 歌单".into()),
        ("歌".repeat(120), "歌".repeat(100)),
        (format!("{}  后缀", "歌".repeat(99)), "歌".repeat(99)),
        (" \n\t\u{0} ".into(), "导入歌单".into()),
    ] {
        let mut page = songlist_page(&["1"], Some(1), 0, false);
        page.info.name = raw.clone();
        let online = import_pages(&state, vec![page], import_input())
            .await
            .unwrap();
        assert_eq!(online.playlists[0].name, expected);
        let input = serde_json::from_value(json!({
            "text": json!({"name":raw,"trackIds":ids(&["1"])}).to_string(),
        }))
        .unwrap();
        let file = state.library.import(2, input).await.unwrap();
        assert_eq!(file.playlists[0].name, expected);
        assert!(file.playlists[0].name.chars().count() <= 100);
        assert!(!file.playlists[0].name.chars().any(char::is_control));
    }
}

#[tokio::test]
async fn 新建导入的用户自定义名称仍严格校验() {
    let (_dir, state) = fixture().await;
    for custom in [
        String::new(),
        " \n\t ".into(),
        "自定义\n名称".into(),
        "歌".repeat(101),
        "名称\u{0}".into(),
    ] {
        let mut input = import_input();
        input.name = Some(custom.clone());
        assert_code(
            import_pages(
                &state,
                vec![songlist_page(&["1"], Some(1), 0, false)],
                input,
            )
            .await,
            ErrorCode::BadRequest,
        );
        let input = serde_json::from_value(json!({
            "text": json!({"name":"文件名称","trackIds":ids(&["1"])}).to_string(),
            "name": custom,
        }))
        .unwrap();
        assert_code(state.library.import(2, input).await, ErrorCode::BadRequest);
    }
    assert!(state.library.list(2).await.unwrap().is_empty());
    let mut page = songlist_page(&["1"], Some(1), 0, false);
    page.info.name = format!("\n{}", "来源".repeat(100));
    let mut input = import_input();
    input.name = Some(" 用户自定义 ".into());
    let result = import_pages(&state, vec![page], input).await.unwrap();
    assert_eq!(result.playlists[0].name, "用户自定义");
}

#[tokio::test]
async fn 追加导入忽略远端文件与自定义名称的限制() {
    let (_dir, state) = fixture().await;
    let playlist = state.library.create(create(2, ids(&["1"]))).await.unwrap();
    let mut page = songlist_page(&["1", "2"], Some(2), 0, false);
    page.info.name = format!("\n{}\u{0}", "远端".repeat(100));
    let mut input = import_input();
    input.target_id = Some(playlist.id.clone());
    input.expected_revision = Some(playlist.revision);
    input.name = Some("自定义\n名称".into());
    let online = import_pages(&state, vec![page], input).await.unwrap();
    assert_eq!(online.added, 1);
    assert_eq!(online.playlists[0].name, playlist.name);
    let input = serde_json::from_value(json!({
        "text":json!({"name":format!("\n{}\u{0}", "文件".repeat(100)),"trackIds":ids(&["2","3"])}).to_string(),
        "targetId":playlist.id,
        "expectedRevision":online.playlists[0].revision,
        "name":"歌".repeat(101),
    }))
    .unwrap();
    let file = state.library.import(2, input).await.unwrap();
    assert_eq!(file.added, 1);
    assert_eq!(file.playlists[0].name, playlist.name);
    assert_eq!(
        state.library.get(2, &playlist.id).await.unwrap().track_ids,
        Some(ids(&["1", "2", "3"]))
    );
}

#[tokio::test]
async fn 在线导入与文本追加支持去重和版本冲突() {
    let (_dir, state) = fixture().await;
    let remote = Arc::new(FakeSonglists::default());
    *remote.tracks.lock().unwrap() = vec![track("1"), track("2"), track("1")];
    state.library.set_songlists(remote);
    let result = state.library.import(2, import_input()).await.unwrap();
    assert_eq!(result.added, 2);
    let playlist = &result.playlists[0];
    let input: ImportRequest = serde_json::from_value(json!({"text":"tr-fx-2\ntr-fx-3","targetId":playlist.id,"expectedRevision":playlist.revision})).unwrap();
    assert_eq!(
        state.library.import(2, input.clone()).await.unwrap().added,
        1
    );
    assert_code(state.library.import(2, input).await, ErrorCode::Conflict);
    assert_code(
        state
            .library
            .import(
                3,
                serde_json::from_value(json!({"text":"tr-fx-1","targetId":playlist.id})).unwrap(),
            )
            .await,
        ErrorCode::Forbidden,
    );
}

#[tokio::test]
async fn 洛雪旧版和压缩新版列表导入保留平台附带数据() {
    let (_dir, state) = fixture().await;
    let content = json!({"type":"playList_v2","data":[{"id":"love","name":"list__name_love","list":[{"source":"wy","name":"导入歌曲","singer":"歌手","interval":"03:00","meta":{"songId":"123","albumName":"专辑","qualitys":[{"type":"320k"}],"_qualitys":{},"picUrl":""}},{"source":"local","name":"本地歌曲"}]}]});
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut encoder, content.to_string().as_bytes()).unwrap();
    let bytes = encoder.finish().unwrap();
    let result = state
        .library
        .import(
            2,
            serde_json::from_value(json!({"dataB64":STANDARD.encode(bytes)})).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(result.skipped, 1);
    assert_eq!(result.playlists[0].name, "我的收藏");
    assert_eq!(result.playlists[0].duration_ms, 180_000);
    let track = state.catalog.track("tr-wy-123", true).await.unwrap();
    assert_eq!(track.extra.unwrap()["songmid"], "123");
    let old = json!({"type":"allData","data":{"defaultList":{"list":[{"source":"kg","songmid":"ignored","hash":"ab12","name":"旧版歌曲","singer":"歌手","interval":"01:00","_types":{"flac":{}}}]}}});
    assert_eq!(
        state
            .library
            .import(
                2,
                serde_json::from_value(json!({"text":old.to_string()})).unwrap()
            )
            .await
            .unwrap()
            .playlists[0]
            .track_count,
        1
    );
}

#[tokio::test]
async fn 导入缺失曲目不会创建歌单() {
    let (_dir, state) = fixture().await;
    let input: ImportRequest = serde_json::from_value(
        json!({"text":json!({"trackIds":["tr-fx-1","tr-fx-missing"]}).to_string()}),
    )
    .unwrap();
    assert_code(state.library.import(2, input).await, ErrorCode::NotFound);
    assert!(state.library.list(2).await.unwrap().is_empty());
    state
        .db
        .main_read_tx(|tx| {
            assert_eq!(
                tx.query_row("SELECT count(*) FROM tracks", [], |row| row
                    .get::<_, i64>(0))?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn 真正多列表导入后段失败整批回滚元数据与歌单() {
    let (_dir, state) = fixture().await;
    state
        .db
        .main_write_tx(|tx| {
            tx.execute_batch("CREATE TRIGGER reject_second BEFORE INSERT ON playlists WHEN NEW.name='失败列表' BEGIN SELECT RAISE(ABORT,'测试第二列表失败'); END;")?;
            Ok(())
        })
        .await
        .unwrap();
    let lists = json!({"type":"playList","data":[
        {"name":"第一列表","list":[{"source":"wy","songmid":"123","name":"第一歌曲","singer":"歌手","interval":"01:00"}]},
        {"name":"失败列表","list":[{"source":"wy","songmid":"456","name":"第二歌曲","singer":"歌手","interval":"01:00"}]}
    ]});
    assert_code(
        state
            .library
            .import(
                2,
                serde_json::from_value(json!({"text":lists.to_string()})).unwrap(),
            )
            .await,
        ErrorCode::Internal,
    );
    state
        .db
        .main_read_tx(|tx| {
            for table in ["tracks", "playlists", "playlist_tracks", "playlist_history"] {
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
}

#[tokio::test]
async fn 订阅已见集合不会复活被用户删除的曲目() {
    let (_dir, state) = fixture().await;
    let remote = Arc::new(FakeSonglists::default());
    *remote.tracks.lock().unwrap() = vec![track("1"), track("2")];
    state.library.set_songlists(remote.clone());
    let playlist = state.library.create(create(2, ids(&["3"]))).await.unwrap();
    state
        .library
        .put_subscription(
            2,
            &playlist.id,
            SubscriptionInput {
                platform: "fx".into(),
                input: "list-1".into(),
                auto: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        state
            .library
            .sync_subscription(2, &playlist.id, None, None)
            .await
            .unwrap()
            .added,
        2
    );
    state
        .library
        .remove(PlaylistsTracksRemoveRequest {
            user_id: 2,
            id: playlist.id.clone(),
            track_ids: ids(&["1"]),
        })
        .await
        .unwrap();
    *remote.tracks.lock().unwrap() = vec![track("2")];
    assert_eq!(
        state
            .library
            .sync_subscription(2, &playlist.id, None, None)
            .await
            .unwrap()
            .added,
        0
    );
    *remote.tracks.lock().unwrap() = vec![track("1"), track("2"), track("4")];
    assert_eq!(
        state
            .library
            .sync_subscription(2, &playlist.id, None, None)
            .await
            .unwrap()
            .added,
        1
    );
    assert_eq!(
        state.library.get(2, &playlist.id).await.unwrap().track_ids,
        Some(ids(&["3", "2", "4"]))
    );
    state
        .library
        .put_subscription(
            2,
            &playlist.id,
            SubscriptionInput {
                platform: String::new(),
                input: String::new(),
                auto: false,
            },
        )
        .await
        .unwrap();
    assert!(
        state
            .library
            .subscription(2, &playlist.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn 订阅失败指数退避成功复位且迟到失败不能覆盖新配置() {
    let (_dir, state) = fixture().await;
    let remote = Arc::new(FakeSonglists::default());
    remote.failed.store(true, Ordering::Release);
    state.library.set_songlists(remote.clone());
    let playlist = state.library.create(create(2, Vec::new())).await.unwrap();
    let input = SubscriptionInput {
        platform: "fx".into(),
        input: "list-1".into(),
        auto: true,
    };
    state
        .library
        .put_subscription(2, &playlist.id, input.clone())
        .await
        .unwrap();
    for failures in 1..=2 {
        assert_code(
            state
                .library
                .sync_subscription(2, &playlist.id, None, None)
                .await,
            ErrorCode::Upstream,
        );
        let sub = state
            .library
            .subscription(2, &playlist.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sub.failures, failures);
        assert!(sub.error.is_some());
        assert!(sub.next_at.unwrap() >= now_ms() + 3_600_000 * i64::from(failures) - 1000);
    }
    let stale = state
        .library
        .subscription(2, &playlist.id)
        .await
        .unwrap()
        .unwrap();
    let fresh = state
        .library
        .put_subscription(
            2,
            &playlist.id,
            SubscriptionInput {
                input: "list-2".into(),
                ..input
            },
        )
        .await
        .unwrap()
        .unwrap();
    state
        .db
        .library_subscription_failed(stale, "upstream".into())
        .await
        .unwrap();
    assert_eq!(
        state
            .library
            .subscription(2, &playlist.id)
            .await
            .unwrap()
            .unwrap()
            .version,
        fresh.version
    );
    remote.failed.store(false, Ordering::Release);
    *remote.tracks.lock().unwrap() = vec![track("1")];
    let result = state
        .library
        .sync_subscription(2, &playlist.id, None, None)
        .await
        .unwrap();
    assert_eq!(result.subscription.failures, 0);
    assert!(result.subscription.error.is_none());
    assert!(result.subscription.next_at.unwrap() >= now_ms() + 86_400_000 - 1000);
}

struct PausedSonglists {
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
    calls: AtomicUsize,
}
impl PausedSonglists {
    fn new() -> Self {
        Self {
            entered: tokio::sync::Notify::new(),
            resume: tokio::sync::Notify::new(),
            calls: AtomicUsize::new(0),
        }
    }
}
#[async_trait]
impl Songlists for PausedSonglists {
    async fn fetch(&self, _platform: &str, _id: &str) -> Result<RemotePlaylist> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        self.entered.notify_one();
        self.resume.notified().await;
        Ok(RemotePlaylist {
            name: "在途测试列表".into(),
            tracks: vec![track("4")],
            skipped: 0,
        })
    }
}

#[tokio::test]
async fn 在途订阅结果不能覆盖新配置且不永久保存曲目() {
    let (_dir, state) = fixture().await;
    let remote = Arc::new(PausedSonglists::new());
    state.library.set_songlists(remote.clone());
    let playlist = state.library.create(create(2, ids(&["1"]))).await.unwrap();
    let input = SubscriptionInput {
        platform: "fx".into(),
        input: "list-1".into(),
        auto: true,
    };
    state
        .library
        .put_subscription(2, &playlist.id, input.clone())
        .await
        .unwrap();
    let library = state.library.clone();
    let id = playlist.id.clone();
    let task = tokio::spawn(async move { library.sync_subscription(2, &id, None, None).await });
    tokio::time::timeout(std::time::Duration::from_secs(2), remote.entered.notified())
        .await
        .unwrap();
    let fresh = state
        .library
        .put_subscription(
            2,
            &playlist.id,
            SubscriptionInput {
                input: "list-2".into(),
                ..input
            },
        )
        .await
        .unwrap()
        .unwrap();
    remote.resume.notify_one();
    assert_code(task.await.unwrap(), ErrorCode::Conflict);
    assert_eq!(
        state
            .library
            .subscription(2, &playlist.id)
            .await
            .unwrap()
            .unwrap()
            .version,
        fresh.version
    );
    assert_eq!(
        state.library.get(2, &playlist.id).await.unwrap().track_ids,
        Some(ids(&["1"]))
    );
    state
        .db
        .main_read_tx(|tx| {
            assert_eq!(
                tx.query_row(
                    "SELECT count(*) FROM tracks WHERE id='tr-fx-4'",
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
async fn 到期列表排队期间暂停自动同步不再抓取() {
    let (_dir, state) = fixture().await;
    let remote = Arc::new(PausedSonglists::new());
    state.library.set_songlists(remote.clone());
    let first = state.library.create(create(2, Vec::new())).await.unwrap();
    let second = state.library.create(create(2, Vec::new())).await.unwrap();
    let input = SubscriptionInput {
        platform: "fx".into(),
        input: "list-1".into(),
        auto: true,
    };
    for playlist in [&first, &second] {
        state
            .library
            .put_subscription(2, &playlist.id, input.clone())
            .await
            .unwrap();
    }
    let first_id = first.id.clone();
    let second_id = second.id.clone();
    state
        .db
        .main_write_tx(move |tx| {
            tx.execute(
                "UPDATE playlist_subscriptions SET next_at=0 WHERE playlist_id=?1",
                [first_id],
            )?;
            tx.execute(
                "UPDATE playlist_subscriptions SET next_at=1 WHERE playlist_id=?1",
                [second_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let library = state.library.clone();
    let task = tokio::spawn(async move { library.run_due().await });
    tokio::time::timeout(std::time::Duration::from_secs(2), remote.entered.notified())
        .await
        .unwrap();
    state
        .library
        .put_subscription(
            2,
            &second.id,
            SubscriptionInput {
                auto: false,
                ..input
            },
        )
        .await
        .unwrap();
    remote.resume.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(remote.calls.load(Ordering::Acquire), 1);
    assert_eq!(
        state.library.get(2, &second.id).await.unwrap().track_count,
        0
    );
}

#[tokio::test]
async fn 到期订阅后台任务可以正常取消并回收() {
    struct Blocked(tokio::sync::Notify);
    #[async_trait]
    impl Songlists for Blocked {
        async fn fetch(&self, _platform: &str, _id: &str) -> Result<RemotePlaylist> {
            self.0.notify_one();
            std::future::pending().await
        }
    }
    let (_dir, state) = fixture().await;
    let remote = Arc::new(Blocked(tokio::sync::Notify::new()));
    state.library.set_songlists(remote.clone());
    let playlist = state.library.create(create(2, Vec::new())).await.unwrap();
    state
        .library
        .put_subscription(
            2,
            &playlist.id,
            SubscriptionInput {
                platform: "fx".into(),
                input: "list-1".into(),
                auto: true,
            },
        )
        .await
        .unwrap();
    state
        .db
        .main_write_tx(move |tx| {
            tx.execute(
                "UPDATE playlist_subscriptions SET next_at=0 WHERE playlist_id=?1",
                [playlist.id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    state.library.start();
    tokio::time::timeout(std::time::Duration::from_secs(2), remote.0.notified())
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), state.library.shutdown())
        .await
        .unwrap();
}

#[test]
fn 歌单链接仅离线提取五平台官方完整歌单标识() {
    let cases = [
        ("wy", "分享 https://music.163.com/#/playlist?id=123", "123"),
        ("wy", "http://music.163.com/playlist/123", "123"),
        ("wy", "https://y.music.163.com/m/playlist/123", "123"),
        ("wy", "https://music.163.com/my/m/music/playlist/123", "123"),
        (
            "wy",
            "https://music.163.com/#/my/m/music/playlist?id=123",
            "123",
        ),
        (
            "wy",
            "https://music.163.com/#/discover/toplist?id=123",
            "123",
        ),
        (
            "wy",
            "https://music.163.com/m/discover/toplist?id=123",
            "123",
        ),
        ("wy", "https://y.music.163.com/m/playlist?id=123", "123"),
        ("tx", "https://y.qq.com/n/ryqq/playlist/456", "456"),
        ("tx", "https://y.qq.com/n/ryqq_v2/playlist/456", "456"),
        ("tx", "https://y.qq.com/n/yqq/playsquare/456.html", "456"),
        (
            "tx",
            "https://y.qq.com/n/ryqq_v2/playsquare/456.html",
            "456",
        ),
        (
            "tx",
            "https://i.y.qq.com/n/m/detail/taoge/index.html?disstid=456",
            "456",
        ),
        (
            "tx",
            "https://c.y.qq.com/n2/m/share/details/taoge.html?tid=456",
            "456",
        ),
        ("tx", "https://y.qq.com/n/ryqq/playlist?id=456", "456"),
        (
            "tx",
            "https://y.qq.com/n/ryqq_v2/playlist?disstid=456",
            "456",
        ),
        ("tx", "https://y.qq.com/w/taoge.html?id=456", "456"),
        ("tx", "https://y.qq.com/qzone/qqmusic.html?tid=456", "456"),
        ("kw", "https://www.kuwo.cn/playlist_detail/789", "789"),
        ("kw", "https://kuwo.cn/playlist_detail/789.html", "789"),
        ("kw", "https://m.kuwo.cn/h5app/playlist/789", "789"),
        ("kw", "https://www.kuwo.cn/h5app/playlist/789.html", "789"),
        ("kw", "https://www.kuwo.cn/playlist/789.html", "789"),
        ("kw", "https://www.kuwo.cn/playlist_detail?pid=789", "789"),
        ("kw", "https://m.kuwo.cn/h5app/playlist?id=789", "789"),
        (
            "kg",
            "https://www.kugou.com/yy/special/single/123.html",
            "id_123",
        ),
        ("kg", "https://kugou.com/plist/list/123.html", "id_123"),
        (
            "kg",
            "https://m.kugou.com/share/gcid_ab12_34/detail",
            "gcid_ab12_34",
        ),
        (
            "kg",
            "https://m3ws.kugou.com/share?global_collection_id=collection_AB12_34",
            "collection_AB12_34",
        ),
        (
            "kg",
            "https://www.kugou.com/share?gcid=gcid_ab12_34",
            "gcid_ab12_34",
        ),
        (
            "kg",
            "https://m.kugou.com/share?id=gcid_ab12_34",
            "gcid_ab12_34",
        ),
        (
            "kg",
            "https://m.kugou.com/plist/list?specialid=123",
            "id_123",
        ),
        ("mg", "https://music.migu.cn/v3/music/playlist/246", "246"),
        (
            "mg",
            "https://music.migu.cn/v3/music/playlist/246.html",
            "246",
        ),
        ("mg", "https://m.music.migu.cn/playlist/246.html", "246"),
        (
            "mg",
            "https://music.migu.cn/v5/#/playlist?playlistId=246",
            "246",
        ),
        (
            "mg",
            "https://music.migu.cn/v3/music/playlist?id=246",
            "246",
        ),
        (
            "mg",
            "https://h5.nf.migu.cn/app/v4/p/share/playlist/index.html?playlistId=246",
            "246",
        ),
        (
            "mg",
            "https://h5.nf.migu.cn/app/v4/p/share/playlist/index.html?id=246",
            "246",
        ),
    ];
    for (platform, link, id) in cases {
        let expected = (platform.to_owned(), id.to_owned());
        assert_eq!(parse_remote(None, link).unwrap(), expected, "{link}");
        assert_eq!(
            parse_remote(Some(platform), link).unwrap(),
            expected,
            "{link}"
        );
        if let Some((path, query)) = link.split_once('?') {
            for suffix in ["/", "///"] {
                let trailing_slash = format!("{path}{suffix}?{query}");
                assert_eq!(
                    parse_remote(None, &trailing_slash).unwrap(),
                    expected,
                    "{trailing_slash}"
                );
                assert_eq!(
                    parse_remote(Some(platform), &trailing_slash).unwrap(),
                    expected,
                    "{trailing_slash}"
                );
            }
        }
    }
}

#[test]
fn 分享文案的中英文括号与标点不会粘入歌单标识() {
    for (opening, closing) in [
        ("（", "）"),
        ("(", ")"),
        ("【", "】"),
        ("《", "》"),
        ("「", "」"),
    ] {
        let text = format!(
            "分享歌单{opening}https://music.163.com/#/my/m/music/playlist?id=123{closing}点击收听"
        );
        assert_eq!(
            parse_remote(None, &text).unwrap(),
            ("wy".into(), "123".into())
        );
    }
    for separator in "<>\"'()[]{}（）【】《》「」，。、；;！!？".chars() {
        let text = format!("分享 https://y.qq.com/w/taoge.html?id=456{separator}点击收听");
        assert_eq!(
            parse_remote(None, &text).unwrap(),
            ("tx".into(), "456".into()),
            "{separator}"
        );
    }
}

#[test]
fn 歌单链接仍拒绝私网未知域名短链平台不一致端口与凭据() {
    for (platform, link) in [
        (None, "https://127.0.0.1/playlist?id=123"),
        (None, "http://10.0.0.1/playlist?id=123"),
        (None, "https://192.168.1.1/playlist?id=123"),
        (None, "https://localhost/playlist?id=123"),
        (None, "https://[::1]/playlist?id=123"),
        (None, "https://evil.invalid/playlist?id=123"),
        (None, "https://music.163.com.evil.invalid/playlist?id=123"),
        (None, "https://163cn.tv/abc"),
        (None, "https://url.cn/abc"),
        (None, "https://c6.y.qq.com/abc"),
        (None, "https://c.y.qq.com/base/fcgi-bin/u?__=abc"),
        (None, "https://kugou.com/t/abc"),
        (Some("wy"), "https://y.qq.com/n/ryqq_v2/playlist/456"),
        (Some("kw"), "https://music.migu.cn/playlist/246"),
        (Some("fx"), "https://www.kuwo.cn/playlist_detail/789"),
        (None, "https://user:pass@music.163.com/playlist?id=123"),
        (None, "https://user@music.163.com/playlist?id=123"),
        (None, "https://@music.163.com/playlist?id=123"),
        (None, "https://music.163.com:8443/playlist?id=123"),
        (None, "https://music.163.com:443/playlist?id=123"),
        (None, "http://music.163.com:80/playlist?id=123"),
        (None, "https:///music.163.com/playlist?id=123"),
        (None, "https://music.163.com/#/playlist"),
        (None, "https://music.163.com/artist/?id=123"),
        (None, "https://y.qq.com/artist/?id=456"),
        (None, "https://www.kuwo.cn/artist/?pid=789"),
        (None, "https://kugou.com/share/?specialid=123"),
        (None, "https://music.migu.cn/artist/?playlistId=246"),
        (None, "https://y.qq.com/n/ryqq_v2/playlist/0"),
        (None, "https://www.kuwo.cn/playlist_detail/abc"),
        (None, "https://www.kugou.com/yy/special/single/0.html"),
        (None, "https://kugou.com/share/gcid_bad-id"),
        (
            None,
            "https://kugou.com/share?global_collection_id=collection_",
        ),
        (None, "https://kugou.com/share?gcid=gcid_中"),
        (None, "https://kugou.com/share?specialid=123"),
        (None, "https://music.migu.cn/playlist/0"),
        (None, "https://music.migu.cn/playlist?pid=123"),
    ] {
        let error = parse_remote(platform, link).unwrap_err();
        assert_eq!(error.0.code, ErrorCode::BadRequest, "{link}");
        assert!(!error.0.message.is_empty(), "{link}");
    }
    assert_eq!(
        parse_remote(None, "https://163cn.tv/abc")
            .unwrap_err()
            .0
            .message,
        "仅解析受支持平台的完整歌单链接，短链接请先在浏览器展开"
    );
}

#[test]
fn 链接中的数字与酷狗集合标识严格遵守长度和字符格式() {
    for link in [
        "https://music.163.com/playlist?id=",
        "https://y.qq.com/w/taoge.html?id=",
        "https://www.kuwo.cn/playlist_detail?pid=",
        "https://music.migu.cn/playlist?playlistId=",
    ] {
        for id in ["1", "0001", "12345678901234567890"] {
            assert_eq!(parse_remote(None, &format!("{link}{id}")).unwrap().1, id);
        }
        for id in [
            "",
            "0",
            "000",
            "123456789012345678901",
            "123abc",
            "-1",
            "１２３",
        ] {
            assert_code(
                parse_remote(None, &format!("{link}{id}")),
                ErrorCode::BadRequest,
            );
        }
    }
    for (prefix, key) in [("gcid_", "gcid"), ("collection_", "global_collection_id")] {
        for length in [prefix.len() + 1, 128] {
            let id = format!("{prefix}{}", "A".repeat(length - prefix.len()));
            let link = format!("https://kugou.com/share?{key}={id}");
            assert_eq!(parse_remote(None, &link).unwrap(), ("kg".into(), id));
        }
        for id in [
            prefix.to_owned(),
            format!("{prefix}{}", "A".repeat(129 - prefix.len())),
            format!("{prefix}bad-id"),
            format!("{prefix}中"),
            format!("{prefix}A%2FB"),
        ] {
            assert_code(
                parse_remote(None, &format!("https://kugou.com/share?{key}={id}")),
                ErrorCode::BadRequest,
            );
        }
    }
}

#[test]
fn 直接歌单标识仍要求有效平台且拒绝网址控制字符与非法数字() {
    assert_eq!(
        parse_remote(Some("wy"), "123").unwrap(),
        ("wy".into(), "123".into())
    );
    assert_eq!(
        parse_remote(Some("kg"), "id_123").unwrap(),
        ("kg".into(), "id_123".into())
    );
    assert_eq!(
        parse_remote(Some("fx"), "list-1").unwrap(),
        ("fx".into(), "list-1".into())
    );
    for (platform, input) in [
        (None, "123"),
        (Some("bad-platform"), "123"),
        (Some("wy"), "0"),
        (Some("tx"), "abc"),
        (Some("fx"), "a b"),
        (Some("fx"), "a\nb"),
        (Some("fx"), "a\u{0}b"),
        (Some("fx"), "file://playlist"),
        (Some("fx"), "playlist?id=123"),
        (Some("fx"), "playlist#123"),
        (Some("fx"), ""),
    ] {
        assert_code(parse_remote(platform, input), ErrorCode::BadRequest);
    }
    assert_code(
        parse_remote(Some("fx"), &"a".repeat(513)),
        ErrorCode::BadRequest,
    );
}

#[test]
fn 曲目摘要稳定区分顺序重复项并可无损网页往返() {
    assert_eq!(revision(&[]), revision(&Vec::new()));
    assert_ne!(revision(&ids(&["1", "2"])), revision(&ids(&["2", "1"])));
    assert_ne!(revision(&ids(&["1"])), revision(&ids(&["1", "1"])));
    assert!(revision(&ids(&["1", "2"])) < 1 << 53);
}
