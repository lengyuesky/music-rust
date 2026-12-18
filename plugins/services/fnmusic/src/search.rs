use std::collections::HashMap;

use axum::{http::StatusCode, response::Response};
use lxsc_plugin_sdk::HostError;
use lxsc_proto::{Track, host::*};
use serde_json::{Value, json};

use crate::{
    common::{Call, FnError, FnResult, success},
    ids::{Resource, track_resources},
    library::{
        album_artist, grant_track, group_from_track, group_view, playlist_view, starred, track_view,
    },
};

enum Candidate {
    Track(Box<Track>, bool),
    Group(Box<Resource>, u64, bool),
    Playlist(Box<Playlist>),
}

impl Candidate {
    fn guid(&self) -> String {
        match self {
            Self::Track(track, _) => Resource::Track {
                id: track.id.clone().unwrap_or_else(|| track.host_id()),
            }
            .guid(),
            Self::Group(resource, _, _) => resource.guid(),
            Self::Playlist(playlist) => Resource::Playlist {
                id: playlist.id.clone(),
            }
            .guid(),
        }
    }
}

struct Outcome {
    items: Vec<Candidate>,
    error: Option<FnError>,
}

fn matches(query: &str, values: &[&str]) -> bool {
    let query = query.to_lowercase();
    values
        .iter()
        .any(|value| value.to_lowercase().contains(&query))
}

fn query(call: &Call) -> FnResult<&str> {
    let value = call.query("q").trim();
    if value.len() > 512 || value.contains(['\0', '\r', '\n']) {
        return Err(FnError::bad_request("搜索关键词无效或过长"));
    }
    Ok(value)
}

fn search_timeout() -> FnError {
    FnError::new(StatusCode::GATEWAY_TIMEOUT, "搜索来源响应超时")
}

async fn bounded_host<T>(
    deadline: tokio::time::Instant,
    future: impl std::future::Future<Output = Result<T, HostError>>,
) -> FnResult<T> {
    tokio::time::timeout_at(deadline, future)
        .await
        .map_err(|_| search_timeout())?
        .map_err(FnError::from)
}

async fn candidates(call: &Call, query: &str, kind: &str) -> FnResult<Outcome> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    let mut items = Vec::new();
    if query.is_empty() {
        return Ok(Outcome { items, error: None });
    }
    if kind == "playlist" {
        for playlist in bounded_host(
            deadline,
            call.host.playlists_list(&UserIdRequest {
                user_id: call.user().id,
            }),
        )
        .await?
        .items
        {
            if matches(
                query,
                &[
                    &playlist.name,
                    playlist.comment.as_deref().unwrap_or_default(),
                ],
            ) {
                items.push(Candidate::Playlist(Box::new(playlist)));
            }
        }
        return Ok(Outcome { items, error: None });
    }
    let mut seen = HashMap::new();
    let local = tokio::time::timeout_at(deadline, call.visible_tracks())
        .await
        .map_err(|_| search_timeout())??;
    for track in local {
        let artist_names = track
            .artists
            .iter()
            .map(|artist| artist.name.as_str())
            .collect::<Vec<_>>()
            .join("、");
        let album_name = track
            .album
            .as_ref()
            .map(|album| album.name.as_str())
            .unwrap_or_default();
        let matched = match kind {
            "track" => matches(query, &[&track.name, &artist_names, album_name]),
            "album" => matches(query, &[album_name, &artist_names]),
            _ => matches(query, &[&artist_names]),
        };
        if !matched {
            continue;
        }
        let candidate = if kind == "track" {
            Candidate::Track(Box::new(track), true)
        } else {
            Candidate::Group(Box::new(group_from_track(&track, kind)), 1, true)
        };
        let guid = candidate.guid();
        if let Some(index) = seen.get(&guid).copied() {
            if let Candidate::Group(_, count, _) = &mut items[index] {
                *count += 1;
            }
        } else {
            seen.insert(guid, items.len());
            items.push(candidate);
        }
    }
    // 上游失败或超时不能抹掉已经按资料库权限取得的本地匹配。
    let settings = match bounded_host(deadline, call.host.settings()).await {
        Ok(settings) => settings,
        Err(error) => {
            return Ok(Outcome {
                items,
                error: Some(error),
            });
        }
    };
    if settings.platforms.is_empty() {
        return Ok(Outcome { items, error: None });
    }
    let platforms = Some(
        settings
            .platforms
            .into_iter()
            .map(|platform| platform.id)
            .collect(),
    );
    let limit = settings.search_limit.clamp(1, 50);
    let request = CatalogSearchRequest {
        query: query.into(),
        platforms,
        page: 1,
        limit,
    };
    let mut remote = Vec::new();
    let error = match kind {
        "track" => {
            match bounded_host(
                deadline,
                call.host
                    .catalog_search_tracks(&CatalogSearchTracksRequest {
                        query: request.query,
                        platforms: request.platforms,
                        page: 1,
                        limit,
                        stream: Some(false),
                    }),
            )
            .await
            {
                Ok(response) => {
                    for track in response.items {
                        if track.validate().is_ok() {
                            remote.push(Candidate::Track(Box::new(track), false));
                        }
                    }
                    None
                }
                Err(error) => Some(error),
            }
        }
        "album" => match bounded_host(deadline, call.host.catalog_search_albums(&request)).await {
            Ok(response) => {
                remote.extend(response.items.into_iter().map(|album| {
                    let count = album.track_count.unwrap_or_default();
                    Candidate::Group(Box::new(Resource::Album { album }), count, false)
                }));
                None
            }
            Err(error) => Some(error),
        },
        _ => match bounded_host(deadline, call.host.catalog_search_artists(&request)).await {
            Ok(response) => {
                remote.extend(response.items.into_iter().map(|artist| {
                    Candidate::Group(Box::new(Resource::Artist { artist }), 0, false)
                }));
                None
            }
            Err(error) => Some(error),
        },
    };
    for candidate in remote {
        let guid = candidate.guid();
        if let Some(index) = seen.get(&guid).copied() {
            // 只有独立返回的公共歌手/专辑才可替换本地摘要；本地曲目搜索不能额外授予临时权限。
            if kind != "track" {
                items[index] = candidate;
            }
        } else {
            seen.insert(guid, items.len());
            items.push(candidate);
        }
    }
    Ok(Outcome { items, error })
}

