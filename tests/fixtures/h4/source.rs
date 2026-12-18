//! 仅测试入口：复用官方音源实现，ChKSz 上游由测试包资源指向本地 HTTP。

use lxsc_plugin_chksz::ChkszPlugin;
use lxsc_plugin_lx::LxSource;
use lxsc_plugin_sdk::run_source;

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    match std::env::var("LXSC_PLUGIN_ID")?.as_str() {
        "lx" => run_source(env!("CARGO_PKG_VERSION"), LxSource::default()).await,
        "chksz" => {
            let base = std::fs::read_to_string("h4-upstream.txt")?;
            run_source(
                env!("CARGO_PKG_VERSION"),
                ChkszPlugin::with_base_url(base.trim()),
            )
            .await
        }
        _ => anyhow::bail!("H4 音源夹具只接收 lx 和 chksz 标识"),
    }
}
