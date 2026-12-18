//! 宿主接管服务插件媒体交付指令的入口，与普通插件响应的流式代理分开。
//!
//! 音频实现归 H4；封面由 coverart 提供图片与票据，media/cover 负责实际 HTTP 交付。
//! 票据需仍有效且归属当前调用插件。原客户端方法与请求头由入口登记表保留，
//! 交付实现自行处理 Range、If-Range、HEAD，以及适用时的 Content-Disposition。
//! 音频与封面入口都会校验并消费票据。

mod audio;
mod cover;
pub(crate) mod probe;
pub(crate) mod range;

use std::sync::Arc;

use http::HeaderValue;

use crate::router::ClientRequest;

pub(crate) use audio::{deliver_audio, deliver_web_audio};
pub(crate) use cover::{deliver_cover, serve_cover};

/// 插件响应中的票据和交付选项，以及宿主记录的原客户端请求。
pub(crate) struct DeliveryRequest {
    pub(crate) ticket: String,
    /// 同时保留调用方插件标识、原客户端方法和原始请求头，不能由插件自行转述。
    pub(crate) client_request: Arc<ClientRequest>,
    pub(crate) disposition: Option<HeaderValue>,
}
