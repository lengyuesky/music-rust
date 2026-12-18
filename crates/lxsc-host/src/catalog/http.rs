//! 搜索的 JSON/NDJSON 交付适配，无鉴权提取器与 AppState，Web 和宿主能力共用同一实现。

use axum::{
    Json,
    body::Body,
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use lxsc_proto::host::{CatalogSearchRequest, CatalogSearchTracksRequest};

use super::{Catalog, CatalogResult, SearchKind, public_tracks};

pub(crate) async fn search_response(
    catalog: &Catalog,
    input: CatalogSearchTracksRequest,
    kind: SearchKind,
) -> CatalogResult<Response> {
    let stream = input.stream.unwrap_or(false);
    let request = CatalogSearchRequest {
        query: input.query,
        platforms: input.platforms,
        page: input.page,
        limit: input.limit,
    };
    if stream {
        let progress = catalog.search_progress(request, kind).await?;
        let kind = progress.kind;
        let body = progress.map(move |result| {
            let mut line = serde_json::to_vec(&result.line(kind)).map_err(std::io::Error::other)?;
            line.push(b'\n');
            Ok::<_, std::io::Error>(line)
        });
        return Ok((
            [
                ("content-type", "application/x-ndjson"),
                ("cache-control", "no-store"),
                ("x-accel-buffering", "no"),
            ],
            Body::from_stream(body),
        )
            .into_response());
    }
    Ok(match kind {
        SearchKind::Tracks => {
            let mut result = catalog.search_tracks(request).await?;
            result.items = public_tracks(result.items);
            Json(result).into_response()
        }
        SearchKind::Artists => Json(catalog.search_artists(request).await?).into_response(),
        SearchKind::Albums => Json(catalog.search_albums(request).await?).into_response(),
    })
}
