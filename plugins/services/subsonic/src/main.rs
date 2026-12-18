//! Subsonic / OpenSubsonic 服务插件，媒体字节始终由宿主交付。

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    lxsc_plugin_sdk::run_service(env!("CARGO_PKG_VERSION"), |context| {
        lxsc_plugin_subsonic::router(context.host().clone())
    })
    .await
}
