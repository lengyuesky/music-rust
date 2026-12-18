//! 资料库 SQL 与事务内权限复核。领域服务传入 PreparedTracks，引用和元数据一同提交。

mod import;
mod subscriptions;

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use lxsc_proto::host::*;
use rusqlite::{OptionalExtension, Transaction, params};

use super::{Db, PreparedTracks, now_ms};
use crate::{
    library::{LibraryError, PlaylistHistory, revision, star_key, star_kind},
    secret::random_token,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PlaylistListScope {
    #[default]
    Default,
    Mine,
    All,
}

pub(super) struct LibraryActor {
    pub(super) id: i64,
    pub(super) is_admin: bool,
}

pub(super) fn actor_in(tx: &Transaction<'_>, user_id: i64) -> Result<LibraryActor> {
    if user_id <= 0 {
        return Err(LibraryError::bad_request("用户 ID 必须是正整数").into());
    }
    tx.query_row(
        "SELECT id, is_admin FROM users WHERE id=?1",
        [user_id],
        |row| {
            Ok(LibraryActor {
                id: row.get(0)?,
                is_admin: row.get(1)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| LibraryError::not_found("用户不存在").into())
}

pub(super) fn playlist_in(
    tx: &Transaction<'_>,
    id: &str,
    actor: &LibraryActor,
    write: bool,
    with_ids: bool,
) -> Result<Playlist> {
    let row = tx.query_row(
        "SELECT p.user_id,u.name,p.name,p.comment,p.public,p.cover_id,p.created_at,p.updated_at FROM playlists p JOIN users u ON u.id=p.user_id WHERE p.id=?1",
        [id], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?, row.get::<_, bool>(4)?, row.get::<_, Option<String>>(5)?, row.get::<_, i64>(6)?, row.get::<_, i64>(7)?)),
    ).optional()?.ok_or_else(|| LibraryError::not_found("歌单不存在"))?;
    let (owner_id, owner_name, name, comment, public, cover_id, created_at, updated_at) = row;
    if owner_id != actor.id && !actor.is_admin && (write || !public) {
        return Err(LibraryError::forbidden().into());
    }
    let track_ids = track_ids_in(tx, id)?;
    let duration_ms: i64 = tx.query_row(
        "SELECT coalesce(sum(t.duration_ms),0) FROM playlist_tracks pt JOIN tracks t ON t.id=pt.track_id WHERE pt.playlist_id=?1", [id], |row| row.get(0),
    )?;
    Ok(Playlist {
        id: id.into(),
        owner_id,
        owner_name,
        name,
        comment: Some(comment),
        public,
        cover_id,
        track_count: track_ids.len() as u64,
        duration_ms: u64::try_from(duration_ms)?,
        created_at,
        updated_at,
        revision: revision(&track_ids),
        track_ids: with_ids.then_some(track_ids),
    })
}

fn track_ids_in(tx: &Transaction<'_>, id: &str) -> Result<Vec<String>> {
    let mut statement = tx.prepare_cached(
        "SELECT track_id FROM playlist_tracks WHERE playlist_id=?1 ORDER BY position",
    )?;
    Ok(statement
        .query_map([id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn cover_in(
    tx: &Transaction<'_>,
    actor: &LibraryActor,
    cover_id: Option<&str>,
) -> Result<Option<String>> {
    let Some(id) = cover_id.filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    let owner: i64 = tx
        .query_row(
            "SELECT user_id FROM playlist_covers WHERE id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| LibraryError::not_found("上传封面不存在"))?;
    if owner != actor.id && !actor.is_admin {
        return Err(LibraryError::new(
            lxsc_proto::ErrorCode::Forbidden,
            "不能关联其他用户的上传封面",
        )
        .into());
    }
    Ok(Some(id.into()))
}

pub(super) fn create_in(
    tx: &Transaction<'_>,
    input: &PlaylistsCreateRequest,
    actor: &LibraryActor,
) -> Result<Playlist> {
    let id = format!("pl-{}", random_token(12));
    let at = now_ms();
    let cover = cover_in(tx, actor, input.cover_id.as_deref())?;
    tx.execute("INSERT INTO playlists(id,user_id,name,comment,public,cover_id,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?7)",
        params![id, input.user_id, input.name, input.comment.as_deref().unwrap_or_default(), input.public.unwrap_or(false), cover, at])?;
    insert_ids_in(tx, &id, input.track_ids.as_deref().unwrap_or_default())?;
    playlist_in(tx, &id, actor, true, false)
}

fn insert_ids_in(tx: &Transaction<'_>, id: &str, ids: &[String]) -> Result<()> {
    let mut statement = tx.prepare_cached(
        "INSERT INTO playlist_tracks(playlist_id,position,track_id) VALUES(?1,?2,?3)",
    )?;
    for (position, track_id) in ids.iter().enumerate() {
        statement.execute(params![id, position as i64, track_id])?;
    }
    Ok(())
}

pub(super) fn replace_ids_in(
    tx: &Transaction<'_>,
    playlist: &Playlist,
    ids: &[String],
) -> Result<bool> {
    let old = playlist
        .track_ids
        .as_deref()
        .expect("写事务读取歌单必须带曲目列表");
    if old == ids {
        return Ok(false);
    }
    if ids.len() > PLAYLIST_TRACKS_MAX {
        return Err(LibraryError::limit().into());
    }
    tx.execute(
        "INSERT INTO playlist_history(playlist_id,track_ids,created_at) VALUES(?1,?2,?3)",
        params![playlist.id, serde_json::to_string(old)?, now_ms()],
    )?;
    tx.execute("DELETE FROM playlist_history WHERE playlist_id=?1 AND id NOT IN(SELECT id FROM playlist_history WHERE playlist_id=?1 ORDER BY id DESC LIMIT 10)", [&playlist.id])?;
    tx.execute(
        "DELETE FROM playlist_tracks WHERE playlist_id=?1",
        [&playlist.id],
    )?;
    insert_ids_in(tx, &playlist.id, ids)?;
    tx.execute(
        "UPDATE playlists SET updated_at=max(updated_at+1,?2) WHERE id=?1",
        params![playlist.id, now_ms()],
    )?;
    Ok(true)
}

pub(super) fn ids_in(tx: &Transaction<'_>, actor: &LibraryActor) -> Result<Vec<String>> {
    // 协议明确是最近 200 条记录，而非最近 200 首去重后的歌曲；先 LIMIT 再 UNION。
    let mut statement = tx.prepare(
        "WITH recent AS (SELECT track_id FROM history WHERE user_id=?1 ORDER BY played_at DESC,id DESC LIMIT 200)
         SELECT substr(item_key,7) AS track_id FROM stars WHERE user_id=?1 AND kind='track'
         UNION SELECT pt.track_id FROM playlist_tracks pt JOIN playlists p ON p.id=pt.playlist_id WHERE p.user_id=?1 OR p.public=1 OR ?2=1
         UNION SELECT track_id FROM recent ORDER BY track_id",
    )?;
    Ok(statement
        .query_map(params![actor.id, actor.is_admin], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

impl Db {
    pub(crate) async fn library_ids(&self, user_id: i64) -> Result<Vec<String>> {
        self.main_read_tx(move |tx| ids_in(tx, &actor_in(tx, user_id)?))
            .await
    }
    pub(crate) async fn library_playlists(&self, user_id: i64) -> Result<Vec<Playlist>> {
        self.library_playlists_filtered(user_id, PlaylistListScope::Default, None, None)
            .await
    }
    pub(crate) async fn library_playlists_filtered(
        &self,
        user_id: i64,
        scope: PlaylistListScope,
        owner_id: Option<i64>,
        query: Option<String>,
    ) -> Result<Vec<Playlist>> {
        self.main_read_tx(move |tx| {
            let actor = actor_in(tx, user_id)?;
            if owner_id.is_some_and(|id| id <= 0) {
                return Err(LibraryError::bad_request("用户 ID 必须是正整数").into());
            }
            if (scope == PlaylistListScope::All || owner_id.is_some_and(|id| id != actor.id))
                && !actor.is_admin
            {
                return Err(LibraryError::forbidden().into());
            }
            let playlists = {
                type Row = (
                    String,
                    i64,
                    String,
                    String,
                    String,
                    bool,
                    Option<String>,
                    i64,
                    i64,
                );
                let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<Row> {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                    ))
                };
                if let Some(target_owner) = owner_id {
                    let mut statement = tx.prepare_cached(
                        "SELECT p.id,p.user_id,u.name,p.name,p.comment,p.public,p.cover_id,p.created_at,p.updated_at
                         FROM playlists p JOIN users u ON u.id=p.user_id
                         WHERE p.user_id=?1 ORDER BY p.updated_at DESC,p.id",
                    )?;
                    statement
                        .query_map([target_owner], map_row)?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                } else {
                    match scope {
                        PlaylistListScope::Default => {
                            let mut statement = tx.prepare_cached(
                                "SELECT p.id,p.user_id,u.name,p.name,p.comment,p.public,p.cover_id,p.created_at,p.updated_at
                                 FROM playlists p JOIN users u ON u.id=p.user_id
                                 WHERE p.user_id=?1 OR p.public=1 ORDER BY p.updated_at DESC,p.id",
                            )?;
                            statement
                                .query_map([actor.id], map_row)?
                                .collect::<rusqlite::Result<Vec<_>>>()?
                        }
                        PlaylistListScope::Mine => {
                            let mut statement = tx.prepare_cached(
                                "SELECT p.id,p.user_id,u.name,p.name,p.comment,p.public,p.cover_id,p.created_at,p.updated_at
                                 FROM playlists p JOIN users u ON u.id=p.user_id
                                 WHERE p.user_id=?1 ORDER BY p.updated_at DESC,p.id",
                            )?;
                            statement
                                .query_map([actor.id], map_row)?
                                .collect::<rusqlite::Result<Vec<_>>>()?
                        }
                        PlaylistListScope::All => {
                            let mut statement = tx.prepare_cached(
                                "SELECT p.id,p.user_id,u.name,p.name,p.comment,p.public,p.cover_id,p.created_at,p.updated_at
                                 FROM playlists p JOIN users u ON u.id=p.user_id
                                 ORDER BY p.updated_at DESC,p.id",
                            )?;
                            statement
                                .query_map([], map_row)?
                                .collect::<rusqlite::Result<Vec<_>>>()?
                        }
                    }
                }
            };

            let keyword = query
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_lowercase);
            let playlists: Vec<_> = if let Some(keyword) = keyword {
                playlists
                    .into_iter()
                    .filter(|(_, _, owner_name, name, comment, _, _, _, _)| {
                        name.to_lowercase().contains(&keyword)
                            || comment.to_lowercase().contains(&keyword)
                            || owner_name.to_lowercase().contains(&keyword)
                    })
                    .collect()
            } else {
                playlists
            };
            if playlists.is_empty() {
                return Ok(Vec::new());
            }

            let mut track_ids_by_playlist = HashMap::<String, Vec<String>>::new();
            let mut durations_by_playlist = HashMap::<String, i64>::new();
            let ids: Vec<String> = playlists.iter().map(|row| row.0.clone()).collect();
            for chunk in ids.chunks(500) {
                let placeholders = vec!["?"; chunk.len()].join(",");
                let track_sql = format!(
                    "SELECT playlist_id,track_id FROM playlist_tracks
                     WHERE playlist_id IN ({placeholders}) ORDER BY playlist_id,position"
                );
                let mut statement = tx.prepare(&track_sql)?;
                let values: Vec<rusqlite::types::Value> = chunk
                    .iter()
                    .cloned()
                    .map(rusqlite::types::Value::Text)
                    .collect();
                for row in statement.query_map(rusqlite::params_from_iter(values.iter()), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })? {
                    let (playlist_id, track_id) = row?;
                    track_ids_by_playlist
                        .entry(playlist_id)
                        .or_default()
                        .push(track_id);
                }

                let duration_sql = format!(
                    "SELECT pt.playlist_id,coalesce(sum(t.duration_ms),0)
                     FROM playlist_tracks pt
                     JOIN tracks t ON t.id=pt.track_id
                     WHERE pt.playlist_id IN ({placeholders}) GROUP BY pt.playlist_id"
                );
                let mut statement = tx.prepare(&duration_sql)?;
                for row in statement.query_map(rusqlite::params_from_iter(values.iter()), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })? {
                    let (playlist_id, duration_ms) = row?;
                    durations_by_playlist.insert(playlist_id, duration_ms);
                }
            }

            playlists
                .into_iter()
                .map(
                    |(
                        id,
                        owner_id,
                        owner_name,
                        name,
                        comment,
                        public,
                        cover_id,
                        created_at,
                        updated_at,
                    )| {
                        let track_ids = track_ids_by_playlist.remove(&id).unwrap_or_default();
                        let duration_ms = durations_by_playlist.get(&id).copied().unwrap_or_default();
                        Ok(Playlist {
                            id,
                            owner_id,
                            owner_name,
                            name,
                            comment: Some(comment),
                            public,
                            cover_id,
                            track_count: track_ids.len() as u64,
                            duration_ms: u64::try_from(duration_ms)?,
                            created_at,
                            updated_at,
                            revision: revision(&track_ids),
                            track_ids: None,
                        })
                    },
                )
                .collect()
        })
        .await
    }
    pub(crate) async fn library_playlist(
        &self,
        user_id: i64,
        id: String,
        write: bool,
    ) -> Result<Playlist> {
        self.main_read_tx(move |tx| playlist_in(tx, &id, &actor_in(tx, user_id)?, write, true))
            .await
    }
    pub(crate) async fn library_create_for(
        &self,
        actor_id: i64,
        input: PlaylistsCreateRequest,
        prepared: PreparedTracks,
    ) -> Result<Playlist> {
        self.main_write_tx(move |tx| {
            let actor = actor_in(tx, actor_id)?;
            if input.user_id != actor.id {
                if !actor.is_admin {
                    return Err(LibraryError::forbidden().into());
                }
                actor_in(tx, input.user_id)?;
            }
            prepared.persist_in(tx)?;
            create_in(tx, &input, &actor)
        })
        .await
    }
    pub(crate) async fn library_update(&self, input: PlaylistsUpdateRequest) -> Result<Playlist> {
        self.main_write_tx(move |tx| {
            let actor = actor_in(tx, input.user_id)?;
            let current = playlist_in(tx, &input.id, &actor, true, true)?;
            let cover = match input.cover_id.as_deref() {
                Some(value) => cover_in(tx, &actor, Some(value))?,
                None => current.cover_id.clone(),
            };
            let name = input.name.as_deref().unwrap_or(&current.name);
            let comment = input.comment.as_deref().unwrap_or(current.comment.as_deref().unwrap_or_default());
            let public = input.public.unwrap_or(current.public);
            if name != current.name || Some(comment) != current.comment.as_deref() || public != current.public || cover != current.cover_id {
                tx.execute("UPDATE playlists SET name=?2,comment=?3,public=?4,cover_id=?5,updated_at=max(updated_at+1,?6) WHERE id=?1", params![input.id, name, comment, public, cover, now_ms()])?;
            }
            playlist_in(tx, &input.id, &actor, true, false)
        }).await
    }
    pub(crate) async fn library_replace(
        &self,
        input: PlaylistsTracksReplaceRequest,
        prepared: PreparedTracks,
    ) -> Result<Playlist> {
        self.main_write_tx(move |tx| {
            let actor = actor_in(tx, input.user_id)?;
            let current = playlist_in(tx, &input.id, &actor, true, true)?;
            if input
                .expected_revision
                .is_some_and(|expected| expected != current.revision)
            {
                return Err(LibraryError::conflict().into());
            }
            prepared.persist_in(tx)?;
            replace_ids_in(tx, &current, &input.track_ids)?;
            playlist_in(tx, &input.id, &actor, true, false)
        })
        .await
    }
    pub(crate) async fn library_add(
        &self,
        input: PlaylistsTracksAddRequest,
        prepared: PreparedTracks,
    ) -> Result<u32> {
        self.main_write_tx(move |tx| {
            let actor = actor_in(tx, input.user_id)?;
            let current = playlist_in(tx, &input.id, &actor, true, true)?;
            let old = current.track_ids.as_deref().unwrap();
            let mut seen: HashSet<_> = old.iter().cloned().collect();
            let added = input
                .track_ids
                .into_iter()
                .filter(|id| seen.insert(id.clone()))
                .collect::<Vec<_>>();
            if old.len() + added.len() > PLAYLIST_TRACKS_MAX {
                return Err(LibraryError::limit().into());
            }
            prepared.persist_in(tx)?;
            let ids = match input.at {
                PlaylistInsertAt::Start => {
                    added.iter().chain(old.iter()).cloned().collect::<Vec<_>>()
                }
                PlaylistInsertAt::End => old.iter().chain(added.iter()).cloned().collect(),
            };
            replace_ids_in(tx, &current, &ids)?;
            Ok(added.len() as u32)
        })
        .await
    }
    pub(crate) async fn library_remove(&self, input: PlaylistsTracksRemoveRequest) -> Result<u32> {
        self.main_write_tx(move |tx| {
            let actor = actor_in(tx, input.user_id)?;
            let current = playlist_in(tx, &input.id, &actor, true, true)?;
            let remove: HashSet<_> = input.track_ids.into_iter().collect();
            let old = current.track_ids.as_deref().unwrap();
            let ids: Vec<_> = old
                .iter()
                .filter(|id| !remove.contains(*id))
                .cloned()
                .collect();
            let removed = old.len() - ids.len();
            replace_ids_in(tx, &current, &ids)?;
            Ok(removed as u32)
        })
        .await
    }
    pub(crate) async fn library_delete(&self, user_id: i64, id: String) -> Result<()> {
        self.main_write_tx(move |tx| {
            playlist_in(tx, &id, &actor_in(tx, user_id)?, true, false)?;
            tx.execute("DELETE FROM playlists WHERE id=?1", [id])?;
            Ok(())
        })
        .await
    }
    pub(crate) async fn library_put_cover(
        &self,
        user_id: i64,
        content_type: String,
        data: Vec<u8>,
    ) -> Result<String> {
        self.main_write_tx(move |tx| {
            actor_in(tx, user_id)?;
            let id = random_token(16);
            tx.execute("INSERT INTO playlist_covers(id,user_id,content_type,data,created_at) VALUES(?1,?2,?3,?4,?5)", params![id, user_id, content_type, data, now_ms()])?;
            Ok(id)
        }).await
    }
    pub(crate) async fn library_history(
        &self,
        user_id: i64,
        id: String,
    ) -> Result<Vec<PlaylistHistory>> {
        self.main_read_tx(move |tx| {
            playlist_in(tx, &id, &actor_in(tx, user_id)?, true, false)?;
            let mut statement = tx.prepare("SELECT id,created_at,track_ids FROM playlist_history WHERE playlist_id=?1 ORDER BY id DESC LIMIT 10")?;
            let rows = statement.query_map([id], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().map(|(id, created_at, json)| {
                let track_ids: Vec<String> = serde_json::from_str(&json)?;
                Ok(PlaylistHistory { id, created_at, count: track_ids.len() as u64, revision: revision(&track_ids), track_ids })
            }).collect()
        }).await
    }
    pub(crate) async fn library_restore(
        &self,
        user_id: i64,
        id: String,
        history_id: i64,
        expected: Option<u64>,
        prepared: PreparedTracks,
    ) -> Result<Playlist> {
        self.main_write_tx(move |tx| {
            let actor = actor_in(tx, user_id)?;
            let current = playlist_in(tx, &id, &actor, true, true)?;
            if expected.is_some_and(|expected| expected != current.revision) {
                return Err(LibraryError::conflict().into());
            }
            let json: String = tx
                .query_row(
                    "SELECT track_ids FROM playlist_history WHERE playlist_id=?1 AND id=?2",
                    params![id, history_id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| LibraryError::not_found("歌单历史已被裁剪或不存在"))?;
            let ids: Vec<String> = serde_json::from_str(&json)?;
            if prepared
                .items()
                .iter()
                .map(lxsc_proto::Track::host_id)
                .ne(ids.iter().cloned())
            {
                return Err(LibraryError::conflict().into());
            }
            prepared.persist_in(tx)?;
            replace_ids_in(tx, &current, &ids)?;
            playlist_in(tx, &id, &actor, true, false)
        })
        .await
    }
    pub(crate) async fn library_set_stars(
        &self,
        input: StarsSetRequest,
        prepared: PreparedTracks,
    ) -> Result<()> {
        self.main_write_tx(move |tx| {
            actor_in(tx, input.user_id)?;
            prepared.persist_in(tx)?;
            let at = now_ms();
            let mut insert = tx.prepare_cached("INSERT INTO stars(user_id,item_key,kind,ref,created_at) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(user_id,item_key) DO UPDATE SET ref=excluded.ref")?;
            let mut delete = tx.prepare_cached("DELETE FROM stars WHERE user_id=?1 AND item_key=?2")?;
            for item in input.items {
                let (key, kind) = star_key(&item)?;
                if input.starred {
                    let reference = match &item {
                        StarItem::Track { .. } => None,
                        StarItem::Album { album } => Some(serde_json::to_string(album)?),
                        StarItem::Artist { artist } => Some(serde_json::to_string(artist)?),
                    };
                    insert.execute(params![input.user_id, key, kind, reference, at])?;
                } else {
                    delete.execute(params![input.user_id, key])?;
                }
            }
            Ok(())
        }).await
    }
    pub(crate) async fn library_stars(
        &self,
        user_id: i64,
        kind: Option<StarKind>,
    ) -> Result<Vec<StarListItem>> {
        self.main_read_tx(move |tx| {
            actor_in(tx, user_id)?;
            let mut statement = tx.prepare("SELECT item_key,kind,ref,created_at FROM stars WHERE user_id=?1 AND (?2 IS NULL OR kind=?2) ORDER BY created_at DESC,item_key")?;
            let rows = statement.query_map(params![user_id, kind.map(star_kind)], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?, row.get::<_, i64>(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().map(|(key, kind, reference, created_at)| {
                let item = match kind.as_str() {
                    "track" => StarItem::Track { track_id: key.strip_prefix("track:").ok_or_else(|| anyhow::anyhow!("收藏曲目标识无效"))?.into() },
                    "album" => StarItem::Album { album: serde_json::from_str(reference.as_deref().ok_or_else(|| anyhow::anyhow!("缺少专辑引用"))?)? },
                    "artist" => StarItem::Artist { artist: serde_json::from_str(reference.as_deref().ok_or_else(|| anyhow::anyhow!("缺少歌手引用"))?)? },
                    _ => anyhow::bail!("收藏类型无效"),
                };
                Ok(StarListItem { item, created_at })
            }).collect()
        }).await
    }
    pub(crate) async fn library_set_rating(
        &self,
        input: RatingsSetRequest,
        prepared: PreparedTracks,
    ) -> Result<()> {
        self.main_write_tx(move |tx| {
            actor_in(tx, input.user_id)?;
            prepared.persist_in(tx)?;
            if input.rating == 0 { tx.execute("DELETE FROM ratings WHERE user_id=?1 AND track_id=?2", params![input.user_id, input.track_id])?; }
            else { tx.execute("INSERT INTO ratings(user_id,track_id,rating) VALUES(?1,?2,?3) ON CONFLICT(user_id,track_id) DO UPDATE SET rating=excluded.rating", params![input.user_id, input.track_id, input.rating])?; }
            Ok(())
        }).await
    }
    pub(crate) async fn library_ratings(&self, user_id: i64) -> Result<Vec<RatingItem>> {
        self.main_read_tx(move |tx| {
            actor_in(tx, user_id)?;
            let mut statement = tx.prepare(
                "SELECT track_id,rating FROM ratings WHERE user_id=?1 ORDER BY track_id",
            )?;
            Ok(statement
                .query_map([user_id], |row| {
                    Ok(RatingItem {
                        track_id: row.get(0)?,
                        rating: row.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }
    pub(crate) async fn library_stars_contains(
        &self,
        user_id: i64,
        items: Vec<StarItem>,
    ) -> Result<Vec<bool>> {
        self.main_read_tx(move |tx| {
            actor_in(tx, user_id)?;
            let keys = items
                .iter()
                .map(|item| {
                    star_key(item)
                        .map(|(key, _)| key)
                        .map_err(|error| anyhow::anyhow!("{error}"))
                })
                .collect::<Result<Vec<_>>>()?;
            if keys.is_empty() {
                return Ok(Vec::new());
            }
            let placeholders = vec!["?"; keys.len()].join(",");
            let sql = format!(
                "SELECT item_key FROM stars WHERE user_id=?1 AND item_key IN ({placeholders})"
            );
            let mut values = vec![rusqlite::types::Value::Integer(user_id)];
            values.extend(keys.iter().cloned().map(rusqlite::types::Value::Text));
            let mut statement = tx.prepare(&sql)?;
            let stored = statement
                .query_map(rusqlite::params_from_iter(values), |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<HashSet<_>>>()?;
            Ok(keys.iter().map(|key| stored.contains(key)).collect())
        })
        .await
    }
    pub(crate) async fn library_update_queue_position(
        &self,
        user_id: i64,
        current_id: Option<String>,
        position_ms: u64,
        changed_by: String,
    ) -> Result<bool> {
        self.main_write_tx(move |tx| {
            actor_in(tx, user_id)?;
            let track_ids: Option<String> = tx.query_row("SELECT track_ids FROM play_queues WHERE user_id=?1", [user_id], |row| row.get(0)).optional()?;
            let Some(track_ids) = track_ids else { return Ok(false); };
            let track_ids: Vec<String> = serde_json::from_str(&track_ids)?;
            if current_id.as_ref().is_some_and(|id| !track_ids.contains(id)) { return Ok(false); }
            tx.execute("UPDATE play_queues SET current_id=?2,position_ms=?3,changed_at=?4,changed_by=?5 WHERE user_id=?1", params![user_id, current_id, i64::try_from(position_ms)?, now_ms(), changed_by])?;
            Ok(true)
        }).await
    }
    pub(crate) async fn library_queue(&self, user_id: i64) -> Result<Option<Queue>> {
        self.main_read_tx(move |tx| {
            actor_in(tx, user_id)?;
            let row = tx.query_row("SELECT track_ids,current_id,position_ms,changed_at,changed_by FROM play_queues WHERE user_id=?1", [user_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?, row.get::<_, String>(4)?))).optional()?;
            row.map(|(ids, current_id, position_ms, changed_at, changed_by)| Ok(Queue { track_ids: serde_json::from_str(&ids)?, current_id, position_ms: u64::try_from(position_ms)?, changed_at, changed_by })).transpose()
        }).await
    }
    pub(crate) async fn library_put_queue(
        &self,
        input: QueuePutRequest,
        prepared: PreparedTracks,
    ) -> Result<()> {
        self.main_write_tx(move |tx| {
            actor_in(tx, input.user_id)?;
            prepared.persist_in(tx)?;
            let queue = input.queue;
            // changedAt 是宿主保存时间，不信任客户端制造未来版本。
            tx.execute("INSERT INTO play_queues(user_id,track_ids,current_id,position_ms,changed_at,changed_by) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(user_id) DO UPDATE SET track_ids=excluded.track_ids,current_id=excluded.current_id,position_ms=excluded.position_ms,changed_at=excluded.changed_at,changed_by=excluded.changed_by", params![input.user_id, serde_json::to_string(&queue.track_ids)?, queue.current_id, i64::try_from(queue.position_ms)?, now_ms(), queue.changed_by])?;
            Ok(())
        }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    #[tokio::test]
    async fn 歌单列表与逐单查询一致并保留完整汇总语义() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let state = crate::AppState::for_test(directory.path()).await;
        let owner = state
            .auth
            .create_user(
                "歌单所有者".into(),
                "测试用户口令123".into(),
                false,
                lxsc_proto::Quality::K320,
            )
            .await?;
        let other = state
            .auth
            .create_user(
                "其他用户".into(),
                "测试用户口令123".into(),
                false,
                lxsc_proto::Quality::K320,
            )
            .await?;

        state
            .db
            .main_write_tx(move |tx| {
                tx.execute(
                    "INSERT INTO tracks(id,platform,key,name,artists,album,duration_ms,json,updated_at)
                     VALUES(?1,'test',?2,?3,'[]',NULL,?4,'{}',0)",
                    params!["tr-test-present", "present", "已保存曲目", 123_i64],
                )?;
                tx.execute(
                    "INSERT INTO tracks(id,platform,key,name,artists,album,duration_ms,json,updated_at)
                     VALUES(?1,'test',?2,?3,'[]',NULL,?4,'{}',0)",
                    params!["tr-test-public", "public", "公开歌单曲目", 456_i64],
                )?;

                for (id, user_id, name, public, updated_at) in [
                    ("pl-own-private", owner.id, "本人私有", false, 400_i64),
                    ("pl-own-empty", owner.id, "本人空歌单", false, 300_i64),
                    ("pl-other-public", other.id, "他人公开", true, 200_i64),
                    ("pl-other-private", other.id, "他人私有", false, 500_i64),
                ] {
                    tx.execute(
                        "INSERT INTO playlists(id,user_id,name,comment,public,created_at,updated_at)
                         VALUES(?1,?2,?3,'备注',?4,100,?5)",
                        params![id, user_id, name, public, updated_at],
                    )?;
                }
                tx.execute_batch(
                    "INSERT INTO playlist_tracks(playlist_id,position,track_id) VALUES
                     ('pl-own-private',0,'tr-test-present'),
                     ('pl-own-private',1,'tr-missing'),
                     ('pl-own-private',2,'tr-test-present'),
                     ('pl-other-public',0,'tr-test-public'),
                     ('pl-other-public',1,'tr-also-missing');",
                )?;
                Ok(())
            })
            .await?;

        let actual = state.db.library_playlists(owner.id).await?;
        let expected = state
            .db
            .main_read_tx(move |tx| {
                let actor = actor_in(tx, owner.id)?;
                let ids = {
                    let mut statement = tx.prepare(
                        "SELECT id FROM playlists WHERE user_id=?1 OR public=1
                         ORDER BY updated_at DESC,id",
                    )?;
                    statement
                        .query_map([owner.id], |row| row.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                ids.iter()
                    .map(|id| playlist_in(tx, id, &actor, false, false))
                    .collect::<Result<Vec<_>>>()
            })
            .await?;

        assert_eq!(actual, expected);
        assert_eq!(
            actual
                .iter()
                .map(|playlist| playlist.id.as_str())
                .collect::<Vec<_>>(),
            ["pl-own-private", "pl-own-empty", "pl-other-public"]
        );
        assert_eq!(actual[0].track_count, 3);
        assert_eq!(actual[0].duration_ms, 246);
        assert_eq!(
            actual[0].revision,
            revision(&[
                "tr-test-present".into(),
                "tr-missing".into(),
                "tr-test-present".into(),
            ])
        );
        assert!(actual.iter().all(|playlist| playlist.track_ids.is_none()));
        assert_eq!(actual[1].track_count, 0);
        assert_eq!(actual[1].duration_ms, 0);
        assert_eq!(actual[2].track_count, 2);
        assert_eq!(actual[2].duration_ms, 456);
        Ok(())
    }
}
