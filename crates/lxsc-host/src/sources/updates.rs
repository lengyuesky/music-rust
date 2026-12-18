//! URL 主体导入与每日自动更新：北京时间 03:00，最多三次，失败后 5/30 分钟重试。

use std::time::Duration;

use lxsc_outbound::Error as NetworkError;
use lxsc_proto::{ErrorCode, InstanceMode, InstanceSpec};
use reqwest::{Method, Request, Url, header};
use tokio::time::{Instant, timeout_at};

use crate::{
    db::{SourceInstance, SourceView, now_ms},
    outbound::{OutboundError, RequestOptions},
    plugins::supervisor::PluginState,
};

use super::{NameUpdate, SourceError, Sources};

const DAY: i64 = 86_400_000;
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(60);
const CHECK_LIMIT: Duration = Duration::from_secs(90);
// 留出 15 秒装载、8 秒清理/卸载与提交余量，不能用外层取消切断保存和指针发布。
const COMMIT_RESERVE: Duration = Duration::from_secs(24);
const RETRIES: [i64; 2] = [300_000, 1_800_000];

pub(super) fn plan_slot(now: i64) -> i64 {
    (now + 5 * 3_600_000).div_euclid(DAY) * DAY - 5 * 3_600_000
}
pub(super) fn due(r: &SourceInstance, now: i64) -> bool {
    r.enabled
        && r.auto_update
        && r.url.is_some()
        && (r.update_slot != plan_slot(now)
            || (matches!(r.update_result.as_deref(), Some("failed" | "checking"))
                && r.update_attempts < 3
                && r.retry_at.is_some_and(|at| at <= now)))
}
pub(super) fn next_check(r: &SourceInstance, now: i64) -> Option<i64> {
    if !r.enabled || !r.auto_update || r.url.is_none() {
        return None;
    }
    if due(r, now) {
        return Some(now);
    }
    let next = plan_slot(now) + DAY;
    Some(
        r.retry_at
            .filter(|at| {
                matches!(r.update_result.as_deref(), Some("failed" | "checking"))
                    && r.update_attempts < 3
                    && *at > now
                    && *at < next
            })
            .unwrap_or(next),
    )
}

pub(super) fn address(raw: Option<&str>) -> Result<Option<String>, SourceError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let parsed = Url::parse(raw)
        .map_err(|_| SourceError::bad_request("来源 URL 必须是完整 HTTP(S) 地址"))?;
    if raw.len() > 4096
        || !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(SourceError::bad_request(
            "来源 URL 必须是无凭据、无片段的完整 HTTP(S) 地址",
        ));
    }
    Ok(Some(raw.into()))
}
pub(super) fn validate_import(
    spec: &InstanceSpec,
    url: Option<&str>,
    auto: bool,
) -> Result<(), SourceError> {
    if url.is_some() && !spec.payload.as_ref().is_some_and(|p| p.url_import) {
        return Err(SourceError::bad_request("插件清单不允许 URL 导入"));
    }
    if auto && url.is_none() {
        return Err(SourceError::bad_request("自动更新需要来源 URL"));
    }
    Ok(())
}

pub(super) fn download_error(error: OutboundError, url: &Url) -> SourceError {
    let OutboundError::Network(error) = error;
    let (code, message, kind) = match error {
        NetworkError::PrivateAddress => (
            ErrorCode::BadRequest,
            "来源 URL 解析到了内网或保留地址；如在代理 Fake-IP 环境下使用，请在系统设置中开启“允许私网目标”",
            "private_address",
        ),
        NetworkError::InvalidRequest(_) => (
            ErrorCode::BadRequest,
            "来源 URL 或请求参数不合法",
            "invalid_request",
        ),
        NetworkError::Timeout(_) => (ErrorCode::Timeout, "来源 URL 下载超时", "timeout"),
        NetworkError::BodyTooLarge(_) => (
            ErrorCode::LimitExceeded,
            "来源主体超过插件允许的大小上限",
            "body_too_large",
        ),
        NetworkError::Dns(_) | NetworkError::NoAddress => {
            (ErrorCode::Upstream, "来源 URL 域名解析失败", "dns")
        }
        NetworkError::Proxy(_) => (ErrorCode::Upstream, "通过代理下载来源 URL 失败", "proxy"),
        NetworkError::Redirect(_) => (
            ErrorCode::Upstream,
            "来源 URL 重定向失败或超过跳转限制",
            "redirect",
        ),
        _ => (ErrorCode::Upstream, "来源 URL 下载失败", "network"),
    };
    // 网络错误可能含 URL 或密钥，只记录解析后的主机名与固定安全说明。
    tracing::warn!(
        host = url.host_str().unwrap_or_default(),
        kind,
        reason = message,
        "来源 URL 安全下载失败"
    );
    SourceError::new(code, message)
}

