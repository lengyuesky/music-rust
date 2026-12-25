//! 前缀拉取与真实 FFmpeg 解码；HTTP 200、MIME 与签名字节不能单独构成可播放证据。

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use http::{HeaderMap, HeaderValue, StatusCode, header};
use reqwest::{Method, Request, Url};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
};

use super::range::{ContentRange, header_text, media_length};
use crate::{
    outbound::{OutboundClient, OutboundError, RequestOptions},
    sources::Candidate,
};

pub(crate) const AUDIO_SAMPLE_LIMIT: usize = 256 * 1024;
pub(crate) const PROBE_LIMIT: Duration = Duration::from_secs(3);
const FORMATS: &str = "mp3,flac,ogg,wav,aac,mov,ape,wv,aiff,au";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProbeError {
    DecoderUnavailable,
    InvalidAudio,
    IncompleteAudio,
    NonAudio,
    Timeout,
    Busy,
    Network,
    PrivateAddress,
    Status { status: u16, retry_ms: u64 },
}
impl ProbeError {
    pub(crate) fn category(&self) -> &'static str {
        match self {
            Self::DecoderUnavailable => "decoder_unavailable",
            Self::InvalidAudio => "invalid_audio",
            Self::IncompleteAudio => "incomplete_audio",
            Self::NonAudio => "non_audio",
            Self::Timeout => "timeout",
            Self::Busy => "busy",
            Self::Network => "upstream",
            Self::PrivateAddress => "private_address",
            Self::Status {
                status: 403 | 404 | 410,
                ..
            } => "expired",
            Self::Status { status: 429, .. } => "rate_limited",
            Self::Status { .. } => "upstream_status",
        }
    }
    /// 新取链的端到端失败归因不等同于是否能确认曲目不存在；超时/网络也须罚源。
    pub(crate) fn source_failure(&self) -> bool {
        !matches!(self, Self::DecoderUnavailable | Self::Busy)
    }
    pub(crate) fn definite(&self) -> bool {
        !matches!(
            self,
            Self::DecoderUnavailable
                | Self::Timeout
                | Self::Busy
                | Self::Network
                | Self::PrivateAddress
                | Self::Status {
                    status: 408 | 429 | 500..=599,
                    ..
                }
        )
    }
    pub(crate) fn expired(&self) -> bool {
        matches!(
            self,
            Self::Status {
                status: 403 | 404 | 410,
                ..
            }
        )
    }
    pub(crate) fn stops_lane(&self) -> bool {
        matches!(
            self,
            Self::Timeout | Self::Network | Self::PrivateAddress | Self::Status { status: 429, .. }
        )
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MediaInfo {
    pub content_type: String,
    pub length: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub accept_ranges: Option<String>,
    pub digest: String,
}

#[derive(Clone)]
pub(crate) struct AudioProbe {
    outbound: OutboundClient,
    decoders: Arc<Semaphore>,
    program: PathBuf,
}
impl AudioProbe {
    pub(crate) fn new(outbound: OutboundClient) -> Self {
        let concurrent = std::thread::available_parallelism().map_or(1, |n| n.get().clamp(1, 4));
        Self {
            outbound,
            decoders: Arc::new(Semaphore::new(concurrent)),
            program: PathBuf::from("ffmpeg"),
        }
    }
    #[cfg(test)]
    pub(crate) fn with_program(mut self, path: PathBuf) -> Self {
        self.program = path;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_slots(mut self, slots: usize) -> Self {
        self.decoders = Arc::new(Semaphore::new(slots));
        self
    }
    #[cfg(test)]
    pub(crate) fn decoder_slots(&self) -> Arc<Semaphore> {
        self.decoders.clone()
    }

    pub(crate) async fn inspect(
        &self,
        url: &str,
        candidate: &Candidate,
        track: &lxsc_proto::Track,
        quality: lxsc_proto::Quality,
        direct: bool,
    ) -> Result<MediaInfo, ProbeError> {
        let program = decoder_path(&self.program).ok_or(ProbeError::DecoderUnavailable)?;
        // 总预算覆盖排队；截止时仍在等本机槽位，不能归因成上游超时。
        let mut waiting_for_decoder = false;
        tokio::time::timeout(PROBE_LIMIT, async {
            let mut request = media_request(url, &track.platform, direct)?;
            request
                .headers_mut()
                .insert(header::RANGE, HeaderValue::from_static("bytes=0-262143"));
            // 上游可能忽略 Range 并报告整首歌长度；不能用总响应体上限提前拒绝它。
            // 按块只保存 256 KiB 前缀，到上限立即丢弃连接，内存与解码输入仍然严格有界。
            let response = self
                .outbound
                .execute(
                    request,
                    RequestOptions {
                        max_body_bytes: None,
                        total_timeout: Some(PROBE_LIMIT),
                        ..RequestOptions::default()
                    },
                )
                .await
                .map_err(network_error)?;
            let status = response.status;
            let headers = response.headers;
            if !matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT) {
                return Err(ProbeError::Status {
                    status: status.as_u16(),
                    retry_ms: retry_after(&headers),
                });
            }
            check_content(&headers)?;
            if status == StatusCode::PARTIAL_CONTENT
                && header_text(&headers, header::CONTENT_RANGE.as_str())
                    .and_then(ContentRange::parse)
                    .is_none_or(|r| r.start != 0)
            {
                return Err(ProbeError::InvalidAudio);
            }
            let length = media_length(status, &headers);
            let mut body = response.body;
            let mut sample = Vec::with_capacity(AUDIO_SAMPLE_LIMIT);
            while sample.len() < AUDIO_SAMPLE_LIMIT {
                match body.next_chunk().await.map_err(network_error_inner)? {
                    Some(bytes) => sample.extend_from_slice(
                        &bytes[..bytes.len().min(AUDIO_SAMPLE_LIMIT - sample.len())],
                    ),
                    None => break,
                }
            }
            drop(body);
            if sample.is_empty() {
                return Err(ProbeError::InvalidAudio);
            }
            let facts = self
                .decode(&program, &sample, &mut waiting_for_decoder)
                .await?;
            facts.complete(length, track.duration_ms)?;
            let mut hash = Sha256::new();
            for field in [
                candidate.id.as_str(),
                candidate.fingerprint.as_str(),
                quality.as_str(),
                url,
            ] {
                hash.update((field.len() as u64).to_be_bytes());
                hash.update(field.as_bytes());
            }
            Ok(MediaInfo {
                content_type: facts
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .into(),
                length,
                etag: header_text(&headers, header::ETAG.as_str()).map(str::to_owned),
                last_modified: header_text(&headers, header::LAST_MODIFIED.as_str())
                    .map(str::to_owned),
                accept_ranges: header_text(&headers, header::ACCEPT_RANGES.as_str())
                    .map(str::to_owned)
                    .or_else(|| (status == StatusCode::PARTIAL_CONTENT).then(|| "bytes".into())),
                digest: hex::encode(hash.finalize()),
            })
        })
        .await
        .map_err(|_| {
            if waiting_for_decoder {
                ProbeError::Busy
            } else {
                ProbeError::Timeout
            }
        })?
    }

    async fn decode(
        &self,
        program: &Path,
        sample: &[u8],
        waiting: &mut bool,
    ) -> Result<AudioFacts, ProbeError> {
        *waiting = true;
        let _slot = self
            .decoders
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ProbeError::Busy)?;
        *waiting = false;
        let mut command = Command::new(program);
        command
            .args([
                "-hide_banner",
                "-loglevel",
                "info",
                "-nostdin",
                "-max_alloc",
                "16777216",
                "-threads",
                "1",
                "-filter_threads",
                "1",
                "-protocol_whitelist",
                "pipe",
                "-format_whitelist",
                FORMATS,
                "-probesize",
                "262144",
                "-analyzeduration",
                "1000000",
                "-err_detect",
                "explode",
                "-xerror",
                "-i",
                "pipe:0",
                "-map",
                "0:a:0",
                "-t",
                "0.05",
                "-ac",
                "1",
                "-ar",
                "8000",
                "-f",
                "s16le",
                "pipe:1",
            ])
            .env_clear()
            .env("LC_ALL", "C")
            .env("AV_LOG_FORCE_NOCOLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|_| ProbeError::DecoderUnavailable)?;
        let mut stdin = child.stdin.take().ok_or(ProbeError::DecoderUnavailable)?;
        let stdout = child.stdout.take().ok_or(ProbeError::DecoderUnavailable)?;
        let stderr = child.stderr.take().ok_or(ProbeError::DecoderUnavailable)?;
        let write = async {
            let result = stdin.write_all(sample).await;
            drop(stdin);
            result
        };
        // 管道读到结束但只保留有界数据；诊断超过上限也不会堵住子进程。
        let (_, output, diagnostics, status) = tokio::join!(
            write,
            read_bounded(stdout, 4096),
            read_bounded(stderr, 8192),
            child.wait()
        );
        let status = status.map_err(|_| ProbeError::DecoderUnavailable)?;
        let (output, _) = output.map_err(|_| ProbeError::InvalidAudio)?;
        let (_, diagnostics) = diagnostics.map_err(|_| ProbeError::InvalidAudio)?;
        if !status.success() || output < 512 {
            return Err(ProbeError::InvalidAudio);
        }
        Ok(AudioFacts {
            diagnostics: String::from_utf8_lossy(&diagnostics).into_owned(),
        })
    }
}

async fn read_bounded(
    mut reader: impl AsyncRead + Unpin,
    limit: usize,
) -> std::io::Result<(usize, Vec<u8>)> {
    let mut stored = Vec::new();
    let mut count = 0;
    let mut buffer = [0; 4096];
    loop {
        let n = reader.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        count = (count + n).min(limit);
        stored.extend_from_slice(&buffer[..n.min(limit - stored.len())]);
    }
    Ok((count, stored))
}

fn decoder_path(program: &Path) -> Option<PathBuf> {
    fn executable(path: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    if program.components().count() > 1 || program.is_absolute() {
        return executable(program).then(|| program.to_owned());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|path| executable(path))
}

pub(crate) fn media_request(
    url: &str,
    platform: &str,
    direct: bool,
) -> Result<Request, ProbeError> {
    let url = Url::parse(url).map_err(|_| ProbeError::InvalidAudio)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ProbeError::InvalidAudio);
    }
    let mut request = Request::new(Method::GET, url);
    request.headers_mut().insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    request.headers_mut().insert(header::USER_AGENT,HeaderValue::from_static("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36"));
    let referer = match platform {
        "wy" => Some("https://music.163.com/"),
        "tx" => Some("https://y.qq.com/"),
        "kw" => Some("https://www.kuwo.cn/"),
        "kg" => Some("https://www.kugou.com/"),
        "mg" => Some("https://music.migu.cn/"),
        _ => None,
    };
    if !direct && let Some(referer) = referer {
        request
            .headers_mut()
            .insert(header::REFERER, HeaderValue::from_static(referer));
    }
    Ok(request)
}

