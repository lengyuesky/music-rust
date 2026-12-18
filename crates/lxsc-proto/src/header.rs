//! HTTP 头常量统一使用小写，便于在各 HTTP 框架里创建静态 HeaderName。

pub const AUTHORIZATION: &str = "authorization";
pub const LXSC_PREFIX: &str = "x-lxsc-";
pub const TOKEN: &str = "x-lxsc-token";
pub const REQUEST_ID: &str = "x-lxsc-request-id";
pub const DEADLINE_MS: &str = "x-lxsc-deadline-ms";
pub const MOUNT: &str = "x-lxsc-mount";
pub const CLIENT_IP: &str = "x-lxsc-client-ip";
pub const SECURE: &str = "x-lxsc-secure";
pub const ORIGIN: &str = "x-lxsc-origin";
pub const DELIVER: &str = "x-lxsc-deliver";
pub const DELIVER_COVER: &str = "x-lxsc-deliver-cover";
pub const DELIVER_DISPOSITION: &str = "x-lxsc-deliver-disposition";
