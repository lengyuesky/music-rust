use lxsc_proto::host::{Empty, UserIdRequest};
use serde_json::{Value, json};

use crate::{
    RequestContext,
    response::{ApiError, ApiResult, Payload},
};

pub(crate) fn user_object(username: &str, admin: bool) -> Value {
    json!({
        "username": username, "email": format!("{username}@lxsc"), "scrobblingEnabled": true,
        "adminRole": admin, "settingsRole": admin, "downloadRole": true, "uploadRole": false,
        "playlistRole": true, "coverArtRole": false, "commentRole": false, "podcastRole": false,
        "streamRole": true, "jukeboxRole": false, "shareRole": false, "videoConversionRole": false, "folder": [1],
    })
}

pub(crate) async fn handle(ctx: &mut RequestContext, endpoint: &str) -> ApiResult<Payload> {
    Ok(match endpoint {
        "ping" => Payload::empty(),
        "getLicense" => Payload::new(
            "license",
            json!({"valid": true, "email": "lxsc@localhost", "licenseExpires": "2099-01-01T00:00:00Z"}),
        ),
        "getOpenSubsonicExtensions" => Payload::new(
            "openSubsonicExtensions",
            json!([
                {"name": "formPost", "versions": [1]},
                {"name": "songLyrics", "versions": [1]},
                {"name": "apiKeyAuthentication", "versions": [1]},
            ]),
        ),
        "tokenInfo" => Payload::new("tokenInfo", json!({"username": ctx.user.name})),
        "getMusicFolders" => Payload::new(
            "musicFolders",
            json!({"musicFolder": [{"id": 1, "name": "在线音乐"}]}),
        ),
        "getUser" => {
            let username = ctx.params.get("username");
            let user = if username.is_empty() || username == ctx.user.name {
                ctx.host
                    .users_get(&UserIdRequest {
                        user_id: ctx.user.id,
                    })
                    .await?
                    .user
            } else {
                if !ctx.user.is_admin {
                    return Err(ApiError::forbidden());
                }
                ctx.host
                    .users_list(&Empty {})
                    .await?
                    .items
                    .into_iter()
                    .find(|user| user.name == username)
                    .ok_or_else(ApiError::not_found)?
            };
            Payload::new("user", user_object(&user.name, user.is_admin))
        }
        "getUsers" => {
            if !ctx.user.is_admin {
                return Err(ApiError::forbidden());
            }
            let users = ctx.host.users_list(&Empty {}).await?.items;
            Payload::new(
                "users",
                json!({"user": users.iter().map(|user| user_object(&user.name, user.is_admin)).collect::<Vec<_>>()}),
            )
        }
        "getScanStatus" | "startScan" => {
            Payload::new("scanStatus", json!({"scanning": false, "count": 0}))
        }
        "getBookmarks" => Payload::new("bookmarks", json!({"bookmark": []})),
        "getInternetRadioStations" => {
            Payload::new("internetRadioStations", json!({"internetRadioStation": []}))
        }
        "getPodcasts" => Payload::new("podcasts", json!({"channel": []})),
        "getNewestPodcasts" => Payload::new("newestPodcasts", json!({"episode": []})),
        "getShares" => Payload::new("shares", json!({"share": []})),
        "getVideos" => Payload::new("videos", json!({"video": []})),
        "getAvatar" => return Err(ApiError::not_found()),
        _ => return Err(ApiError::new(0, "不支持此系统方法")),
    })
}
