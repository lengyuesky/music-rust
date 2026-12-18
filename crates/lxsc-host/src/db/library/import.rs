//! 多列表导入在一次资料库事务中完成；目标追加基于事务内最新歌单，避免丢失并发写入。

use std::collections::HashSet;

use anyhow::Result;

use super::{actor_in, create_in, playlist_in, replace_ids_in};
use crate::{
    db::{Db, PreparedTracks},
    library::{ImportPlan, ImportResult, LibraryError},
};

impl Db {
    pub(crate) async fn library_import(
        &self,
        plan: ImportPlan,
        prepared: PreparedTracks,
    ) -> Result<ImportResult> {
        self.main_write_tx(move |tx| {
            let actor = actor_in(tx, plan.user_id)?;
            if let Some(id) = plan.target_id {
                let current = playlist_in(tx, &id, &actor, true, true)?;
                if plan
                    .expected
                    .is_some_and(|expected| expected != current.revision)
                {
                    return Err(LibraryError::conflict().into());
                }
                let mut ids = current.track_ids.clone().unwrap_or_default();
                let old_count = ids.len();
                let mut seen: HashSet<_> = ids.iter().cloned().collect();
                for list in plan.lists {
                    for id in list.track_ids.unwrap_or_default() {
                        if seen.insert(id.clone()) {
                            ids.push(id);
                        }
                    }
                }
                if ids.len() > lxsc_proto::host::PLAYLIST_TRACKS_MAX {
                    return Err(LibraryError::limit().into());
                }
                prepared.persist_in(tx)?;
                replace_ids_in(tx, &current, &ids)?;
                Ok(ImportResult {
                    playlists: vec![playlist_in(tx, &id, &actor, true, false)?],
                    added: (ids.len() - old_count) as u32,
                    skipped: 0,
                })
            } else {
                for list in &plan.lists {
                    if list.user_id != actor.id {
                        if !actor.is_admin {
                            return Err(LibraryError::forbidden().into());
                        }
                        actor_in(tx, list.user_id)?;
                    }
                }
                prepared.persist_in(tx)?;
                let added = plan
                    .lists
                    .iter()
                    .map(|list| list.track_ids.as_deref().unwrap_or_default().len() as u32)
                    .sum();
                let playlists = plan
                    .lists
                    .iter()
                    .map(|list| create_in(tx, list, &actor))
                    .collect::<Result<Vec<_>>>()?;
                Ok(ImportResult {
                    playlists,
                    added,
                    skipped: 0,
                })
            }
        })
        .await
    }
}
