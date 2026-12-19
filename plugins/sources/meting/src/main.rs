use lxsc_plugin_meting::MetingPlugin;
use lxsc_plugin_sdk::run_source;
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    run_source(env!("CARGO_PKG_VERSION"), MetingPlugin::default()).await
}