pub(crate) fn check_content(headers: &HeaderMap) -> Result<(), ProbeError> {
    let mime = header_text(headers, header::CONTENT_TYPE.as_str())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime.starts_with("text/")
        || mime.starts_with("image/")
        || ["application/json", "application/xml"].contains(&mime.as_str())
        || mime.ends_with("+json")
        || mime.ends_with("+xml")
    {
        return Err(ProbeError::NonAudio);
    }
    if header_text(headers, header::CONTENT_ENCODING.as_str())
        .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
    {
        return Err(ProbeError::InvalidAudio);
    }
    Ok(())
}

pub(crate) fn retry_after(headers: &HeaderMap) -> u64 {
    let value = header_text(headers, header::RETRY_AFTER.as_str()).unwrap_or("");
    if let Ok(seconds) = value.parse::<u64>() {
        return seconds.saturating_mul(1000).clamp(1000, 300_000);
    }
    httpdate::parse_http_date(value)
        .ok()
        .and_then(|date| date.duration_since(std::time::SystemTime::now()).ok())
        .map_or(5000, |d| d.as_millis().clamp(1000, 300_000) as u64)
}
fn network_error(error: OutboundError) -> ProbeError {
    match error {
        OutboundError::Network(error) => network_error_inner(error),
    }
}
fn network_error_inner(error: lxsc_outbound::Error) -> ProbeError {
    match error {
        lxsc_outbound::Error::Timeout(_) => ProbeError::Timeout,
        lxsc_outbound::Error::PrivateAddress => ProbeError::PrivateAddress,
        _ => ProbeError::Network,
    }
}

