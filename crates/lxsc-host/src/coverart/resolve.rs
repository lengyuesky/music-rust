//! 曲库负责远端首选地址与已展开的自定义回落地址，封面领域只处理本地图片和授权。
//! 本地封面与歌单的权限每次重新检查，缓存或票据不会延长公开权限。

use lxsc_proto::{ErrorCode, host::CoverTarget, validate_platform_id, validate_track_id};

use crate::{
    AppState,
    db::{CoverActor, Db, PlaylistCoverAccess, StoredCover},
};

use super::CoverError;

pub(crate) use crate::catalog::ResolvedCover as RemoteCoverUrls;

pub(crate) enum ResolvedCover {
    Uploaded(StoredCover),
    Remote(RemoteCoverUrls),
    Board,
    Missing,
}

/// 不重复查曲目库；临时窗口、长期元数据、平台/音源 pic 与模板均由曲库统一解析。
pub(crate) async fn resolve_remote_urls(
    state: &AppState,
    target: &CoverTarget,
) -> Result<RemoteCoverUrls, CoverError> {
    match state.catalog.remote_cover(target).await {
        Ok(urls) => Ok(urls),
        Err(error) => match error.protocol().code {
            ErrorCode::BadRequest => Err(CoverError::BadRequest("封面目标标识或引用无效")),
            ErrorCode::Internal => Err(CoverError::Database(error.into())),
            // 找不到元数据或上游暂时失败时仍交付占位图，不能覆盖前面的权限错误。
            code => {
                tracing::debug!(?code, "曲库封面地址暂不可用，使用本地兜底");
                Ok(RemoteCoverUrls::default())
            }
        },
    }
}

pub(crate) fn validate_target(target: &CoverTarget) -> Result<(), CoverError> {
    let valid_id = |value: &str| {
        !value.is_empty()
            && value.len() <= 256
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    let valid_ref = |platform: &str, id: Option<&str>, name: &str| {
        validate_platform_id(platform)
            && id.is_none_or(|id| {
                !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
            })
            && (id.is_some() || !name.trim().is_empty())
            && name.len() <= 512
    };
    let valid = match target {
        CoverTarget::Track { track_id } => validate_track_id(track_id),
        CoverTarget::Playlist { playlist_id } => {
            playlist_id.starts_with("pl-") && valid_id(playlist_id) && playlist_id.len() > 3
        }
        CoverTarget::Cover { cover_id } => {
            !cover_id.is_empty() && cover_id.len() <= 256 && !cover_id.chars().any(char::is_control)
        }
        CoverTarget::Board { board_id } => board_id
            .strip_prefix("lb-")
            .and_then(|v| v.split_once('-'))
            .is_some_and(|(platform, key)| {
                validate_platform_id(platform)
                    && !key.trim().is_empty()
                    && key != "0"
                    && key.len() <= 256
                    && !key.chars().any(char::is_control)
            }),
        CoverTarget::Album { album } => {
            valid_ref(&album.platform, album.id.as_deref(), &album.name)
                && album.artist.len() <= 512
                && album.cover.as_ref().is_none_or(|v| v.len() <= 4096)
        }
        CoverTarget::Artist { artist } => {
            valid_ref(&artist.platform, artist.id.as_deref(), &artist.name)
                && artist.avatar.as_ref().is_none_or(|v| v.len() <= 4096)
        }
    };
    if valid {
        Ok(())
    } else {
        Err(CoverError::BadRequest("封面目标标识或引用无效"))
    }
}

async fn actor(db: &Db, user_id: i64) -> Result<CoverActor, CoverError> {
    if user_id <= 0 {
        return Err(CoverError::BadRequest("userId 必须为正整数"));
    }
    db.cover_actor(user_id)
        .await
        .map_err(CoverError::Database)?
        .ok_or(CoverError::NotFound)
}

/// 准备票据只做目标和权限检查，不把大图留在票据表中。
pub(crate) async fn authorize_target(
    db: &Db,
    user_id: i64,
    target: &CoverTarget,
) -> Result<(), CoverError> {
    validate_target(target)?;
    let actor = actor(db, user_id).await?;
    match target {
        CoverTarget::Cover { cover_id } => {
            if !db
                .can_read_cover(cover_id, actor)
                .await
                .map_err(CoverError::Database)?
            {
                return Err(CoverError::NotFound);
            }
        }
        CoverTarget::Playlist { playlist_id } => match db
            .playlist_cover_access(playlist_id, actor)
            .await
            .map_err(CoverError::Database)?
        {
            PlaylistCoverAccess::Missing => return Err(CoverError::NotFound),
            PlaylistCoverAccess::Forbidden => return Err(CoverError::Forbidden),
            PlaylistCoverAccess::Readable { .. } => {}
        },
        _ => {}
    }
    Ok(())
}

pub(crate) async fn resolve_target(
    state: &AppState,
    user_id: i64,
    target: &CoverTarget,
) -> Result<ResolvedCover, CoverError> {
    validate_target(target)?;
    let actor = actor(&state.db, user_id).await?;
    match target {
        CoverTarget::Cover { cover_id } => {
            if !state
                .db
                .can_read_cover(cover_id, actor)
                .await
                .map_err(CoverError::Database)?
            {
                return Err(CoverError::NotFound);
            }
            Ok(state
                .db
                .read_cover(cover_id, actor)
                .await
                .map_err(CoverError::Database)?
                .map_or(ResolvedCover::Missing, ResolvedCover::Uploaded))
        }
        CoverTarget::Playlist { playlist_id } => {
            let (cover_id, track_id) = match state
                .db
                .playlist_cover_access(playlist_id, actor)
                .await
                .map_err(CoverError::Database)?
            {
                PlaylistCoverAccess::Missing => return Err(CoverError::NotFound),
                PlaylistCoverAccess::Forbidden => return Err(CoverError::Forbidden),
                PlaylistCoverAccess::Readable { cover_id, track_id } => (cover_id, track_id),
            };
            if let Some(id) = cover_id
                && let Some(image) = state
                    .db
                    .read_cover(&id, actor)
                    .await
                    .map_err(CoverError::Database)?
            {
                return Ok(ResolvedCover::Uploaded(image));
            }
            match track_id {
                Some(id) => Ok(ResolvedCover::Remote(
                    resolve_remote_urls(state, &CoverTarget::Track { track_id: id }).await?,
                )),
                None => Ok(ResolvedCover::Missing),
            }
        }
        CoverTarget::Board { .. } => {
            // 与 Go 及 H3 一致：榜单没有远端专属图时使用稳定本地图，不扫描整榜找首曲。
            let urls = resolve_remote_urls(state, target).await?;
            if urls.primary.is_some() || urls.fallback.is_some() {
                Ok(ResolvedCover::Remote(urls))
            } else {
                Ok(ResolvedCover::Board)
            }
        }
        _ => Ok(ResolvedCover::Remote(
            resolve_remote_urls(state, target).await?,
        )),
    }
}
