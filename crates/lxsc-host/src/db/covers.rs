//! 封面读取的数据库边界；权限和引用在同一个只读事务内判断，不跨 await 持有行。

use anyhow::Result;
use rusqlite::{OptionalExtension, params};

use super::Db;

#[derive(Clone, Copy)]
pub(crate) struct CoverActor {
    pub(crate) id: i64,
    pub(crate) is_admin: bool,
}

pub(crate) struct StoredCover {
    pub(crate) id: String,
    pub(crate) data: Vec<u8>,
    pub(crate) created_at: i64,
}

pub(crate) enum PlaylistCoverAccess {
    Missing,
    Forbidden,
    Readable {
        cover_id: Option<String>,
        track_id: Option<String>,
    },
}

impl Db {
    pub(crate) async fn cover_actor(&self, id: i64) -> Result<Option<CoverActor>> {
        self.main_read_tx(move |tx| {
            Ok(tx
                .query_row(
                    "SELECT id, is_admin FROM users WHERE id = ?1",
                    [id],
                    |row| {
                        Ok(CoverActor {
                            id: row.get(0)?,
                            is_admin: row.get(1)?,
                        })
                    },
                )
                .optional()?)
        })
        .await
    }

    /// 上传者、可读歌单的所有者或管理员以及公开歌单的读者可以读封面。
    /// 没有关联歌单的未使用封面只对上传者可见，与 Go 版相同。
    pub(crate) async fn can_read_cover(&self, id: &str, actor: CoverActor) -> Result<bool> {
        let id = id.to_owned();
        self.main_read_tx(move |tx| {
            Ok(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM playlist_covers c WHERE c.id = ?1 AND (
                    c.user_id = ?2 OR EXISTS(SELECT 1 FROM playlists p WHERE p.cover_id = c.id
                    AND (p.user_id = ?2 OR p.public = 1 OR ?3 = 1))))",
                params![id, actor.id, actor.is_admin],
                |row| row.get(0),
            )?)
        })
        .await
    }

    pub(crate) async fn read_cover(
        &self,
        id: &str,
        actor: CoverActor,
    ) -> Result<Option<StoredCover>> {
        let id = id.to_owned();
        self.main_read_tx(move |tx| {
            Ok(tx
                .query_row(
                    "SELECT c.id, c.data, c.created_at FROM playlist_covers c
                 WHERE c.id = ?1 AND length(c.data) <= 5242880 AND (
                    c.user_id = ?2 OR EXISTS(SELECT 1 FROM playlists p WHERE p.cover_id = c.id
                    AND (p.user_id = ?2 OR p.public = 1 OR ?3 = 1)))",
                    params![id, actor.id, actor.is_admin],
                    |row| {
                        Ok(StoredCover {
                            id: row.get(0)?,
                            data: row.get(1)?,
                            created_at: row.get(2)?,
                        })
                    },
                )
                .optional()?)
        })
        .await
    }

    pub(crate) async fn playlist_cover_access(
        &self,
        id: &str,
        actor: CoverActor,
    ) -> Result<PlaylistCoverAccess> {
        let id = id.to_owned();
        self.main_read_tx(move |tx| {
            let playlist = tx
                .query_row(
                    "SELECT user_id, public, cover_id FROM playlists WHERE id = ?1",
                    [&id],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, bool>(1)?,
                            row.get::<_, Option<String>>(2)?,
                        ))
                    },
                )
                .optional()?;
            let Some((owner, public, cover_id)) = playlist else {
                return Ok(PlaylistCoverAccess::Missing);
            };
            if owner != actor.id && !actor.is_admin && !public {
                return Ok(PlaylistCoverAccess::Forbidden);
            }
            // 和 Go 飞牛版一致：没有上传图时，用第一个已落库且能找到元数据的曲目。
            let track_id = tx
                .query_row(
                    "SELECT pt.track_id FROM playlist_tracks pt JOIN tracks t ON t.id = pt.track_id
                 WHERE pt.playlist_id = ?1 ORDER BY pt.position LIMIT 1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(PlaylistCoverAccess::Readable {
                cover_id: cover_id.filter(|v| !v.is_empty()),
                track_id,
            })
        })
        .await
    }
}
