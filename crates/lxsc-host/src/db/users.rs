//! 用户资料、管理员不变量与可逆口令的持久化；对外资料始终使用不含口令的协议 User。

use anyhow::{Result, ensure};
use lxsc_proto::{Quality, host::User};
use rusqlite::{OptionalExtension, Row, Transaction, params};

use crate::{
    config::validate_admin_credentials,
    secret::{SecretBox, random_token},
};

use super::{Db, now_ms};

/// 只在宿主认证领域使用，不实现 Serialize 或 Debug，不能送入 Web/插件响应。
pub(crate) struct UserCredentials {
    pub(crate) user: User,
    pub(crate) password_enc: String,
}

#[derive(Default)]
pub(crate) struct UserPatch {
    pub(crate) name: Option<String>,
    pub(crate) quality: Option<Quality>,
    pub(crate) is_admin: Option<bool>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum UserError {
    #[error("用户不存在")]
    NotFound,
    #[error("用户名已被使用")]
    DuplicateName,
    #[error("不能删除或降级最后一个管理员")]
    LastAdministrator,
    #[error("口令已被其它请求修改，请重新登录")]
    PasswordChanged,
    #[error("用户数据操作失败")]
    Internal(#[from] anyhow::Error),
}

const USER_COLUMNS: &str = "id, name, is_admin, quality, created_at, credential_version";

pub(super) fn read_user(row: &Row<'_>) -> rusqlite::Result<User> {
    let quality: String = row.get(3)?;
    let quality = serde_json::from_value(serde_json::Value::String(quality)).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(User {
        id: row.get(0)?,
        name: row.get(1)?,
        is_admin: row.get(2)?,
        quality,
        created_at: row.get(4)?,
        credential_version: row.get(5)?,
    })
}

fn user_in_transaction(tx: &Transaction<'_>, id: i64) -> Result<Option<User>> {
    Ok(tx
        .query_row(
            &format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"),
            [id],
            read_user,
        )
        .optional()?)
}

fn protect_last_admin(tx: &Transaction<'_>, user: &User) -> Result<bool> {
    if !user.is_admin {
        return Ok(false);
    }
    let count: i64 = tx.query_row("SELECT count(*) FROM users WHERE is_admin = 1", [], |row| {
        row.get(0)
    })?;
    Ok(count <= 1)
}

fn insert_error(error: rusqlite::Error) -> anyhow::Error {
    if matches!(&error, rusqlite::Error::SqliteFailure(code, _) if code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE)
    {
        UserError::DuplicateName.into()
    } else {
        error.into()
    }
}

fn domain_error(error: anyhow::Error) -> UserError {
    match error.downcast::<UserError>() {
        Ok(error) => error,
        Err(error) => UserError::Internal(error),
    }
}

impl Db {
    /// 仅空用户库创建管理员；已存在用户时完全忽略启动口令，不覆盖已有账户。
    pub async fn bootstrap_admin(
        &self,
        user: &str,
        password: &str,
        key: &SecretBox,
    ) -> Result<bool> {
        let (user, password) = (user.to_owned(), password.to_owned());
        let key = key.clone();
        self.main_write_tx(move |tx| {
            let has_users: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |row| row.get(0))?;
            if has_users { return Ok(false); }
            ensure!(!password.is_empty(), "数据库中还没有用户，请设置 LXSC_ADMIN_PASSWORD 或 config.yaml 的 admin_password（至少 12 个字符且不同于用户名），然后重新启动");
            validate_admin_credentials(&user, &password)?;
            tx.execute(
                "INSERT INTO users(name, password_enc, credential_version, is_admin, created_at)
                 VALUES (?1, ?2, ?3, 1, ?4)",
                params![user.trim(), key.encrypt(&password)?, random_token(16), now_ms()],
            )?;
            Ok(true)
        }).await
    }

    pub(crate) async fn user(&self, id: i64) -> Result<Option<User>> {
        self.main_read_tx(move |tx| user_in_transaction(tx, id))
            .await
    }

    pub(crate) async fn user_credentials(&self, name: &str) -> Result<Option<UserCredentials>> {
        let name = name.to_owned();
        self.main_read_tx(move |tx| {
            Ok(tx
                .query_row(
                    &format!("SELECT {USER_COLUMNS}, password_enc FROM users WHERE name = ?1"),
                    [name],
                    |row| {
                        Ok(UserCredentials {
                            user: read_user(row)?,
                            password_enc: row.get(6)?,
                        })
                    },
                )
                .optional()?)
        })
        .await
    }

    pub(crate) async fn list_users(&self) -> Result<Vec<User>> {
        self.main_read_tx(|tx| {
            let mut statement =
                tx.prepare(&format!("SELECT {USER_COLUMNS} FROM users ORDER BY id"))?;
            Ok(statement
                .query_map([], read_user)?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub(crate) async fn users_page(&self, limit: u32, offset: i64) -> Result<(Vec<User>, u64)> {
        self.main_read_tx(move |tx| {
            let total: i64 = tx.query_row("SELECT count(*) FROM users", [], |row| row.get(0))?;
            let mut statement = tx.prepare(&format!(
                "SELECT {USER_COLUMNS} FROM users ORDER BY id LIMIT ?1 OFFSET ?2"
            ))?;
            let users = statement
                .query_map(params![limit, offset], read_user)?
                .collect::<rusqlite::Result<_>>()?;
            Ok((users, u64::try_from(total)?))
        })
        .await
    }

    pub(crate) async fn create_user(
        &self,
        name: String,
        password_enc: String,
        is_admin: bool,
        quality: Quality,
    ) -> Result<User, UserError> {
        self.main_write_tx(move |tx| {
            tx.execute(
                "INSERT INTO users(name, password_enc, credential_version, is_admin, quality, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![name, password_enc, random_token(16), is_admin, quality.as_str(), now_ms()],
            ).map_err(insert_error)?;
            user_in_transaction(tx, tx.last_insert_rowid())?.ok_or_else(|| UserError::NotFound.into())
        }).await.map_err(domain_error)
    }

    pub(crate) async fn update_user(&self, id: i64, patch: UserPatch) -> Result<User, UserError> {
        self.main_write_tx(move |tx| {
            let mut user = user_in_transaction(tx, id)?.ok_or(UserError::NotFound)?;
            if patch.is_admin == Some(false) && protect_last_admin(tx, &user)? {
                return Err(UserError::LastAdministrator.into());
            }
            if let Some(name) = patch.name {
                user.name = name;
            }
            if let Some(quality) = patch.quality {
                user.quality = quality;
            }
            if let Some(is_admin) = patch.is_admin {
                user.is_admin = is_admin;
            }
            tx.execute(
                "UPDATE users SET name = ?1, quality = ?2, is_admin = ?3 WHERE id = ?4",
                params![user.name, user.quality.as_str(), user.is_admin, id],
            )
            .map_err(insert_error)?;
            Ok(user)
        })
        .await
        .map_err(domain_error)
    }

    /// expected_version 用于改自己的口令，防止验证后被并发重置的旧口令覆盖新口令。
    pub(crate) async fn replace_user_password(
        &self,
        id: i64,
        expected_version: Option<String>,
        password_enc: String,
    ) -> Result<(), UserError> {
        self.main_write_tx(move |tx| {
            let changed = tx.execute(
                "UPDATE users SET password_enc = ?1, credential_version = ?2
                 WHERE id = ?3 AND (?4 IS NULL OR credential_version = ?4)",
                params![password_enc, random_token(16), id, expected_version],
            )?;
            if changed == 0 {
                return Err(UserError::PasswordChanged.into());
            }
            Ok(())
        })
        .await
        .map_err(domain_error)
    }

    pub(crate) async fn delete_user(&self, id: i64) -> Result<(), UserError> {
        self.main_write_tx(move |tx| {
            let user = user_in_transaction(tx, id)?.ok_or(UserError::NotFound)?;
            if protect_last_admin(tx, &user)? {
                return Err(UserError::LastAdministrator.into());
            }
            tx.execute("DELETE FROM users WHERE id = ?1", [id])?;
            Ok(())
        })
        .await
        .map_err(domain_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn admin_is_created_only_when_no_users_exist() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path()).await?;
        let key = SecretBox::load(dir.path(), None)?;
        assert!(db.bootstrap_admin("admin", "short", &key).await.is_err());
        let (first, second) = tokio::join!(
            db.bootstrap_admin("admin", "a secure password", &key),
            db.bootstrap_admin("admin", "a secure password", &key),
        );
        assert_ne!(first?, second?);
        assert!(!db.bootstrap_admin("ignored", "", &key).await?);
        let encrypted = db.main_read(|conn| {
            Ok(conn.query_row(
                "SELECT password_enc FROM users WHERE name = 'admin' AND is_admin = 1 AND quality = '320k'",
                [], |row| row.get::<_, String>(0),
            )?)
        }).await?;
        assert_ne!(encrypted, "a secure password");
        assert_eq!(key.decrypt(&encrypted)?, "a secure password");
        Ok(())
    }
}
