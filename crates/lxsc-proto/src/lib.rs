//! LXSC 插件协议 v1 的共享线格式。不依赖宿主、HTTP 框架或异步运行时。

pub mod env;
pub mod header;
pub mod host;
pub mod path;
pub mod platform;
pub mod source;

mod error;
mod manifest;
mod model;
mod validation;

pub use error::{ErrorCode, ErrorResponse, PluginError};
pub use manifest::*;
pub use model::*;
pub use validation::{
    MAX_PLUGIN_ID_LEN, ValidationError, base64_decoded_len, validate_entry_path,
    validate_field_key, validate_handle, validate_platform_id, validate_plugin_id,
    validate_root_path, validate_segment, validate_track_id, validate_track_key, validate_version,
};

pub const PROTOCOL_VERSION: u32 = 1;
