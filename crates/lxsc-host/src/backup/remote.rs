//! WebDAV 与 S3 兼容远端备份传输；所有请求都经宿主的有界出站客户端。
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::{Method, header};
use reqwest::{Request, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    service::UPLOAD_MAX_BYTES,
    types::{BackupError, Result},
};
use crate::outbound::{OutboundClient, RequestOptions};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RemoteTarget {
    WebDav,
    S3,
}

impl RemoteTarget {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::WebDav => "webdav",
            Self::S3 => "s3",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RemoteBackupItem {
    pub target: RemoteTarget,
    pub name: String,
    pub size: u64,
    pub modified_at: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct WebDavConfig {
    pub enabled: bool,
    pub url: String,
    pub username: String,
    pub password: String,
    pub path: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct S3Config {
    pub enabled: bool,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub prefix: String,
    pub force_path_style: bool,
}

fn bad(msg: impl Into<String>) -> BackupError {
    BackupError::BadRequest(msg.into())
}
fn valid_name(name: &str) -> Result<()> {
    if name.ends_with(".lxscbak")
        && name.len() <= 255
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
    {
        Ok(())
    } else {
        Err(bad("备份文件名无效"))
    }
}
fn execute_options() -> RequestOptions {
    RequestOptions {
        max_body_bytes: Some(UPLOAD_MAX_BYTES as u64),
        total_timeout: Some(Duration::from_secs(120)),
        ..Default::default()
    }
}
async fn send(outbound: &OutboundClient, request: Request) -> Result<(u16, Vec<u8>)> {
    let response = outbound
        .execute(request, execute_options())
        .await
        .map_err(|e| BackupError::BadRequest(format!("远端请求失败：{e}")))?;
    let status = response.status.as_u16();
    let bytes = response
        .body
        .collect()
        .await
        .map_err(|e| BackupError::BadRequest(format!("读取远端响应失败：{e}")))?;
    Ok((status, bytes.to_vec()))
}
fn basic(headers: &mut http::HeaderMap, user: &str, password: &str) -> Result<()> {
    if !user.is_empty() || !password.is_empty() {
        let token = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("{user}:{password}"),
        );
        headers.insert(
            header::AUTHORIZATION,
            format!("Basic {token}")
                .parse()
                .map_err(|_| bad("WebDAV 认证信息无效"))?,
        );
    }
    Ok(())
}
fn web_url(c: &WebDavConfig, file: Option<&str>) -> Result<Url> {
    let mut u = Url::parse(&c.url).map_err(|_| bad("WebDAV 地址无效"))?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err(bad("WebDAV 地址必须使用 http 或 https"));
    }
    let mut path = u.path().trim_end_matches('/').to_owned();
    for segment in c.path.split('/').filter(|x| !x.is_empty()) {
        path.push('/');
        path.push_str(
            &url::form_urlencoded::byte_serialize(segment.as_bytes()).collect::<String>(),
        );
    }
    if let Some(name) = file {
        path.push('/');
        path.push_str(&url::form_urlencoded::byte_serialize(name.as_bytes()).collect::<String>());
    }
    if path.is_empty() {
        path.push('/')
    }
    u.set_path(&path);
    Ok(u)
}
impl WebDavConfig {
    async fn request(
        &self,
        outbound: &OutboundClient,
        method: Method,
        url: Url,
        body: Option<Vec<u8>>,
        depth: Option<&str>,
    ) -> Result<(u16, Vec<u8>)> {
        let mut r = Request::new(method, url);
        basic(r.headers_mut(), &self.username, &self.password)?;
        if let Some(d) = depth {
            r.headers_mut()
                .insert("depth", d.parse().map_err(|_| bad("Depth 无效"))?);
        }
        if body.is_some() {
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                "application/octet-stream".parse().unwrap(),
            );
        }
        *r.body_mut() = body.map(Into::into);
        send(outbound, r).await
    }
    pub(crate) async fn test(&self, o: &OutboundClient) -> Result<()> {
        let u = web_url(self, None)?;
        let (s, _) = self
            .request(
                o,
                Method::from_bytes(b"PROPFIND").unwrap(),
                u.clone(),
                None,
                Some("0"),
            )
            .await?;
        if (200..300).contains(&s) {
            return Ok(());
        }
        if s == 404 {
            let (s, _) = self
                .request(o, Method::from_bytes(b"MKCOL").unwrap(), u, None, None)
                .await?;
            if (200..300).contains(&s) || s == 405 {
                return Ok(());
            }
        }
        Err(bad(format!("WebDAV 连接失败（HTTP {s}）")))
    }
    pub(crate) async fn list(&self, o: &OutboundClient) -> Result<Vec<RemoteBackupItem>> {
        let (s, b) = self
            .request(
                o,
                Method::from_bytes(b"PROPFIND").unwrap(),
                web_url(self, None)?,
                None,
                Some("1"),
            )
            .await?;
        if !(200..300).contains(&s) {
            return Err(bad(format!("WebDAV 列表失败（HTTP {s}）")));
        }
        let xml = String::from_utf8_lossy(&b);
        let mut out = Vec::new();
        for block in xml.split('<').filter(|x| x.contains("response")) {
            let href = tag(block, "href");
            if let Some(h) = href {
                let decoded = url::form_urlencoded::parse(h.as_bytes())
                    .map(|(k, _)| k.into_owned())
                    .next()
                    .unwrap_or_else(|| h.to_owned());
                let name = decoded
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or("");
                if name.ends_with(".lxscbak") {
                    out.push(RemoteBackupItem {
                        target: RemoteTarget::WebDav,
                        name: name.to_owned(),
                        size: tag(block, "getcontentlength")
                            .and_then(|x| x.parse().ok())
                            .unwrap_or(0),
                        modified_at: None,
                    });
                }
            }
        }
        Ok(out)
    }
    pub(crate) async fn upload(
        &self,
        o: &OutboundClient,
        name: &str,
        bytes: Vec<u8>,
    ) -> Result<()> {
        valid_name(name)?;
        let (s, _) = self
            .request(
                o,
                Method::PUT,
                web_url(self, Some(name))?,
                Some(bytes.clone()),
                None,
            )
            .await?;
        if (200..300).contains(&s) {
            return Ok(());
        }
        if s == 404 || s == 409 {
            self.test(o).await?;
            let (s, _) = self
                .request(
                    o,
                    Method::PUT,
                    web_url(self, Some(name))?,
                    Some(bytes),
                    None,
                )
                .await?;
            if (200..300).contains(&s) {
                return Ok(());
            }
        }
        Err(bad(format!("WebDAV 上传失败（HTTP {s}）")))
    }
    pub(crate) async fn download(&self, o: &OutboundClient, name: &str) -> Result<Vec<u8>> {
        valid_name(name)?;
        let (s, b) = self
            .request(o, Method::GET, web_url(self, Some(name))?, None, None)
            .await?;
        if (200..300).contains(&s) {
            Ok(b)
        } else {
            Err(bad(format!("WebDAV 下载失败（HTTP {s}）")))
        }
    }
    pub(crate) async fn delete(&self, o: &OutboundClient, name: &str) -> Result<()> {
        valid_name(name)?;
        let (s, _) = self
            .request(o, Method::DELETE, web_url(self, Some(name))?, None, None)
            .await?;
        if (200..300).contains(&s) || s == 404 {
            Ok(())
        } else {
            Err(bad(format!("WebDAV 删除失败（HTTP {s}）")))
        }
    }
}
fn tag<'a>(xml: &'a str, n: &str) -> Option<&'a str> {
    let lower = xml.to_ascii_lowercase();
    let needle = format!("<{n}");
    let a = lower.find(&needle)?;
    let start = xml[a..].find('>')? + a + 1;
    let end = lower[start..].find(&format!("</{n}"))? + start;
    Some(xml[start..end].trim())
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn hmac(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key))
    } else {
        k[..key.len()].copy_from_slice(key)
    }
    let mut i = [0x36; 64];
    let mut o = [0x5c; 64];
    for n in 0..64 {
        i[n] ^= k[n];
        o[n] ^= k[n]
    }
    let mut inner = Sha256::new();
    inner.update(i);
    inner.update(msg);
    let digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(o);
    outer.update(digest);
    outer.finalize().into()
}
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}

