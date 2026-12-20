//! SQLite 按领域组织：`core` 管理连接、迁移、meta 与设置，其余领域在各自文件中编写
//! `impl Db`。新增领域只需在这里登记 `mod`，按需 re-export；不要把领域 SQL 放回核心。
//!
//! 初始迁移已经合并各领域的最终表，已处于版本 1 的数据不会重跑初始迁移。后续结构变更应
//! 协调新增正式迁移，不延续开发阶段抢改 0001 的做法，也不各自抢迁移编号。

mod api_keys;
mod core;
mod covers;
mod library;
mod playback_logs;
mod plugins;
mod settings;
mod sources;
mod stats;
mod storage;
mod tracks;
mod url_cache;
mod users;

pub use self::core::{Db, DbMetricsSnapshot, DbPoolMetricsSnapshot, now_ms};
pub(crate) use api_keys::ApiKeyView;
pub(crate) use covers::{CoverActor, PlaylistCoverAccess, StoredCover};
pub(crate) use library::PlaylistListScope;
pub(crate) use playback_logs::{MAX_LOG_EVENTS, PlaybackEvent, PlaybackLog, PlaybackLogFilter};
pub use plugins::PluginRecord;
pub(crate) use sources::{SourceDispatchSlot, SourceDispatchView, SourceInstance, SourceView};
pub use storage::StorageError;
pub use tracks::{BoardSnapshot, PreparedTracks};
pub(crate) use url_cache::PlaybackUrl;
pub(crate) use users::{UserError, UserPatch};
