//! Rust 插件的运行入口、宿主能力客户端与受限出站客户端。

mod host;
mod outbound;
mod platform;
mod runtime;
mod service;
mod source;

pub use async_trait::async_trait;
pub use axum;
pub use host::{HostClient, HostError};
pub use lxsc_proto as proto;
pub use outbound::{
    OutboundClient, OutboundDetails, OutboundError, OutboundRequestOptions, OutboundResponse,
};
pub use platform::{PlatformPlugin, run_platform};
pub use runtime::{LogLevel, PluginContext, PluginHttp, PluginResult, SettingsSubscription};
pub use service::{ServiceContext, deliver_audio, deliver_cover, run_service};
pub use source::{SourcePlugin, run_source};
