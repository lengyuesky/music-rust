//! 客户端 HTTP 入口和服务插件的流式 Unix 套接字代理。

use std::{
    collections::{HashMap, hash_map::Entry},
    future::Future,
    io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes, HttpBody},
    extract::{ConnectInfo, Request, State, connect_info::Connected},
    response::{IntoResponse, Redirect, Response},
    serve::{IncomingStream, Listener},
};
use http::{
    HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, Version, header as h,
    uri::Authority,
};
use http_body::{Frame, SizeHint};
use hyper::{body::Incoming, client::conn::http1};
use hyper_util::rt::TokioIo;
use ipnet::IpNet;
use lxsc_proto::header as p;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream, UnixStream},
    task::JoinHandle,
    time::{Sleep, sleep, timeout},
};

use crate::{
    AppState,
    media::{self, DeliveryRequest},
    plugins::supervisor::{PluginEndpoint, ServiceRoute},
    secret::random_token,
    web,
};

pub(crate) const RESERVED_PREFIXES: &[&str] = &["/web", "/healthz", "/api/admin"];

// 总量只限制客户端上传；服务插件的普通响应允许持续流式输出。
// 空闲计时只在等待正文数据或套接字可写时启动，不限制传输的总时长。
const LIMITS: Limits = Limits {
    request_bytes: 16 * 1024 * 1024,
    response_headers: Duration::from_secs(30),
    idle: Duration::from_secs(30),
};

#[derive(Clone, Copy)]
pub(super) struct Limits {
    request_bytes: u64,
    response_headers: Duration,
    idle: Duration,
}

mod context;
mod entry;
mod forward;

pub(crate) use context::{
    ClientRequest, RequestRegistry, matches_prefix, request_client, request_origin, single_header,
};
pub(crate) use entry::router;
pub(crate) use forward::{ClientAddr, ClientListener};

#[cfg(test)]
use context::{client_address, plugin_uri};
#[cfg(test)]
use entry::{dispatch, service_match};
#[cfg(test)]
use forward::{ConnectionTask, ForwardBody, Proxy, WriteIdle};

#[cfg(test)]
mod tests;
