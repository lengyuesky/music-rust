use super::*;
use crate::AppState;
use std::time::Duration;

const PASSWORD: &str = "用户的测试口令-1234";

async fn fixture() -> (tempfile::TempDir, AppState, User) {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    let user = state
        .auth
        .create_user("alice".into(), PASSWORD.into(), false, Quality::Flac)
        .await
        .unwrap();
    (dir, state, user)
}

fn password_request(username: &str, password: &str) -> AuthVerifyRequest {
    AuthVerifyRequest::Password {
        username: username.into(),
        password: password.into(),
    }
}

#[tokio::test]
async fn 明文认证成功且错误口令和不存在账户失败() {
    let (_dir, state, user) = fixture().await;
    assert_eq!(
        state
            .auth
            .verify(&password_request(" alice ", PASSWORD), None)
            .await
            .unwrap(),
        user
    );
    for request in [
        password_request("alice", "wrong"),
        password_request("absent", PASSWORD),
        password_request("alice", ""),
    ] {
        assert!(matches!(
            state.auth.verify(&request, None).await,
            Err(AuthError::WrongCredentials)
        ));
    }
    let credentials = state.db.user_credentials("alice").await.unwrap().unwrap();
    assert_ne!(credentials.password_enc, PASSWORD);
    let serialized = serde_json::to_string(&user).unwrap();
    assert!(!serialized.contains(PASSWORD));
    assert!(!serialized.contains(&credentials.password_enc));
    assert!(!serialized.contains("password"));
}

#[tokio::test]
async fn subsonic_token校验_md5_口令加盐及错误编码() {
    let (_dir, state, user) = fixture().await;
    let token = hex::encode(Md5::digest(format!("{PASSWORD}salt")));
    let request = AuthVerifyRequest::SubsonicToken {
        username: "alice".into(),
        token: token.to_uppercase(),
        salt: "salt".into(),
    };
    assert_eq!(state.auth.verify(&request, None).await.unwrap(), user);
    for (token, salt) in [
        (token.as_str(), "wrong"),
        ("00", "salt"),
        ("z-not-hex", "salt"),
        ("00000000000000000000000000000000", "salt"),
    ] {
        assert!(matches!(
            state
                .auth
                .verify(
                    &AuthVerifyRequest::SubsonicToken {
                        username: "alice".into(),
                        token: token.into(),
                        salt: salt.into()
                    },
                    None
                )
                .await,
            Err(AuthError::WrongCredentials)
        ));
    }
}

#[tokio::test]
async fn sha256摘要校验成功且错误摘要和编码失败() {
    let (_dir, state, user) = fixture().await;
    let digest = hex::encode(Sha256::digest(PASSWORD));
    let request = AuthVerifyRequest::Sha256 {
        username: "alice".into(),
        digest: digest.to_uppercase(),
    };
    assert_eq!(state.auth.verify(&request, None).await.unwrap(), user);
    for digest in [
        "",
        "bad",
        "00",
        "0000000000000000000000000000000000000000000000000000000000000000",
    ] {
        assert!(matches!(
            state
                .auth
                .verify(
                    &AuthVerifyRequest::Sha256 {
                        username: "alice".into(),
                        digest: digest.into()
                    },
                    None
                )
                .await,
            Err(AuthError::WrongCredentials)
        ));
    }
}

