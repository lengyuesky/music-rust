//! 洛雪音源插件进程入口，生命周期和鉴权由开发库负责。

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    lxsc_plugin_sdk::run_source(
        env!("CARGO_PKG_VERSION"),
        lxsc_plugin_lx::LxSource::default(),
    )
    .await
}
