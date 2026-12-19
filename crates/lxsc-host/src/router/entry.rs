//! 按原始路径分流并匹配服务挂载。

use super::*;

use super::{
    context::matches_prefix,
    forward::{ClientAddr, Proxy},
};

pub(crate) fn router(state: AppState) -> Router {
    // 可信代理配置只在入口装配时生成快照；逐请求只克隆状态与 Arc 句柄。
    let proxy = Proxy::new(state.clone());
    Router::new()
        .merge(web::router(state.clone()))
        .merge(crate::admin_api::router(state.clone()))
        .fallback(move |state: State<AppState>, request: Request| {
            let proxy = proxy.clone();
            async move { dispatch(state, request, proxy).await }
        })
        .with_state(state)
}

pub(super) async fn dispatch(
    State(state): State<AppState>,
    request: Request,
    proxy: Proxy,
) -> Response {
    // 保留前缀仍按未解码的完整路径段判断，不交给 nest 或路径提取器。
    let path = request.uri().path();
    if path == "/" {
        return Redirect::temporary("/web/").into_response();
    }
    if matches_prefix(path, "/web") {
        return web::serve(&request);
    }
    if matches_prefix(path, "/healthz") {
        return if path != "/healthz" {
            StatusCode::NOT_FOUND.into_response()
        } else if request.method() == Method::GET {
            "ok".into_response()
        } else if request.method() == Method::HEAD {
            StatusCode::OK.into_response()
        } else {
            (StatusCode::METHOD_NOT_ALLOWED, [(h::ALLOW, "GET, HEAD")]).into_response()
        };
    }
    if matches_prefix(path, "/api/admin") {
        // 管理员保留路径绝不回落服务插件；正常 API 路径由独立路由处理。
        return web::WebError::new(lxsc_proto::ErrorCode::NotFound, "接口不存在").into_response();
    }
    let routes = state.supervisor.service_routes();
    let Some((route, mount)) = service_match(&routes, path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(endpoint) = &route.endpoint else {
        return (StatusCode::SERVICE_UNAVAILABLE, "服务插件尚未就绪").into_response();
    };
    let Some(peer) = request
        .extensions()
        .get::<ConnectInfo<ClientAddr>>()
        .map(|ConnectInfo(ClientAddr(peer))| *peer)
    else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "未找到客户端连接信息").into_response();
    };
    proxy
        .forward(request, peer, &route.id, &mount, endpoint)
        .await
}

pub(super) fn service_match<'a>(
    routes: &'a [ServiceRoute],
    path: &str,
) -> Option<(&'a ServiceRoute, String)> {
    let segment = path.strip_prefix('/')?.split('/').next()?;
    if let Some(route) = routes.iter().find(|route| route.segment == segment) {
        return Some((route, format!("/{segment}")));
    }
    routes
        .iter()
        .find(|route| {
            route
                .root_paths
                .iter()
                .any(|prefix| matches_prefix(path, prefix))
        })
        .map(|route| (route, String::new()))
}