#[tokio::test]
async fn api_key认证更新使用时间且只存摘要并处理撤销() {
    let (_dir, state, user) = fixture().await;
    let (key, plaintext) = state.auth.create_api_key(user.id, "手机", 0).await.unwrap();
    assert!(key.expires_at.is_none());
    let request = AuthVerifyRequest::ApiKey {
        api_key: plaintext.clone(),
    };
    assert_eq!(state.auth.verify(&request, None).await.unwrap(), user);
    let (keys, total) = state.db.api_keys_page(user.id, 50, 0).await.unwrap();
    assert_eq!(total, 1);
    let first_used = keys[0].last_used_at.unwrap();
    state.auth.verify(&request, None).await.unwrap();
    let (keys, _) = state.db.api_keys_page(user.id, 50, 0).await.unwrap();
    assert_eq!(keys[0].last_used_at, Some(first_used));
    let stored = state
        .db
        .main_read_tx(move |tx| {
            Ok(tx.query_row(
                "SELECT key_hash FROM api_keys WHERE id = ?1",
                [key.id],
                |row| row.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(stored, key_hash(&plaintext));
    let metadata = serde_json::to_string(&keys).unwrap();
    assert!(!metadata.contains(&plaintext));
    assert!(!metadata.contains(&stored));
    assert!(matches!(
        state
            .auth
            .verify(
                &AuthVerifyRequest::ApiKey {
                    api_key: "wrong".into()
                },
                None
            )
            .await,
        Err(AuthError::WrongCredentials)
    ));
    state.auth.delete_api_key(user.id, key.id).await.unwrap();
    assert!(matches!(
        state.auth.verify(&request, None).await,
        Err(AuthError::WrongCredentials)
    ));
}

#[tokio::test]
async fn api_key在到期毫秒失效且过期请求不更新使用时间() {
    let (_dir, state, user) = fixture().await;
    let at = now_ms();
    let key = state
        .db
        .create_api_key(user.id, key_hash("expired"), "过期".into(), Some(at))
        .await
        .unwrap();
    assert!(
        state
            .db
            .consume_api_key(key_hash("expired"), at)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        state
            .auth
            .verify(
                &AuthVerifyRequest::ApiKey {
                    api_key: "expired".into()
                },
                None
            )
            .await,
        Err(AuthError::WrongCredentials)
    ));
    let (keys, _) = state.db.api_keys_page(user.id, 50, 0).await.unwrap();
    assert_eq!(keys[0].id, key.id);
    assert!(keys[0].last_used_at.is_none());
}

#[test]
fn 限频成功不消耗预算且失败窗口不随重试续期() {
    let limiter = limit::Limiter::default();
    let now = Instant::now();
    for _ in 0..100 {
        limiter.begin("alice", None, now).unwrap().finish(true);
    }
    for _ in 0..20 {
        limiter.begin("alice", None, now).unwrap().finish(false);
    }
    assert_eq!(
        limiter
            .begin("alice", None, now + Duration::from_secs(10))
            .err(),
        Some(50_000)
    );
    assert_eq!(
        limiter
            .begin("alice", None, now + Duration::from_secs(59))
            .err(),
        Some(1_000)
    );
    limiter
        .begin("alice", None, now + Duration::from_secs(60))
        .unwrap()
        .finish(true);
}

#[test]
fn 限频并发预占和取消不能绕过账户额度() {
    let limiter = limit::Limiter::default();
    let now = Instant::now();
    let permits: Vec<_> = (0..20)
        .map(|_| limiter.begin("alice", None, now).unwrap())
        .collect();
    assert!(limiter.begin("alice", None, now).is_err());
    for permit in permits {
        permit.finish(true);
    }
    for _ in 0..20 {
        drop(limiter.begin("alice", None, now).unwrap());
    }
    assert!(limiter.begin("alice", None, now).is_err());
}

#[test]
fn 限频地址预算独立于账户且无地址不占_ip额度() {
    let limiter = limit::Limiter::default();
    let now = Instant::now();
    let ip = "192.0.2.1".parse().unwrap();
    for index in 0..60 {
        limiter
            .begin(&format!("user-{index}"), Some(ip), now)
            .unwrap()
            .finish(false);
    }
    assert_eq!(
        limiter.begin("different", Some(ip), now).err(),
        Some(60_000)
    );
    limiter.begin("different", None, now).unwrap().finish(true);
    limiter
        .begin("different", Some("192.0.2.2".parse().unwrap()), now)
        .unwrap()
        .finish(true);
}

#[test]
fn 限频表容量有上限且过期后释放() {
    let limiter = limit::Limiter::default();
    let now = Instant::now();
    for index in 0..4096 {
        limiter
            .begin(&format!("user-{index}"), None, now)
            .unwrap()
            .finish(false);
    }
    assert_eq!(limiter.begin("overflow", None, now).err(), Some(60_000));
    limiter
        .begin("overflow", None, now + Duration::from_secs(60))
        .unwrap()
        .finish(true);
}

#[tokio::test]
async fn 各种口令方式与_web共用同一个账户失败窗口() {
    let (_dir, state, user) = fixture().await;
    for _ in 0..20 {
        assert!(matches!(
            state
                .auth
                .verify(&password_request(" alice ", "wrong"), None)
                .await,
            Err(AuthError::WrongCredentials)
        ));
    }
    let request = AuthVerifyRequest::Sha256 {
        username: "alice".into(),
        digest: hex::encode(Sha256::digest(PASSWORD)),
    };
    assert!(matches!(
        state.auth.verify(&request, None).await,
        Err(AuthError::RateLimited(_))
    ));
    assert!(matches!(
        state
            .auth
            .change_password(&user, PASSWORD, "new-password", None)
            .await,
        Err(AuthError::RateLimited(_))
    ));
}

#[tokio::test]
async fn 最后一个管理员不能删除或降级且并发降级保持不变量() {
    let (_dir, state, _) = fixture().await;
    assert!(matches!(
        state.auth.delete_user(1).await,
        Err(AuthError::User(UserError::LastAdministrator))
    ));
    assert!(matches!(
        state
            .auth
            .update_user(
                1,
                UserPatch {
                    is_admin: Some(false),
                    ..Default::default()
                }
            )
            .await,
        Err(AuthError::User(UserError::LastAdministrator))
    ));
    let second = state
        .auth
        .create_user("second".into(), PASSWORD.into(), true, Quality::K320)
        .await
        .unwrap();
    let (first, second_result) = tokio::join!(
        state.auth.update_user(
            1,
            UserPatch {
                is_admin: Some(false),
                ..Default::default()
            }
        ),
        state.auth.update_user(
            second.id,
            UserPatch {
                is_admin: Some(false),
                ..Default::default()
            }
        ),
    );
    assert_ne!(first.is_ok(), second_result.is_ok());
    assert_eq!(
        state
            .db
            .list_users()
            .await
            .unwrap()
            .iter()
            .filter(|user| user.is_admin)
            .count(),
        1
    );
}

#[tokio::test]
async fn 并发删除管理员不能删光且用户删除级联清理密钥() {
    let (_dir, state, user) = fixture().await;
    let second = state
        .auth
        .create_user("second".into(), PASSWORD.into(), true, Quality::K320)
        .await
        .unwrap();
    let (first, second_result) =
        tokio::join!(state.auth.delete_user(1), state.auth.delete_user(second.id));
    assert_ne!(first.is_ok(), second_result.is_ok());
    let (_, key) = state.auth.create_api_key(user.id, "手机", 0).await.unwrap();
    state.auth.delete_user(user.id).await.unwrap();
    assert!(matches!(
        state
            .auth
            .verify(&AuthVerifyRequest::ApiKey { api_key: key }, None)
            .await,
        Err(AuthError::WrongCredentials)
    ));
}

#[tokio::test]
async fn 重置或修改口令都会更换版本并使全部旧会话失效() {
    let (_dir, state, user) = fixture().await;
    let first = state.auth.start_session(&user);
    let second = state.auth.start_session(&user);
    state.auth.reset_password(user.id, PASSWORD).await.unwrap();
    let changed = state.auth.user(user.id).await.unwrap();
    assert_ne!(changed.credential_version, user.credential_version);
    assert!(state.auth.session_user(&first).await.unwrap().is_none());
    assert!(state.auth.session_user(&second).await.unwrap().is_none());
    let current = state.auth.start_session(&changed);
    state
        .auth
        .change_password(&changed, PASSWORD, "new-password", None)
        .await
        .unwrap();
    assert!(state.auth.session_user(&current).await.unwrap().is_none());
    assert!(matches!(
        state
            .auth
            .verify(&password_request("alice", PASSWORD), None)
            .await,
        Err(AuthError::WrongCredentials)
    ));
    assert!(
        state
            .auth
            .verify(&password_request("alice", "new-password"), None)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn 会话逐请求复核版本并不能覆盖并发重置的新口令() {
    let (_dir, state, user) = fixture().await;
    let token = state.auth.start_session(&user);
    state
        .db
        .replace_user_password(
            user.id,
            None,
            state.secret_box.encrypt("reset-password").unwrap(),
        )
        .await
        .unwrap();
    assert!(state.auth.session_user(&token).await.unwrap().is_none());
    assert!(matches!(
        state
            .db
            .replace_user_password(
                user.id,
                Some(user.credential_version),
                state.secret_box.encrypt("stale-password").unwrap()
            )
            .await,
        Err(UserError::PasswordChanged)
    ));
    assert!(
        state
            .auth
            .verify(&password_request("alice", "reset-password"), None)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn 会话登出与用户资料变更即时生效且删除用户使会话失效() {
    let (_dir, state, user) = fixture().await;
    let token = state.auth.start_session(&user);
    state
        .auth
        .update_user(
            user.id,
            UserPatch {
                name: Some("renamed".into()),
                quality: Some(Quality::Atmos),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let current = state.auth.session_user(&token).await.unwrap().unwrap();
    assert_eq!(current.name, "renamed");
    assert_eq!(current.quality, Quality::Atmos);
    state.auth.end_session(&token);
    assert!(state.auth.session_user(&token).await.unwrap().is_none());
    let token = state.auth.start_session(&current);
    state.auth.delete_user(user.id).await.unwrap();
    assert!(state.auth.session_user(&token).await.unwrap().is_none());
}

#[tokio::test]
async fn 会话七天到期且每用户只保留最近十个() {
    let (_dir, _state, user) = fixture().await;
    let sessions = session::Sessions::default();
    let now = Instant::now();
    let first = sessions.start(&user, now);
    assert!(
        sessions
            .get(&first, now + Duration::from_secs(SESSION_SECONDS - 1))
            .is_some()
    );
    assert!(
        sessions
            .get(&first, now + Duration::from_secs(SESSION_SECONDS))
            .is_none()
    );
    let first = sessions.start(&user, now);
    for index in 1..11 {
        sessions.start(&user, now + Duration::from_secs(index));
    }
    assert!(
        sessions
            .get(&first, now + Duration::from_secs(11))
            .is_none()
    );
    assert!(sessions.get("not-a-session", now).is_none());
}

#[tokio::test]
async fn 用户管理采用_unicode口令规则和唯一账户名且_api_key归所有者() {
    let (_dir, state, user) = fixture().await;
    for password in ["", "        ", "short", &"a".repeat(129)] {
        assert!(validate_password(password).is_err());
    }
    assert!(validate_password("一二三四五六七八").is_ok());
    assert!(validate_name("\n").is_err());
    assert!(validate_name("a\nb").is_err());
    assert!(matches!(
        state
            .auth
            .create_user(" alice ".into(), PASSWORD.into(), false, Quality::K320)
            .await,
        Err(AuthError::User(UserError::DuplicateName))
    ));
    let (key, _) = state.auth.create_api_key(user.id, "手机", 1).await.unwrap();
    assert!(key.expires_at.unwrap() > now_ms());
    assert!(state.auth.delete_api_key(1, key.id).await.is_err());
    assert!(
        state
            .auth
            .create_api_key(user.id, "超期", 3651)
            .await
            .is_err()
    );
    assert!(
        state
            .auth
            .create_api_key(user.id, &"字".repeat(101), 0)
            .await
            .is_err()
    );
    state.auth.delete_api_key(user.id, key.id).await.unwrap();
}

#[tokio::test]
async fn 删除用户与密钥后不复用标识以隔离旧请求() {
    let (_dir, state, user) = fixture().await;
    let (first, _) = state
        .auth
        .create_api_key(user.id, "旧密钥", 0)
        .await
        .unwrap();
    state.auth.delete_api_key(user.id, first.id).await.unwrap();
    let (second, _) = state
        .auth
        .create_api_key(user.id, "新密钥", 0)
        .await
        .unwrap();
    assert!(second.id > first.id);
    state.auth.delete_user(user.id).await.unwrap();
    let recreated = state
        .auth
        .create_user("alice".into(), PASSWORD.into(), false, Quality::K320)
        .await
        .unwrap();
    assert!(recreated.id > user.id);
    assert!(
        state
            .auth
            .create_api_key(user.id, "旧请求", 0)
            .await
            .is_err()
    );
}
