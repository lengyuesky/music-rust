use std::{io, path::Path, time::Duration};

use futures_util::{Stream, TryStreamExt as _, stream};
use lxsc_proto::{ErrorResponse, Lyrics, PluginError, header, host::*, path};
use reqwest::{Client, RequestBuilder, Response, StatusCode, redirect::Policy};
use serde::de::DeserializeOwned;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio_util::io::StreamReader;

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("无法调用宿主：{0}")]
    Transport(#[from] reqwest::Error),
    #[error("宿主拒绝请求（HTTP {status}）：{error:?}")]
    Remote {
        status: StatusCode,
        error: PluginError,
    },
    #[error("宿主返回了无效的错误体（HTTP {0}）")]
    InvalidError(StatusCode),
    #[error("无法读取宿主的逐行响应：{0}")]
    StreamIo(#[from] io::Error),
    #[error("宿主的逐行 JSON 响应不合法：{0}")]
    StreamJson(#[from] serde_json::Error),
    #[error("请改用 search_tracks_stream 接收逐行搜索结果")]
    UseStream,
}

/// 经 Unix 套接字调用宿主能力；令牌由 SDK 自动填写。
#[derive(Clone)]
pub struct HostClient {
    client: Client,
    authorization: reqwest::header::HeaderValue,
    request_id: Option<String>,
}

impl HostClient {
    pub fn new(socket: &Path, token: &str) -> anyhow::Result<Self> {
        let client = Client::builder()
            .unix_socket(socket.to_owned())
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .build()?;
        let mut authorization = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))?;
        authorization.set_sensitive(true);
        Ok(Self {
            client,
            authorization,
            request_id: None,
        })
    }

    /// 为当前客户端请求派生一个句柄，后续调用都会带这个 request id。
    pub fn for_request(&self, request_id: &str) -> Self {
        Self {
            request_id: Some(request_id.to_owned()),
            ..self.clone()
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        let builder = self
            .client
            .request(method, format!("http://socket.invalid{path}"))
            .header(reqwest::header::AUTHORIZATION, self.authorization.clone());
        match &self.request_id {
            Some(id) => builder.header(header::REQUEST_ID, id),
            None => builder,
        }
    }

    pub async fn search_tracks_stream(
        &self,
        request: &CatalogSearchTracksRequest,
    ) -> Result<impl Stream<Item = Result<SearchTracksLine, HostError>>, HostError> {
        let mut request = request.clone();
        request.stream = Some(true);
        let response = checked(
            self.request(reqwest::Method::POST, path::host::CATALOG_SEARCH_TRACKS)
                .json(&request),
        )
        .await?;
        let reader = StreamReader::new(response.bytes_stream().map_err(io::Error::other));
        Ok(stream::try_unfold(
            BufReader::new(reader).lines(),
            |mut lines| async move {
                let Some(line) = lines.next_line().await? else {
                    return Ok(None);
                };
                let parsed = serde_json::from_str(&line)?;
                Ok(Some((parsed, lines)))
            },
        ))
    }
}

async fn checked(request: RequestBuilder) -> Result<Response, HostError> {
    let response = request.send().await?;
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else {
        let ErrorResponse { error } = response
            .json()
            .await
            .map_err(|_| HostError::InvalidError(status))?;
        Err(HostError::Remote { status, error })
    }
}

async fn json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, HostError> {
    Ok(checked(request).await?.json().await?)
}

macro_rules! method {
    ($name:ident, GET, $endpoint:ident, $request:ty, $response:ty) => {
        pub async fn $name(&self) -> Result<$response, HostError> {
            json(self.request(reqwest::Method::GET, path::host::$endpoint)).await
        }
    };
    ($name:ident, POST, CATALOG_SEARCH_TRACKS, $request:ty, $response:ty) => {
        pub async fn $name(&self, request: &$request) -> Result<$response, HostError> {
            if request.stream == Some(true) {
                return Err(HostError::UseStream);
            }
            json(
                self.request(reqwest::Method::POST, path::host::CATALOG_SEARCH_TRACKS)
                    .json(request),
            )
            .await
        }
    };
    ($name:ident, POST, $endpoint:ident, $request:ty, $response:ty) => {
        pub async fn $name(&self, request: &$request) -> Result<$response, HostError> {
            json(
                self.request(reqwest::Method::POST, path::host::$endpoint)
                    .json(request),
            )
            .await
        }
    };
}

macro_rules! methods {
    ($(($name:ident, $method:ident, $endpoint:ident, $request:ty, $response:ty)),+ $(,)?) => {
        impl HostClient { $(method!($name, $method, $endpoint, $request, $response);)+ }
    };
}

lxsc_proto::for_each_host_endpoint!(methods);
