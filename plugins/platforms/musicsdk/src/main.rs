//! 五平台元数据插件的独立进程入口。

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    lxsc_plugin_sdk::run_platform(
        lxsc_plugin_musicsdk::VERSION,
        lxsc_plugin_musicsdk::MusicSdk::default(),
    )
    .await
}
