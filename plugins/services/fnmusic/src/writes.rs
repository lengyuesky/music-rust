use std::collections::HashSet;

use axum::{http::StatusCode, response::Response};
use lxsc_proto::host::*;
use serde::Deserialize;
use serde_json::json;

use crate::{
    common::{Call, FnError, FnResult, success},
    ids::{Resource, valid_guid},
    library::playlist_view,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Presentation {
    #[serde(default)]
    guid: String,
    name: String,
    cover_id: Option<String>,
}

fn name(value: &str) -> FnResult<String> {
    let name = value.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(FnError::bad_request("歌单名称必须为 1–100 个字符"));
    }
    Ok(name.into())
}

async fn cover(
    call: &Call,
    value: Option<String>,
    playlist: Option<&Playlist>,
) -> FnResult<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_empty() {
        return Ok(Some(value));
    }
    if !valid_guid(&value) {
        if let Some(playlist) = playlist
            && playlist_view(call, playlist).await?["coverId"] == value
        {
            return Ok(None);
        }
        return Err(FnError::bad_request("封面标识无效"));
    }
    let Resource::Cover { id } = call.resolve(&value, "cover").await? else {
        unreachable!()
    };
    Ok(Some(id))
}

pub async fn create_playlist(call: &Call) -> FnResult<Response> {
    let body: Presentation = call.json()?;
    let name = name(&body.name)?;
    let cover_id = cover(call, body.cover_id, None).await?;
    call.recheck().await?;
    let playlist = call
        .host
        .playlists_create(&PlaylistsCreateRequest {
            user_id: call.user().id,
            name,
            comment: Some(String::new()),
            public: Some(false),
            track_ids: None,
            cover_id,
        })
        .await?
        .playlist;
    // 忽略客户端 userId/public，飞牛新建必须是当前用户的私有歌单。
    let resource = Resource::Playlist { id: playlist.id };
    call.register(vec![resource.clone()]).await?;
    Ok(success(json!({"guid":resource.guid()})))
}

pub async fn edit_playlist(call: &Call) -> FnResult<Response> {
    let body: Presentation = call.json()?;
    let name = name(&body.name)?;
    let playlist = call.playlist_access(&body.guid, true).await?;
    let cover_id = cover(call, body.cover_id, Some(&playlist)).await?;
    call.recheck().await?;
    call.host
        .playlists_update(&PlaylistsUpdateRequest {
            user_id: call.user().id,
            id: playlist.id,
            name: Some(name),
            comment: None,
            public: None,
            cover_id,
        })
        .await?;
    Ok(success(json!({"guid":body.guid})))
}

#[derive(Deserialize)]
struct Guid {
    guid: String,
}

pub async fn delete_playlist(call: &Call) -> FnResult<Response> {
    let body: Guid = call.json()?;
    let playlist = call.playlist_access(&body.guid, true).await?;
    call.recheck().await?;
    call.host
        .playlists_delete(&UserPlaylistRequest {
            user_id: call.user().id,
            id: playlist.id,
        })
        .await?;
    Ok(success(json!({"guid":body.guid})))
}

#[derive(Deserialize)]
struct TrackMutation {
    guid: String,
    #[serde(rename = "trackGUIDs")]
    track_guids: Vec<String>,
    #[serde(default, rename = "expectedRevision")]
    expected_revision: Option<u64>,
}

async fn track_ids(call: &Call, guids: &[String], authorize: bool) -> FnResult<Vec<String>> {
    let mut seen = HashSet::new();
    let guids: Vec<_> = guids
        .iter()
        .filter(|guid| seen.insert((*guid).clone()))
        .cloned()
        .collect();
    let resources = call.resolve_many(&guids, "track").await?;
    let mut ids = Vec::new();
    let mut library = Vec::new();
    for (guid, resource) in guids.iter().zip(resources) {
        let Resource::Track { id } = resource else {
            unreachable!()
        };
        if authorize && call.app.granted(call.session_key(), guid).is_none() {
            library.push(id.clone());
        }
        ids.push(id);
    }
    if authorize && !library.is_empty() {
        let allowed: HashSet<_> = call
            .host
            .library_contains(&LibraryContainsRequest {
                user_id: call.user().id,
                track_ids: library.clone(),
            })
            .await?
            .ids
            .into_iter()
            .collect();
        if library.iter().any(|id| !allowed.contains(id)) {
            return Err(FnError::not_found());
        }
    }
    Ok(ids)
}

pub async fn playlist_tracks(call: &Call, add: bool) -> FnResult<Response> {
    let body: TrackMutation = call.json()?;
    if !(1..=PLAYLIST_TRACKS_MAX).contains(&body.track_guids.len()) {
        return Err(FnError::bad_request("请选择 1–2000 首歌曲"));
    }
    let playlist = call.playlist_access(&body.guid, true).await?;
    if body
        .expected_revision
        .is_some_and(|expected| expected != playlist.revision)
    {
        return Err(FnError::new(
            StatusCode::CONFLICT,
            "歌单已更新，请刷新后重试",
        ));
    }
    let ids = track_ids(call, &body.track_guids, add).await?;
    call.recheck().await?;
    // 授权发生在进入宿主事务前的最后一步；本地搜索过期与资料库撤权均不能静默放行。
    if add {
        track_ids(call, &body.track_guids, true).await?;
    }
    let changed = if let Some(expected_revision) = body.expected_revision {
        let old = playlist.track_ids.unwrap_or_default();
        let (track_ids, changed) = if add {
            let old_set: HashSet<_> = old.iter().collect();
            let mut fresh: Vec<_> = ids.into_iter().filter(|id| !old_set.contains(id)).collect();
            let changed = fresh.len();
            fresh.extend(old);
            (fresh, changed)
        } else {
            let removed: HashSet<_> = ids.into_iter().collect();
            let fresh: Vec<_> = old
                .iter()
                .filter(|id| !removed.contains(*id))
                .cloned()
                .collect();
            let changed = old.len() - fresh.len();
            (fresh, changed)
        };
        call.host
            .playlists_tracks_replace(&PlaylistsTracksReplaceRequest {
                user_id: call.user().id,
                id: playlist.id,
                track_ids,
                expected_revision: Some(expected_revision),
            })
            .await?;
        changed as u32
    } else if add {
        call.host
            .playlists_tracks_add(&PlaylistsTracksAddRequest {
                user_id: call.user().id,
                id: playlist.id,
                track_ids: ids,
                at: PlaylistInsertAt::Start,
            })
            .await?
            .added
    } else {
        call.host
            .playlists_tracks_remove(&PlaylistsTracksRemoveRequest {
                user_id: call.user().id,
                id: playlist.id,
                track_ids: ids,
            })
            .await?
            .removed
    };
    Ok(success(if add {
        json!({"guid":body.guid,"added":changed})
    } else {
        json!({"guid":body.guid,"removed":changed})
    }))
}

#[derive(Deserialize)]
struct Favorite {
    #[serde(rename = "trackGUID")]
    guid: String,
}

pub async fn favorite(call: &Call, starred: bool) -> FnResult<Response> {
    let body: Favorite = call.json()?;
    let ids = track_ids(call, std::slice::from_ref(&body.guid), starred).await?;
    call.recheck().await?;
    if starred {
        track_ids(call, std::slice::from_ref(&body.guid), true).await?;
    }
    call.host
        .stars_set(&StarsSetRequest {
            user_id: call.user().id,
            starred,
            items: ids
                .into_iter()
                .map(|track_id| StarItem::Track { track_id })
                .collect(),
        })
        .await?;
    Ok(success(json!({"trackGUID":body.guid})))
}
