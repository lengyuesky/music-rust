//! 从开发库公开入口编译与校验既有类型，防止抽取共用实现时悄悄改掉 API。

use lxsc_plugin_sdk::{OutboundError, OutboundRequestOptions, OutboundResponse};

#[test]
fn 出站公开类型和默认行为保持兼容() {
    let options = OutboundRequestOptions::default();
    assert_eq!(
        std::any::type_name::<OutboundRequestOptions>(),
        "lxsc_plugin_sdk::outbound::OutboundRequestOptions"
    );
    assert_eq!(
        format!("{options:?}"),
        "OutboundRequestOptions { insecure: false, max_redirects: 10, return_last_redirect: false, use_request_host: false }"
    );
    let response = OutboundResponse {
        status: reqwest::StatusCode::OK,
        headers: reqwest::header::HeaderMap::new(),
        url: "http://example.invalid/".parse().unwrap(),
        body: b"{}".to_vec().into(),
    };
    assert_eq!(
        response.json::<serde_json::Value>().unwrap(),
        serde_json::json!({})
    );
    assert_eq!(OutboundError::Timeout.to_string(), "出站请求超时");
    assert_eq!(
        OutboundError::BodyTooLarge(3_usize).to_string(),
        "出站响应体超过 3 字节"
    );
}
