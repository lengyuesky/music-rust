//! 下载/上传均流式写临时文件；哈希不匹配和中断由 RAII 立即清理。

use std::time::Duration;

use axum::body::Body;
use futures_util::StreamExt;
use http_body::Body as _;
use lxsc_proto::PACKAGE_UNPACKED_MAX_BYTES;
use reqwest::{Method, Request, header};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::{fs::File, io::AsyncWriteExt, time::timeout};

use super::{PACKAGE_TIMEOUT, PluginStore, StoreError, StoreResult, UPLOAD_MAX_BYTES, index};
use crate::outbound::{OutboundError, RequestOptions};

impl PluginStore {
    pub(super) async fn download(
        &self,
        url: &str,
        expected: Option<(&str, u64)>,
        mirror_prefix: Option<&str>,
    ) -> StoreResult<NamedTempFile> {
        let url = index::apply_mirror(index::url(url)?, mirror_prefix)?;
        if expected.is_some_and(|(_, size)| size == 0 || size > PACKAGE_UNPACKED_MAX_BYTES) {
            return Err(StoreError::Limit("索引声明的插件包大小无效或超过 256 MiB"));
        }
        let temporary = tempfile::Builder::new()
            .prefix("download-")
            .tempfile_in(&self.0.staging_dir)?;
        let mut file = File::from_std(temporary.reopen()?);
        let mut request = Request::new(Method::GET, url);
        request.headers_mut().insert(
            header::ACCEPT_ENCODING,
            header::HeaderValue::from_static("identity"),
        );
        let download = async {
            let mut response = self
                .0
                .outbound
                .execute(
                    request,
                    RequestOptions {
                        max_body_bytes: Some(PACKAGE_UNPACKED_MAX_BYTES),
                        total_timeout: Some(PACKAGE_TIMEOUT),
                        ..Default::default()
                    },
                )
                .await?;
            if !response.status.is_success() {
                return Err(StoreError::Upstream("插件包下载返回非成功状态"));
            }
            let mut hash = Sha256::new();
            let mut bytes = 0_u64;
            while let Some(chunk) = response
                .body
                .next_chunk()
                .await
                .map_err(OutboundError::from)?
            {
                bytes = bytes
                    .checked_add(chunk.len() as u64)
                    .ok_or(StoreError::Limit("插件包下载大小超出上限"))?;
                if bytes > PACKAGE_UNPACKED_MAX_BYTES {
                    return Err(StoreError::Limit("插件包下载大小超出 256 MiB"));
                }
                hash.update(&chunk);
                file.write_all(&chunk).await?;
            }
            file.flush().await?;
            if let Some((expected_hash, expected_size)) = expected {
                // 只接受索引声明的准确内容，不能用可选/空哈希降级为 URL 安装。
                let digest = hex::encode(hash.finalize());
                if expected_hash.len() != 64 || !digest.eq_ignore_ascii_case(expected_hash) {
                    return Err(StoreError::Invalid(
                        "插件包 SHA-256 与索引声明不一致".into(),
                    ));
                }
                if bytes != expected_size {
                    return Err(StoreError::Invalid("插件包大小与索引声明不一致".into()));
                }
            }
            Ok(())
        };
        tokio::select! {
            biased;
            () = self.0.stop.cancelled() => return Err(StoreError::Closed),
            result = timeout(PACKAGE_TIMEOUT, download) => result.map_err(|_| StoreError::Timeout)??,
        }
        drop(file);
        Ok(temporary)
    }

    pub(super) async fn receive_upload(&self, body: Body) -> StoreResult<NamedTempFile> {
        if body.size_hint().lower() > UPLOAD_MAX_BYTES as u64 {
            return Err(StoreError::UploadLimit);
        }
        let temporary = tempfile::Builder::new()
            .prefix("download-")
            .tempfile_in(&self.0.staging_dir)?;
        let mut file = File::from_std(temporary.reopen()?);
        let upload = async {
            let mut stream = body.into_data_stream();
            let mut bytes = 0_usize;
            while let Some(chunk) = timeout(Duration::from_secs(30), stream.next())
                .await
                .map_err(|_| StoreError::Timeout)?
            {
                let chunk =
                    chunk.map_err(|_| StoreError::Invalid("上传流中断或格式无效".into()))?;
                bytes = bytes
                    .checked_add(chunk.len())
                    .ok_or(StoreError::UploadLimit)?;
                if bytes > UPLOAD_MAX_BYTES {
                    return Err(StoreError::UploadLimit);
                }
                file.write_all(&chunk).await?;
            }
            file.flush().await?;
            Ok::<_, StoreError>(())
        };
        tokio::select! {
            biased;
            () = self.0.stop.cancelled() => return Err(StoreError::Closed),
            result = timeout(PACKAGE_TIMEOUT, upload) => result.map_err(|_| StoreError::Timeout)??,
        }
        drop(file);
        Ok(temporary)
    }
}
