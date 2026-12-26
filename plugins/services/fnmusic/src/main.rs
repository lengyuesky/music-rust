//! 飞牛音乐协议进程；音频、图片和持久资料库均由宿主管理。

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    lxsc_plugin_sdk::run_service(lxsc_plugin_fnmusic::VERSION, |context| {
        lxsc_plugin_fnmusic::router(context.host().clone())
    })
    .await
}
