//! 正式入口固定使用 ChKSz 公共接口；可注入基址的实现供本地测试使用。

use lxsc_plugin_chksz::ChkszPlugin;
use lxsc_plugin_sdk::run_source;

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    run_source(env!("CARGO_PKG_VERSION"), ChkszPlugin::default()).await
}
