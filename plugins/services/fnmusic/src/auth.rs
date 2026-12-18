use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::{
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use lxsc_proto::host::{AuthVerifyRequest, User, UserIdRequest};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    common::{Call, FnError, FnResult, success},
    ids::identifier,
};

#[derive(Clone)]
pub struct Session {
    pub user_id: i64,
    pub credential_version: String,
    pub expires: Instant,
    created: Instant,
    pub playback_id: String,
}

fn random_token() -> FnResult<String> {
    let mut bytes = [0; 32];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| FnError::new(StatusCode::INTERNAL_SERVER_ERROR, "无法创建音乐会话"))?;
    Ok(hex::encode(bytes))
}

fn token_key(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn request_token(headers: &HeaderMap) -> FnResult<String> {
    let mut token: Option<String> = None;
    let mut add = |value: &str| -> FnResult<()> {
        if value.is_empty() {
            return Ok(());
        }
        if value.len() != 64 || token.as_deref().is_some_and(|before| before != value) {
            return Err(invalid_token());
        }
        token = Some(value.to_owned());
        Ok(())
    };
    for header in headers.get_all(header::COOKIE).iter() {
        let value = header.to_str().map_err(|_| invalid_token())?;
        for cookie in value.split(';') {
            if let Some((name, value)) = cookie.trim().split_once('=')
                && name == "music-token"
            {
                let value = percent_encoding::percent_decode_str(value)
                    .decode_utf8()
                    .map_err(|_| invalid_token())?;
                add(&value)?;
            }
        }
    }
    for header in headers.get_all(header::AUTHORIZATION).iter() {
        let value = header.to_str().map_err(|_| invalid_token())?;
        let value = if value
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Bearer "))
        {
            value[7..].trim()
        } else {
            value
        };
        add(value)?;
    }
    token.ok_or_else(invalid_token)
}

fn invalid_token() -> FnError {
    FnError::new(StatusCode::UNAUTHORIZED, "INVALID TOKEN")
}

pub async fn authenticate(call: &mut Call) -> FnResult<()> {
    let key = token_key(&request_token(&call.headers)?);
    let session = call
        .app
        .sessions
        .lock()
        .unwrap()
        .get(&key)
        .ok_or_else(invalid_token)?;
    if session.expires <= Instant::now() {
        call.app.revoke(key);
        return Err(invalid_token());
    }
    let user = check_user(call, key, &session).await?;
    call.identity = Some((user, key, session));
    Ok(())
}

async fn check_user(call: &Call, key: [u8; 32], session: &Session) -> FnResult<User> {
    match call
        .host
        .users_get(&UserIdRequest {
            user_id: session.user_id,
        })
        .await
    {
        Ok(response)
            if response.user.id == session.user_id
                && response.user.credential_version == session.credential_version =>
        {
            Ok(response.user)
        }
        Ok(_) => {
            call.app.revoke(key);
            Err(invalid_token())
        }
        Err(error) => {
            let error = FnError::from(error);
            if matches!(
                error.status,
                StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ) {
                call.app.revoke(key);
                Err(invalid_token())
            } else {
                Err(error)
            }
        }
    }
}

impl Call {
    /// 写能力提交前再核对一次本地会话和宿主凭证版本；不保存口令或复用旧角色。
    pub async fn recheck(&self) -> FnResult<()> {
        let key = self.session_key();
        let session = self
            .app
            .sessions
            .lock()
            .unwrap()
            .get(&key)
            .ok_or_else(invalid_token)?;
        if session.expires <= Instant::now() {
            self.app.revoke(key);
            return Err(invalid_token());
        }
        check_user(self, key, &session).await?;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Login {
    username: String,
    password: String,
    #[serde(default)]
    device_id: String,
}

pub async fn login(call: &Call) -> FnResult<Response> {
    let body: Login = call.json()?;
    let username = body.username.trim().to_owned();
    if username.is_empty()
        || username.len() > 128
        || body.device_id.len() > 128
        || body.password.is_empty()
        || body.password.len() > 4096
    {
        return Err(FnError::bad_request("登录参数错误"));
    }
    let request = if body.password.len() == 64
        && body.password.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        AuthVerifyRequest::Sha256 {
            username,
            digest: body.password.to_ascii_lowercase(),
        }
    } else {
        AuthVerifyRequest::Password {
            username,
            password: body.password,
        }
    };
    let user = call.host.auth_verify(&request).await?.user;
    // 只把用户标识、凭证版本和随机播放关联键留下；请求中的凭据到这里即被丢弃。
    drop(request);
    let token = random_token()?;
    let key = token_key(&token);
    let now = Instant::now();
    let session = Session {
        user_id: user.id,
        credential_version: user.credential_version.clone(),
        expires: now + Duration::from_secs(7 * 24 * 3600),
        created: now,
        playback_id: random_token()?,
    };
    let expired: Vec<_> = call
        .app
        .sessions
        .lock()
        .unwrap()
        .entries
        .iter()
        .filter(|(_, (session, _))| session.expires <= now)
        .map(|(key, _)| *key)
        .collect();
    for key in expired {
        call.app.revoke(key);
    }
    loop {
        let oldest = {
            let cache = call.app.sessions.lock().unwrap();
            let entries: Vec<_> = cache
                .entries
                .iter()
                .filter(|(_, (session, _))| session.user_id == user.id)
                .collect();
            if entries.len() < 10 {
                None
            } else {
                entries
                    .into_iter()
                    .min_by_key(|(_, (session, _))| session.created)
                    .map(|(key, _)| *key)
            }
        };
        if let Some(key) = oldest {
            call.app.revoke(key);
        } else {
            break;
        }
    }
    let oldest_global = {
        let cache = call.app.sessions.lock().unwrap();
        (cache.entries.len() >= 4096)
            .then(|| {
                cache
                    .entries
                    .iter()
                    .min_by_key(|(_, (session, _))| session.created)
                    .map(|(key, _)| *key)
            })
            .flatten()
    };
    if let Some(key) = oldest_global {
        call.app.revoke(key);
    }
    call.app.sessions.lock().unwrap().insert(key, session);
    let mut response = success(json!({"user":user_view(&user),"userToken":token}));
    cookie(call, &mut response, &token, 7 * 24 * 3600)?;
    Ok(response)
}

pub fn logout(call: &Call) -> FnResult<Response> {
    call.app.revoke(call.session_key());
    let mut response = success(json!({}));
    cookie(call, &mut response, "", 0)?;
    Ok(response)
}

fn cookie(call: &Call, response: &mut Response, token: &str, seconds: u64) -> FnResult<()> {
    let value = format!(
        "music-token={token}; Path={}/music; Max-Age={seconds}; HttpOnly; SameSite=Strict{}",
        call.context.mount,
        if call.context.secure { "; Secure" } else { "" }
    );
    response.headers_mut().insert(
        header::SET_COOKIE,
        value
            .parse()
            .map_err(|_| FnError::bad_request("宿主挂载前缀无效"))?,
    );
    Ok(())
}

pub fn user_view(user: &User) -> Value {
    json!({"guid":identifier("user", &user.id.to_string()),"name":user.name,
        "role":if user.is_admin { "admin" } else { "member" },"createdAt":user.created_at / 1000,
        "updatedAt":user.created_at / 1000,
        "lastAccessedAt":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()})
}
