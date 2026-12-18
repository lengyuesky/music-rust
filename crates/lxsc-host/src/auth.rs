//! 宿主凭据校验、用户管理规则与 Web 会话的单一入口。
//! 密文仅在本领域内部读取；返回值始终是协议 User，不会包含口令或其密文。

use std::{net::IpAddr, sync::Arc, time::Instant};

use lxsc_proto::{
    ErrorCode, PluginError, Quality,
    host::{AuthVerifyRequest, User},
};
use md5::Md5;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::{
    db::{ApiKeyView, Db, UserError, UserPatch, now_ms},
    secret::{SecretBox, random_token},
};

mod limit;
mod session;
#[cfg(test)]
mod tests;

pub(crate) use session::{COOKIE_NAME, SESSION_SECONDS};

#[derive(Debug, thiserror::Error)]
pub(crate) enum AuthError {
    #[error("用户名、口令或 API key 不正确")]
    WrongCredentials,
    #[error("认证尝试过多，请稍后重试")]
    RateLimited(u64),
    #[error("{0}")]
    BadRequest(&'static str),
    #[error("用户不存在")]
    NotFound,
    #[error("{0}")]
    Conflict(&'static str),
    #[error("{0}")]
    User(#[from] UserError),
    #[error("认证服务操作失败")]
    Internal(#[from] anyhow::Error),
}

impl AuthError {
    pub(crate) fn into_protocol(self) -> PluginError {
        match self {
            Self::WrongCredentials => {
                PluginError::new(ErrorCode::WrongCredentials, "用户名、口令或 API key 不正确")
            }
            Self::RateLimited(retry) => {
                let mut error =
                    PluginError::new(ErrorCode::RateLimited, "认证尝试过多，请稍后重试");
                error.retry_after_ms = Some(retry);
                error
            }
            Self::BadRequest(message) => PluginError::new(ErrorCode::BadRequest, message),
            Self::NotFound | Self::User(UserError::NotFound) => {
                PluginError::new(ErrorCode::NotFound, "用户或 API key 不存在")
            }
            Self::Conflict(message) => PluginError::new(ErrorCode::Conflict, message),
            Self::User(UserError::DuplicateName) => {
                PluginError::new(ErrorCode::Conflict, "用户名已被使用")
            }
            Self::User(UserError::LastAdministrator) => {
                PluginError::new(ErrorCode::Conflict, "不能删除或降级最后一个管理员")
            }
            Self::User(UserError::PasswordChanged) => {
                PluginError::new(ErrorCode::Conflict, "口令已被其它请求修改，请重新登录")
            }
            Self::Internal(error) | Self::User(UserError::Internal(error)) => {
                tracing::error!(%error, "认证服务操作失败");
                PluginError::new(ErrorCode::Internal, "认证服务操作失败")
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct AuthService(Arc<Shared>);

struct Shared {
    db: Db,
    secret_box: SecretBox,
    limiter: limit::Limiter,
    sessions: session::Sessions,
}

impl AuthService {
    pub(crate) fn new(db: Db, secret_box: SecretBox) -> Self {
        Self(Arc::new(Shared {
            db,
            secret_box,
            limiter: Default::default(),
            sessions: Default::default(),
        }))
    }

    /// 四种方式与网页登录共用同一失败预算；没有客户端关联时不虚构地址。
    pub(crate) async fn verify(
        &self,
        request: &AuthVerifyRequest,
        address: Option<IpAddr>,
    ) -> Result<User, AuthError> {
        let identity = match request {
            AuthVerifyRequest::Password { username, .. }
            | AuthVerifyRequest::SubsonicToken { username, .. }
            | AuthVerifyRequest::Sha256 { username, .. } => format!("user:{}", username.trim()),
            AuthVerifyRequest::ApiKey { api_key } => {
                let hash = key_hash(api_key);
                match self.0.db.api_key_identity(hash.clone()).await? {
                    Some(name) => format!("user:{name}"),
                    None => format!("key:{hash}"),
                }
            }
        };
        let permit = self
            .0
            .limiter
            .begin(&identity, address, Instant::now())
            .map_err(AuthError::RateLimited)?;
        let result = self.verify_unlimited(request).await;
        permit.finish(result.is_ok());
        result
    }

    async fn verify_unlimited(&self, request: &AuthVerifyRequest) -> Result<User, AuthError> {
        let username = match request {
            AuthVerifyRequest::Password { username, .. }
            | AuthVerifyRequest::SubsonicToken { username, .. }
            | AuthVerifyRequest::Sha256 { username, .. } => username,
            AuthVerifyRequest::ApiKey { api_key } => {
                return self
                    .0
                    .db
                    .consume_api_key(key_hash(api_key), now_ms())
                    .await?
                    .ok_or(AuthError::WrongCredentials);
            }
        };
        let credentials = self.0.db.user_credentials(username.trim()).await?;
        let plain = match &credentials {
            Some(credentials) => self
                .0
                .secret_box
                .decrypt(&credentials.password_enc)
                .map_err(|_| AuthError::WrongCredentials)?,
            // 不存在的账户仍走同一摘要比较路径，不按口令前缀/长度提前退出。
            None => "lxsc:missing-credentials".into(),
        };
        let matched = verify_plain(request, &plain);
        match credentials {
            Some(credentials) if matched => Ok(credentials.user),
            _ => Err(AuthError::WrongCredentials),
        }
    }

    pub(crate) async fn user(&self, id: i64) -> Result<User, AuthError> {
        if id <= 0 {
            return Err(AuthError::BadRequest("用户 ID 必须是正整数"));
        }
        self.0.db.user(id).await?.ok_or(AuthError::NotFound)
    }

    pub(crate) async fn create_user(
        &self,
        name: String,
        password: String,
        is_admin: bool,
        quality: Quality,
    ) -> Result<User, AuthError> {
        let name = validate_name(&name)?;
        validate_password(&password)?;
        let encrypted = self.0.secret_box.encrypt(&password)?;
        Ok(self
            .0
            .db
            .create_user(name, encrypted, is_admin, quality)
            .await?)
    }

    pub(crate) async fn update_user(
        &self,
        id: i64,
        mut patch: UserPatch,
    ) -> Result<User, AuthError> {
        if let Some(name) = &patch.name {
            patch.name = Some(validate_name(name)?);
        }
        Ok(self.0.db.update_user(id, patch).await?)
    }

    pub(crate) async fn delete_user(&self, id: i64) -> Result<(), AuthError> {
        self.0.db.delete_user(id).await?;
        self.0.sessions.revoke_user(id);
        Ok(())
    }

    pub(crate) async fn reset_password(&self, id: i64, password: &str) -> Result<(), AuthError> {
        validate_password(password)?;
        self.user(id).await?;
        self.0
            .db
            .replace_user_password(id, None, self.0.secret_box.encrypt(password)?)
            .await?;
        self.0.sessions.revoke_user(id);
        Ok(())
    }

    pub(crate) async fn change_password(
        &self,
        user: &User,
        current: &str,
        new: &str,
        address: Option<IpAddr>,
    ) -> Result<(), AuthError> {
        validate_password(new)?;
        if current.is_empty() {
            return Err(AuthError::BadRequest("请输入当前口令"));
        }
        let verified = self
            .verify(
                &AuthVerifyRequest::Password {
                    username: user.name.clone(),
                    password: current.into(),
                },
                address,
            )
            .await?;
        if verified.id != user.id
            || !bool::from(
                verified
                    .credential_version
                    .as_bytes()
                    .ct_eq(user.credential_version.as_bytes()),
            )
        {
            return Err(AuthError::Conflict("口令已被其它请求修改，请重新登录"));
        }
        self.0
            .db
            .replace_user_password(
                user.id,
                Some(verified.credential_version),
                self.0.secret_box.encrypt(new)?,
            )
            .await?;
        self.0.sessions.revoke_user(user.id);
        Ok(())
    }

    pub(crate) fn start_session(&self, user: &User) -> String {
        self.0.sessions.start(user, Instant::now())
    }

    pub(crate) fn end_session(&self, token: &str) {
        self.0.sessions.end(token);
    }

    /// 每次请求重新读用户资料与版本，所以改名/音质/降级即时生效，改密/删除立即失效。
    pub(crate) async fn session_user(&self, token: &str) -> Result<Option<User>, AuthError> {
        let Some(session) = self.0.sessions.get(token, Instant::now()) else {
            return Ok(None);
        };
        let user = self.0.db.user(session.user_id).await?;
        if user.as_ref().is_some_and(|user| {
            bool::from(
                user.credential_version
                    .as_bytes()
                    .ct_eq(session.credential_version.as_bytes()),
            )
        }) {
            Ok(user)
        } else {
            self.0.sessions.end(token);
            Ok(None)
        }
    }

    /// 返回值的第二项仅供创建响应发送一次；数据库和后续列表没有明文或摘要。
    pub(crate) async fn create_api_key(
        &self,
        user_id: i64,
        label: &str,
        days: u32,
    ) -> Result<(ApiKeyView, String), AuthError> {
        let label = label.trim();
        if label.chars().count() > 100 || days > 3650 {
            return Err(AuthError::BadRequest(
                "密钥名称最多 100 个字符，有效期为 0–3650 天，0 表示长期有效",
            ));
        }
        self.user(user_id).await?;
        let api_key = format!("lxsc_{}", random_token(24));
        let expires = if days == 0 {
            None
        } else {
            Some(now_ms() + i64::from(days) * 86_400_000)
        };
        let label = if label.is_empty() { "客户端" } else { label };
        let key = self
            .0
            .db
            .create_api_key(user_id, key_hash(&api_key), label.into(), expires)
            .await?;
        Ok((key, api_key))
    }

    pub(crate) async fn delete_api_key(&self, user_id: i64, id: i64) -> Result<(), AuthError> {
        if !self.0.db.delete_api_key(user_id, id).await? {
            return Err(AuthError::NotFound);
        }
        Ok(())
    }
}

fn key_hash(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

fn verify_plain(request: &AuthVerifyRequest, plain: &str) -> bool {
    match request {
        AuthVerifyRequest::Password { password, .. } => {
            bool::from(Sha256::digest(plain.as_bytes()).ct_eq(&Sha256::digest(password.as_bytes())))
        }
        AuthVerifyRequest::Sha256 { digest, .. } => {
            let mut given = [0u8; 32];
            let valid = hex::decode_to_slice(digest, &mut given).is_ok();
            bool::from(Sha256::digest(plain.as_bytes()).ct_eq(&given)) & valid
        }
        AuthVerifyRequest::SubsonicToken { token, salt, .. } => {
            let mut hasher = Md5::new();
            hasher.update(plain.as_bytes());
            hasher.update(salt.as_bytes());
            let mut given = [0u8; 16];
            let valid = hex::decode_to_slice(token, &mut given).is_ok();
            bool::from(hasher.finalize().ct_eq(&given)) & valid
        }
        AuthVerifyRequest::ApiKey { .. } => false,
    }
}

fn validate_name(name: &str) -> Result<String, AuthError> {
    let name = name.trim();
    if name.is_empty() || name.len() > 200 || name.chars().any(char::is_control) {
        return Err(AuthError::BadRequest(
            "用户名不能为空白、不能包含控制字符，且不能超过 200 字节",
        ));
    }
    Ok(name.into())
}

pub(crate) fn validate_password(password: &str) -> Result<(), AuthError> {
    if password.trim().is_empty() || !(8..=128).contains(&password.chars().count()) {
        return Err(AuthError::BadRequest("口令须为 8–128 个字符且不能全为空白"));
    }
    Ok(())
}
