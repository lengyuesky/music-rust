use std::{collections::HashMap, sync::Mutex};

use lxsc_plugin_sdk::{PluginContext, PluginResult, SourcePlugin, async_trait, run_source};
use lxsc_proto::{
    ErrorCode, PluginError, Quality,
    source::{
        InstanceCapability, InstanceMeta, LoadInstanceRequest, LoadInstanceResponse,
        MusicUrlRequest, MusicUrlResponse, SourceAction,
    },
    validate_track_key,
};

#[derive(Default)]
struct DemoSource(Mutex<HashMap<String, Option<String>>>);

#[async_trait]
impl SourcePlugin for DemoSource {
    async fn load(
        &self,
        _ctx: &PluginContext,
        handle: &str,
        request: LoadInstanceRequest,
    ) -> PluginResult<LoadInstanceResponse> {
        if request.payload_b64.is_some() {
            return Err(PluginError::new(
                ErrorCode::LoadFailed,
                "示例音源不接收主体",
            ));
        }
        // 生命周期联调可通过清单字段指定本地音频；普通示例仍返回固定地址。
        let url = request
            .fields
            .get("url")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        self.0.lock().unwrap().insert(handle.into(), url);
        Ok(LoadInstanceResponse {
            meta: InstanceMeta {
                name: Some("示例音源".into()),
                ..InstanceMeta::default()
            },
            capabilities: vec![InstanceCapability {
                platform: "fx".into(),
                actions: vec![SourceAction::MusicUrl],
                qualities: vec![Quality::K320],
            }],
        })
    }

    async fn unload(&self, _ctx: &PluginContext, handle: &str) -> PluginResult<()> {
        self.0.lock().unwrap().remove(handle);
        Ok(())
    }

    async fn music_url(
        &self,
        _ctx: &PluginContext,
        handle: &str,
        request: MusicUrlRequest,
    ) -> PluginResult<MusicUrlResponse> {
        let url = self
            .0
            .lock()
            .unwrap()
            .get(handle)
            .cloned()
            .ok_or_else(|| PluginError::new(ErrorCode::InstanceNotLoaded, "示例实例未装载"))?;
        if request.track.platform != "fx" || !validate_track_key(&request.track.key) {
            return Err(PluginError::new(ErrorCode::NotFound, "找不到示例曲目"));
        }
        if request.quality != Quality::K320 {
            return Err(PluginError::new(ErrorCode::NoQuality, "示例只提供 320k"));
        }
        Ok(MusicUrlResponse {
            url: url.unwrap_or_else(|| format!("https://audio.invalid/{}.mp3", request.track.key)),
            quality: None,
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    run_source(env!("CARGO_PKG_VERSION"), DemoSource::default()).await
}