struct AudioFacts {
    diagnostics: String,
}
impl AudioFacts {
    fn content_type(&self) -> Option<&'static str> {
        self.diagnostics
            .lines()
            .filter_map(|line| line.strip_prefix("Input #0, ")?.split(',').next())
            .find_map(|format| match format {
                "mp3" => Some("audio/mpeg"),
                "flac" => Some("audio/flac"),
                "ogg" => Some("audio/ogg"),
                "wav" => Some("audio/wav"),
                "aac" => Some("audio/aac"),
                "mov" => Some("audio/mp4"),
                "ape" => Some("audio/ape"),
                "wv" => Some("audio/wavpack"),
                "aiff" => Some("audio/aiff"),
                "au" => Some("audio/basic"),
                _ => None,
            })
    }
    fn complete(&self, total: Option<u64>, expected_ms: u64) -> Result<(), ProbeError> {
        let mut duration = 0.0;
        let mut kbps = 0.0;
        for line in self.diagnostics.lines().map(str::trim) {
            if let Some(value) = line.strip_prefix("Duration: ") {
                let clock = value.split(',').next().unwrap_or("");
                let parts: Vec<_> = clock.split(':').collect();
                if parts.len() == 3 {
                    duration = parts[0].parse::<f64>().unwrap_or(0.0) * 3600.0
                        + parts[1].parse::<f64>().unwrap_or(0.0) * 60.0
                        + parts[2].parse::<f64>().unwrap_or(0.0);
                }
                kbps = bitrate(value).unwrap_or(kbps);
            }
            if line.starts_with("Stream #0") && line.contains("Audio:") {
                kbps = bitrate(line).unwrap_or(kbps);
            }
        }
        if !duration.is_finite() || !kbps.is_finite() {
            return Err(ProbeError::InvalidAudio);
        }
        if duration > 0.0
            && total.is_some_and(|total| total as f64 * 8.0 / 1000.0 < duration.floor() * 40.0)
        {
            return Err(ProbeError::IncompleteAudio);
        }
        if duration == 0.0
            && kbps > 0.0
            && let Some(total) = total
        {
            duration = total as f64 * 8.0 / kbps / 1000.0;
        }
        let expected = expected_ms as f64 / 1000.0;
        if expected > 0.0 && duration > 0.0 && expected - duration > 15.0_f64.max(expected / 5.0) {
            return Err(ProbeError::IncompleteAudio);
        }
        Ok(())
    }
}
fn bitrate(line: &str) -> Option<f64> {
    line.split_once(" kb/s")?
        .0
        .split_whitespace()
        .last()?
        .parse()
        .ok()
}

#[cfg(test)]
pub(crate) mod tests;