struct CheckGuard {
    service: Sources,
    id: String,
}
impl Drop for CheckGuard {
    fn drop(&mut self) {
        self.service.0.checks.lock().unwrap().remove(&self.id);
    }
}

impl Sources {
    pub(super) async fn download_payload(
        &self,
        address: &str,
        spec: &InstanceSpec,
    ) -> Result<Vec<u8>, SourceError> {
        let payload = spec
            .payload
            .as_ref()
            .filter(|p| p.url_import)
            .ok_or_else(|| SourceError::bad_request("插件清单不允许 URL 导入"))?;
        let url = Url::parse(address).map_err(|_| {
            tracing::warn!(kind = "invalid_request", "来源 URL 无效");
            SourceError::bad_request("来源 URL 无效")
        })?;
        let mut request = Request::new(Method::GET, url.clone());
        request
            .headers_mut()
            .insert(header::USER_AGENT, header::HeaderValue::from_static("lxsc"));
        let response = self
            .0
            .outbound
            .execute(
                request,
                RequestOptions {
                    max_body_bytes: Some(payload.max_bytes as u64),
                    total_timeout: Some(DOWNLOAD_LIMIT),
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|error| download_error(error, &url))?;
        if !response.status.is_success() {
            tracing::warn!(
                host = url.host_str().unwrap_or_default(),
                status = response.status.as_u16(),
                kind = "http_status",
                "来源 URL 返回了失败状态"
            );
            return Err(SourceError::new(
                ErrorCode::Upstream,
                "来源 URL 返回了失败状态",
            ));
        }
        let bytes = response
            .body
            .collect()
            .await
            .map_err(OutboundError::from)
            .map_err(|error| download_error(error, &url))?;
        if bytes.is_empty() {
            tracing::warn!(
                host = url.host_str().unwrap_or_default(),
                kind = "empty_body",
                "来源主体为空"
            );
            return Err(SourceError::bad_request("来源主体为空"));
        }
        Ok(bytes.to_vec())
    }

    pub(super) fn run_updates(&self) {
        if self.0.stop.is_cancelled() {
            return;
        }
        let now = now_ms();
        let ids: Vec<_> = self
            .0
            .records
            .read()
            .unwrap()
            .values()
            .filter(|r| {
                due(r, now)
                    && self
                        .0
                        .backend
                        .plugin(&r.plugin_id)
                        .is_some_and(|p| p.enabled && p.state == PluginState::Ready)
            })
            .map(|r| r.id.clone())
            .collect();
        for id in ids {
            let Ok(slot) = self.0.updates.clone().try_acquire_owned() else {
                break;
            };
            if !self.0.checks.lock().unwrap().insert(id.clone()) {
                continue;
            }
            let service = self.clone();
            self.0.tasks.spawn(async move {
                let _slot = slot;
                let _check = CheckGuard {
                    service: service.clone(),
                    id: id.clone(),
                };
                if let Err(error) = service.check_inner(&id, true).await {
                    tracing::warn!(instance_id=id,code=%error.0.code,"音源自动更新未完成");
                }
            });
        }
    }

    pub(crate) async fn check_update(&self, id: &str) -> Result<SourceView, SourceError> {
        let slot = self
            .0
            .updates
            .clone()
            .try_acquire_owned()
            .map_err(|_| SourceError::busy())?;
        if !self.0.checks.lock().unwrap().insert(id.into()) {
            return Err(SourceError::conflict());
        }
        let service = self.clone();
        let id = id.to_owned();
        self.0
            .tasks
            .spawn(async move {
                let _slot = slot;
                let _check = CheckGuard {
                    service: service.clone(),
                    id: id.clone(),
                };
                service.check_inner(&id, false).await
            })
            .await
            .map_err(|_| SourceError::new(ErrorCode::Internal, "音源检查任务异常结束"))?
    }

    async fn check_inner(&self, id: &str, scheduled: bool) -> Result<SourceView, SourceError> {
        let deadline = Instant::now() + CHECK_LIMIT;
        let original = {
            let gate = self.operation(id);
            let _gate = timeout_at(deadline, gate.lock())
                .await
                .map_err(|_| SourceError::new(ErrorCode::Timeout, "音源检查排队超时"))?;
            let mut record = self.record(id)?;
            let now = now_ms();
            if scheduled && !due(&record, now) {
                return self.redact(&record);
            }
            let plugin = self.plugin(&record.plugin_id)?;
            let spec = &plugin.manifest.source.as_ref().unwrap().instance;
            let address = record
                .url
                .as_deref()
                .ok_or_else(|| SourceError::bad_request("实例没有来源 URL"))?;
            validate_import(spec, Some(address), record.auto_update)?;
            let expected = record.updated_at;
            let slot = plan_slot(now);
            record.update_attempts = if scheduled && record.update_slot == slot {
                record.update_attempts.saturating_add(1).clamp(1, 3)
            } else {
                1
            };
            record.update_slot = slot;
            record.last_checked_at = Some(now);
            record.update_result = Some("checking".into());
            record.update_error = None;
            record.retry_at = if record.enabled && record.auto_update && record.update_attempts < 3
            {
                Some(
                    now.saturating_add(CHECK_LIMIT.as_millis() as i64)
                        .saturating_add(RETRIES[(record.update_attempts - 1) as usize]),
                )
            } else {
                None
            };
            record.updated_at = now.max(expected.saturating_add(1));
            // 下载前持久预占尝试；进程中途退出也不能绕过同日三次预算。
            self.save_record(
                record.clone(),
                Some(expected),
                plugin.manifest.source.as_ref().unwrap().instances == InstanceMode::Single,
            )
            .await?;
            record
        };
        let plugin = self.plugin(&original.plugin_id)?;
        let spec = &plugin.manifest.source.as_ref().unwrap().instance;
        let download = tokio::select! {
            biased;
            () = self.0.stop.cancelled() => Err(SourceError::unavailable()),
            value = timeout_at(deadline - COMMIT_RESERVE, self.download_payload(original.url.as_deref().unwrap(), spec)) => value.map_err(|_| SourceError::new(ErrorCode::Timeout, "来源下载超过检查预算")).and_then(|value|value),
        };
        // 网络请求期间不锁实例；管理员编辑/删除后，这个检查不得覆盖新配置。
        let gate = self.operation(id);
        let _gate = timeout_at(deadline, gate.lock())
            .await
            .map_err(|_| SourceError::new(ErrorCode::Timeout, "音源检查提交超时"))?;
        let current = self
            .0
            .db
            .source_instance(id)
            .await
            .map_err(SourceError::database)?
            .ok_or_else(|| SourceError::new(ErrorCode::NotFound, "音源实例不存在"))?;
        if current.updated_at != original.updated_at {
            return Err(SourceError::conflict());
        }
        let now = now_ms();
        let attempts = original.update_attempts;
        let mut record = original.clone();
        record.last_checked_at = Some(now);
        record.retry_at = None;
        record.update_error = None;
        record.updated_at = now.max(original.updated_at.saturating_add(1));
        let mut problem = None;
        match download {
            Ok(payload) if original.payload.as_ref() == Some(&payload) => {
                record.update_result = Some("unchanged".into())
            }
            Ok(_) if Instant::now() + COMMIT_RESERVE > deadline => {
                problem = Some("新主体验证超过检查预算，旧内容已保留")
            }
            Ok(payload) => {
                record.payload = Some(payload);
                record.fingerprint = self.fingerprint(&record, &plugin)?;
                record.update_result = Some("updated".into());
                let name_update = NameUpdate::for_reload(&record, &plugin);
                match self
                    .commit(
                        record.clone(),
                        Some(original.updated_at),
                        &plugin,
                        false,
                        name_update,
                    )
                    .await
                {
                    Ok(value) => return self.redact(&value),
                    Err(error) if error.0.code == ErrorCode::Conflict => return Err(error),
                    Err(_) => problem = Some("新主体装载或验证失败，旧内容已保留"),
                }
            }
            Err(_) => problem = Some("来源主体下载失败，旧内容已保留"),
        }
        if let Some(problem) = problem {
            record.payload = original.payload;
            record.fingerprint = original.fingerprint;
            record.meta = original.meta;
            record.capabilities = original.capabilities;
            record.update_result = Some("failed".into());
            record.update_error = Some(problem.into());
            if record.enabled && record.auto_update && attempts < 3 {
                record.retry_at = Some(now.saturating_add(RETRIES[(attempts - 1) as usize]));
            }
        }
        self.save_record(
            record.clone(),
            Some(original.updated_at),
            plugin.manifest.source.as_ref().unwrap().instances == InstanceMode::Single,
        )
        .await?;
        self.redact(&record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn 每日计划固定北京时间三点且来源地址拒绝凭据与片段() {
        let slot = plan_slot(0);
        assert_eq!(slot, -18_000_000);
        assert_eq!(plan_slot(68_400_000), 68_400_000);
        assert_eq!(plan_slot(68_399_999), -18_000_000);
        assert!(address(Some("http://user:secret@example.test/a")).is_err());
        assert!(address(Some("https://example.test/a#b")).is_err());
        assert_eq!(address(Some(" ")).unwrap(), None);
    }
}