impl S3Config {
    fn object_url(&self, key: Option<&str>, query: Option<&str>) -> Result<Url> {
        let mut u = Url::parse(&self.endpoint).map_err(|_| bad("S3 endpoint 无效"))?;
        if !matches!(u.scheme(), "http" | "https") {
            return Err(bad("S3 endpoint 必须使用 http 或 https"));
        }
        let base = u.path().trim_end_matches('/').to_owned();
        let path = if self.force_path_style {
            format!("{base}/{}/{}", self.bucket, key.unwrap_or(""))
                .trim_end_matches('/')
                .to_owned()
        } else {
            u.set_host(Some(&format!(
                "{}.{}",
                self.bucket,
                u.host_str().unwrap_or_default()
            )))
            .map_err(|_| bad("S3 endpoint 无效"))?;
            format!("{base}/{}", key.unwrap_or(""))
        };
        u.set_path(&path);
        u.set_query(query);
        Ok(u)
    }
    fn key(&self, name: &str) -> String {
        format!(
            "{}{}",
            self.prefix
                .trim_matches('/')
                .chars()
                .chain(if self.prefix.is_empty() {
                    "".chars()
                } else {
                    "/".chars()
                })
                .collect::<String>(),
            name
        )
    }
    async fn call(
        &self,
        o: &OutboundClient,
        method: Method,
        key: Option<&str>,
        query: Option<&str>,
        body: Vec<u8>,
    ) -> Result<(u16, Vec<u8>)> {
        let url = self.object_url(key, query)?;
        let payload = hex(&Sha256::digest(&body));
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let days = (secs / 86_400) as i64;
        let (year, month, day) = civil_from_days(days);
        let date = format!("{year:04}{month:02}{day:02}");
        let stamp = format!(
            "{date}T{:02}{:02}{:02}Z",
            (secs / 3600) % 24,
            (secs / 60) % 60,
            secs % 60
        );
        let host = url
            .host_str()
            .ok_or_else(|| bad("S3 endpoint 无效"))?
            .to_owned();
        let canonical_headers =
            format!("host:{host}\nx-amz-content-sha256:{payload}\nx-amz-date:{stamp}\n");
        let signed = "host;x-amz-content-sha256;x-amz-date";
        let uri = url.path();
        let canonical = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            method,
            uri,
            url.query().unwrap_or(""),
            canonical_headers,
            signed,
            payload
        );
        let scope = format!(
            "{date}/{}/s3/aws4_request",
            if self.region.is_empty() {
                "us-east-1"
            } else {
                &self.region
            }
        );
        let sts = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let kdate = hmac(
            format!("AWS4{}", self.secret_access_key).as_bytes(),
            date.as_bytes(),
        );
        let kregion = hmac(
            &kdate,
            scope.split('/').nth(1).unwrap_or("us-east-1").as_bytes(),
        );
        let kservice = hmac(&kregion, b"s3");
        let ksign = hmac(&hmac(&kservice, b"aws4_request"), sts.as_bytes());
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={}",
            self.access_key_id,
            hex(&ksign)
        );
        let mut r = Request::new(method, url);
        r.headers_mut().insert("x-amz-date", stamp.parse().unwrap());
        r.headers_mut()
            .insert("x-amz-content-sha256", payload.parse().unwrap());
        r.headers_mut()
            .insert(header::HOST, host.parse().map_err(|_| bad("S3 主机无效"))?);
        r.headers_mut().insert(
            header::AUTHORIZATION,
            auth.parse().map_err(|_| bad("S3 签名无效"))?,
        );
        if !body.is_empty() {
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                "application/octet-stream".parse().unwrap(),
            );
        }
        *r.body_mut() = Some(body.into());
        send(o, r).await
    }
    pub(crate) async fn test(&self, o: &OutboundClient) -> Result<()> {
        let q = format!("list-type=2&max-keys=1&prefix={}", self.prefix);
        let (s, _) = self.call(o, Method::GET, None, Some(&q), vec![]).await?;
        if (200..300).contains(&s) {
            Ok(())
        } else {
            Err(bad(format!("S3 连接失败（HTTP {s}）")))
        }
    }
    pub(crate) async fn list(&self, o: &OutboundClient) -> Result<Vec<RemoteBackupItem>> {
        let mut out = vec![];
        let mut token: Option<String> = None;
        for _ in 0..10 {
            let q = token
                .as_ref()
                .map(|t| {
                    format!(
                        "list-type=2&prefix={}&continuation-token={}",
                        self.prefix,
                        url::form_urlencoded::byte_serialize(t.as_bytes()).collect::<String>()
                    )
                })
                .unwrap_or_else(|| format!("list-type=2&prefix={}", self.prefix));
            let (s, b) = self.call(o, Method::GET, None, Some(&q), vec![]).await?;
            if !(200..300).contains(&s) {
                return Err(bad(format!("S3 列表失败（HTTP {s}）")));
            }
            let x = String::from_utf8_lossy(&b);
            for c in x.split("<Contents>").skip(1) {
                if let Some(k) = tag(c, "Key") {
                    let name = k.strip_prefix(&self.prefix).unwrap_or(k);
                    if name.ends_with(".lxscbak") {
                        out.push(RemoteBackupItem {
                            target: RemoteTarget::S3,
                            name: name.to_owned(),
                            size: tag(c, "Size").and_then(|v| v.parse().ok()).unwrap_or(0),
                            modified_at: None,
                        })
                    }
                }
            }
            if tag(&x, "IsTruncated") != Some("true") {
                break;
            }
            token = tag(&x, "NextContinuationToken").map(str::to_owned);
            if token.is_none() {
                break;
            }
        }
        Ok(out)
    }
    pub(crate) async fn upload(&self, o: &OutboundClient, n: &str, b: Vec<u8>) -> Result<()> {
        valid_name(n)?;
        let (s, _) = self
            .call(o, Method::PUT, Some(&self.key(n)), None, b)
            .await?;
        if (200..300).contains(&s) {
            Ok(())
        } else {
            Err(bad(format!("S3 上传失败（HTTP {s}）")))
        }
    }
    pub(crate) async fn download(&self, o: &OutboundClient, n: &str) -> Result<Vec<u8>> {
        valid_name(n)?;
        let (s, b) = self
            .call(o, Method::GET, Some(&self.key(n)), None, vec![])
            .await?;
        if (200..300).contains(&s) {
            Ok(b)
        } else {
            Err(bad(format!("S3 下载失败（HTTP {s}）")))
        }
    }
    pub(crate) async fn delete(&self, o: &OutboundClient, n: &str) -> Result<()> {
        valid_name(n)?;
        let (s, _) = self
            .call(o, Method::DELETE, Some(&self.key(n)), None, vec![])
            .await?;
        if (200..300).contains(&s) {
            Ok(())
        } else {
            Err(bad(format!("S3 删除失败（HTTP {s}）")))
        }
    }
}