async fn views(call: &Call, items: &[Candidate]) -> FnResult<Vec<Value>> {
    let mut resources = Vec::new();
    for item in items {
        match item {
            Candidate::Track(track, _) => resources.extend(track_resources(track)),
            Candidate::Group(resource, _, _) => {
                resources.push((**resource).clone());
                if let Resource::Album { album } = &**resource {
                    resources.push(album_artist(album));
                }
            }
            Candidate::Playlist(playlist) => resources.push(Resource::Playlist {
                id: playlist.id.clone(),
            }),
        }
    }
    call.register(resources).await?;
    let stars = if items
        .iter()
        .any(|item| matches!(item, Candidate::Track(..)))
    {
        starred(call).await?
    } else {
        Default::default()
    };
    let server_id = call.server_id().await?;
    let mut result = Vec::new();
    for item in items {
        let view = match item {
            Candidate::Track(track, local) => {
                let id = track.id.clone().unwrap_or_else(|| track.host_id());
                if !local {
                    grant_track(call, track);
                }
                let has_lyric = call
                    .host
                    .catalog_lyric(&CatalogLyricRequest {
                        track_id: id.clone(),
                        cached_only: Some(true),
                    })
                    .await
                    .is_ok_and(|lyrics| crate::lyrics::usable(&lyrics));
                track_view(track, &id, stars.contains(&id), has_lyric, server_id)
            }
            Candidate::Group(resource, count, local) => {
                if !local {
                    call.app
                        .grant(call.session_key(), (**resource).clone(), None);
                    if let Resource::Album { album } = &**resource {
                        call.app
                            .grant(call.session_key(), album_artist(album), None);
                    }
                }
                group_view(call, resource, *count).await?
            }
            Candidate::Playlist(playlist) => playlist_view(call, playlist).await?,
        };
        result.push(view);
    }
    Ok(result)
}

pub async fn page(call: &Call, kind: &str) -> FnResult<Response> {
    let query = query(call)?;
    let outcome = candidates(call, query, kind).await?;
    if outcome.items.is_empty()
        && let Some(error) = outcome.error
    {
        return Err(error);
    }
    let (start, end) = call.bounds(outcome.items.len(), false);
    Ok(success(
        json!({"list":views(call, &outcome.items[start..end]).await?,"total":outcome.items.len(),"sort":""}),
    ))
}

pub async fn suggest(call: &Call) -> FnResult<Response> {
    let query = query(call)?;
    let kinds = ["track", "album", "artist", "playlist"];
    let outcomes =
        futures_util::future::join_all(kinds.iter().map(|kind| candidates(call, query, kind)))
            .await;
    let mut data = serde_json::Map::new();
    let mut error = None;
    let mut count = 0;
    for (kind, outcome) in kinds.into_iter().zip(outcomes) {
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(failure) => Outcome {
                items: vec![],
                error: Some(failure),
            },
        };
        if error.is_none() {
            error = outcome.error;
        }
        count += outcome.items.len();
        data.insert(kind.into(), json!({"items":views(call, &outcome.items[..outcome.items.len().min(5)]).await?,"total":outcome.items.len()}));
    }
    if count == 0
        && let Some(error) = error
    {
        return Err(error);
    }
    Ok(success(Value::Object(data)))
}
