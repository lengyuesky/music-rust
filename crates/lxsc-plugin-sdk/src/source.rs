use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use async_trait::async_trait;
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{post, put},
};
use lxsc_proto::{ErrorCode, Lyrics, PluginError, PluginKind, path, source::*, validate_handle};
use tokio_util::sync::CancellationToken;

use crate::{
    PluginContext, PluginResult,
    runtime::{self, ApiJson, ApiPath, PluginRoutes, WireError, WireResult},
};

/// 一个音源插件负责其句柄的内容；装载失败或被取消时不可留下半装载状态。
/// SDK 会丢弃超时、断连或卸载时的调用 future；自行派生的任务也必须随之取消。
#[async_trait]
pub trait SourcePlugin: Send + Sync + 'static {
    async fn load(
        &self,
        ctx: &PluginContext,
        handle: &str,
        request: LoadInstanceRequest,
    ) -> PluginResult<LoadInstanceResponse>;
    async fn unload(&self, ctx: &PluginContext, handle: &str) -> PluginResult<()>;
    async fn music_url(
        &self,
        ctx: &PluginContext,
        handle: &str,
        request: MusicUrlRequest,
    ) -> PluginResult<MusicUrlResponse>;
    async fn lyric(
        &self,
        _ctx: &PluginContext,
        _handle: &str,
        _request: lxsc_proto::TrackMediaRequest,
    ) -> PluginResult<Lyrics> {
        Err(PluginError::new(ErrorCode::Unsupported, "不提供歌词"))
    }
    async fn pic(
        &self,
        _ctx: &PluginContext,
        _handle: &str,
        _request: lxsc_proto::TrackMediaRequest,
    ) -> PluginResult<lxsc_proto::PicResponse> {
        Err(PluginError::new(ErrorCode::Unsupported, "不提供封面"))
    }
}

pub async fn run_source(version: &str, plugin: impl SourcePlugin) -> Result<()> {
    runtime::run(version, PluginKind::Source, |context| {
        PluginRoutes::Typed(source_router(plugin, context))
    })
    .await
}

fn source_router<P: SourcePlugin>(plugin: P, context: PluginContext) -> Router {
    Router::new()
        .route(path::source::INSTANCE, put(load::<P>).delete(unload::<P>))
        .route(path::source::MUSIC_URL, post(music_url::<P>))
        .route(path::source::LYRIC, post(lyric::<P>))
        .route(path::source::PIC, post(pic::<P>))
        .with_state(Arc::new(SourceState {
            plugin,
            context,
            calls: Calls::default(),
        }))
}

struct SourceState<P> {
    plugin: P,
    context: PluginContext,
    calls: Calls,
}

#[derive(Default)]
struct Calls(Mutex<HashMap<String, (Arc<CancellationToken>, usize)>>);

impl Calls {
    async fn run<T>(
        &self,
        handle: &str,
        operation: impl Future<Output = PluginResult<T>>,
    ) -> WireResult<Json<T>> {
        let call = self.start(handle);
        tokio::select! {
            biased;
            () = call.token.cancelled() => Err(WireError::new(ErrorCode::InstanceNotLoaded, "实例已卸载")),
            result = operation => Ok(Json(result?)),
        }
    }

    fn start<'a>(&'a self, handle: &'a str) -> Call<'a> {
        let mut calls = self.0.lock().unwrap();
        let entry = calls.entry(handle.to_owned()).or_default();
        entry.1 += 1;
        Call {
            handle,
            calls: self,
            token: entry.0.clone(),
        }
    }

    fn cancel(&self, handle: &str) {
        if let Some((token, _)) = self.0.lock().unwrap().remove(handle) {
            token.cancel();
        }
    }
}

struct Call<'a> {
    handle: &'a str,
    calls: &'a Calls,
    token: Arc<CancellationToken>,
}

impl Drop for Call<'_> {
    fn drop(&mut self) {
        let mut calls = self.calls.0.lock().unwrap();
        if let Some((current, count)) = calls.get_mut(self.handle)
            && Arc::ptr_eq(current, &self.token)
        {
            *count -= 1;
            if *count == 0 {
                calls.remove(self.handle);
            }
        }
    }
}

fn check_handle(handle: &str) -> WireResult<()> {
    if validate_handle(handle) {
        Ok(())
    } else {
        Err(WireError::new(ErrorCode::BadRequest, "实例句柄不合法"))
    }
}

async fn load<P: SourcePlugin>(
    State(state): State<Arc<SourceState<P>>>,
    ApiPath(handle): ApiPath,
    ApiJson(request): ApiJson<LoadInstanceRequest>,
) -> WireResult<Json<LoadInstanceResponse>> {
    check_handle(&handle)?;
    state
        .calls
        .run(&handle, state.plugin.load(&state.context, &handle, request))
        .await
}

async fn unload<P: SourcePlugin>(
    State(state): State<Arc<SourceState<P>>>,
    ApiPath(handle): ApiPath,
) -> WireResult<StatusCode> {
    check_handle(&handle)?;
    state.calls.cancel(&handle);
    state.plugin.unload(&state.context, &handle).await?;
    Ok(StatusCode::NO_CONTENT)
}

macro_rules! playback_handlers {
    ($(($method:ident, $input:ty, $output:ty)),+ $(,)?) => {$(
        async fn $method<P: SourcePlugin>(State(state): State<Arc<SourceState<P>>>, ApiPath(handle): ApiPath, ApiJson(request): ApiJson<$input>) -> WireResult<Json<$output>> {
            check_handle(&handle)?;
            state.calls.run(&handle, state.plugin.$method(&state.context, &handle, request)).await
        }
    )+};
}

playback_handlers!(
    (music_url, MusicUrlRequest, MusicUrlResponse),
    (lyric, lxsc_proto::TrackMediaRequest, Lyrics),
    (pic, lxsc_proto::TrackMediaRequest, lxsc_proto::PicResponse),
);
