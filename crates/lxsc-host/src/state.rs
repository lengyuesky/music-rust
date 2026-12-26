//! 宿主共享服务的唯一登记与装配位置，路由只持有轻量的状态句柄。

use std::{ops::Deref, sync::Arc};

#[cfg(test)]
use std::path::Path;

use crate::plugins::store::PluginStore;
#[cfg(test)]
use crate::plugins::supervisor::PluginTiming;
use crate::{
    auth::AuthService, backup::BackupService, catalog::Catalog, config::Config,
    coverart::CoverService, db::Db, library::Library, outbound::OutboundClient, playback::Playback,
    plugins::supervisor::Supervisor, router::RequestRegistry, secret::SecretBox,
    settings::SettingsService, sources::Sources, stats::Stats,
};

#[derive(Clone)]
pub(crate) struct AppState(Arc<AppServices>);

// 配置与加密器可能含有凭据，不实现 Debug。
pub(crate) struct AppServices {
    pub(crate) config: Config,
    pub(crate) db: Db,
    // 为其他领域的 secret 字段加解密保留同一个已加载密钥，不重复读 secret.key。
    #[allow(dead_code)]
    pub(crate) secret_box: SecretBox,
    pub(crate) supervisor: Supervisor,
    pub(crate) plugin_store: PluginStore,
    pub(crate) catalog: Catalog,
    pub(crate) requests: RequestRegistry,
    pub(crate) settings: SettingsService,
    pub(crate) auth: AuthService,
    pub(crate) outbound: OutboundClient,
    pub(crate) covers: CoverService,
    pub(crate) library: Library,
    pub(crate) stats: Stats,
    pub(crate) sources: Sources,
    pub(crate) playback: Playback,
    pub(crate) backups: BackupService,
    pub(crate) restart: tokio_util::sync::CancellationToken,
}

impl AppState {
    pub(crate) async fn new(
        config: Config,
        db: Db,
        secret_box: SecretBox,
        supervisor: Supervisor,
        requests: RequestRegistry,
    ) -> anyhow::Result<Self> {
        let settings =
            SettingsService::load(db.clone(), supervisor.clone(), config.proxy.clone()).await?;
        let auth = AuthService::new(db.clone(), secret_box.clone());
        let outbound = OutboundClient::new(&config, settings.clone());
        let plugin_store = PluginStore::new(
            &config,
            db.clone(),
            supervisor.clone(),
            outbound.clone(),
            settings.clone(),
        )
        .await?;
        let sources = Sources::new(
            db.clone(),
            secret_box.clone(),
            supervisor.clone(),
            outbound.clone(),
        )
        .await?;
        let catalog = Catalog::new(
            db.clone(),
            supervisor.clone(),
            settings.clone(),
            Arc::new(outbound.clone()),
            Arc::new(sources.clone()),
        );
        let playback = Playback::new(
            db.clone(),
            catalog.clone(),
            sources.clone(),
            outbound.clone(),
            settings.clone(),
        );
        let covers = CoverService::new(&config, db.clone(), outbound.clone());
        let library = Library::new(db.clone(), auth.clone(), catalog.clone(), settings.clone());
        let stats = Stats::new(db.clone(), auth.clone(), catalog.clone());
        let restart = tokio_util::sync::CancellationToken::new();
        let backups = BackupService::new(
            &config,
            db.clone(),
            secret_box.clone(),
            outbound.clone(),
            restart.clone(),
        )
        .await?;
        Ok(Self(Arc::new(AppServices {
            config,
            db,
            secret_box,
            supervisor,
            plugin_store,
            catalog,
            requests,
            settings,
            auth,
            outbound,
            covers,
            library,
            stats,
            sources,
            playback,
            backups,
            restart,
        })))
    }

    /// 离线领域测试替换音源调用接缝，仍复用相同曲库、票据服务与 Web/媒体路由。
    #[cfg(test)]
    pub(crate) fn with_sources_for_test(&self, sources: Sources) -> Self {
        self.catalog.set_source_metadata(Arc::new(sources.clone()));
        let playback = Playback::new(
            self.db.clone(),
            self.catalog.clone(),
            sources.clone(),
            self.outbound.clone(),
            self.settings.clone(),
        );
        Self(Arc::new(AppServices {
            config: self.config.clone(),
            db: self.db.clone(),
            secret_box: self.secret_box.clone(),
            supervisor: self.supervisor.clone(),
            plugin_store: self.plugin_store.clone(),
            catalog: self.catalog.clone(),
            requests: self.requests.clone(),
            settings: self.settings.clone(),
            auth: self.auth.clone(),
            outbound: self.outbound.clone(),
            covers: self.covers.clone(),
            library: self.library.clone(),
            stats: self.stats.clone(),
            sources,
            playback,
            backups: self.backups.clone(),
            restart: self.restart.clone(),
        }))
    }

    /// 为领域单元测试装配核心服务与管理员，不监听 HTTP，也不启动插件。
    #[cfg(test)]
    pub(crate) async fn for_test(data_dir: &Path) -> Self {
        let config = Config {
            data_dir: data_dir.to_owned(),
            admin_password: "test-admin-password".into(),
            ..Config::default()
        };
        let db = Db::open(data_dir).await.unwrap();
        let secret_box = SecretBox::load(data_dir, config.secret_key.as_deref()).unwrap();
        db.bootstrap_admin(&config.admin_user, &config.admin_password, &secret_box)
            .await
            .unwrap();
        let supervisor = Supervisor::new(
            db.clone(),
            secret_box.clone(),
            data_dir.join("run"),
            config.proxy.clone(),
            config.log_level.clone(),
            PluginTiming::default(),
        );
        Self::new(
            config,
            db,
            secret_box,
            supervisor,
            RequestRegistry::default(),
        )
        .await
        .unwrap()
    }
}

impl Deref for AppState {
    type Target = AppServices;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn state_clones_share_services_without_starting_plugins() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let state = AppState::for_test(dir.path()).await;
        let cloned = state.clone();
        assert!(Arc::ptr_eq(&state.0, &cloned.0));
        assert_eq!(state.config.data_dir.as_path(), dir.path());
        cloned.db.set_setting("shared", "value").await?;
        assert_eq!(state.db.setting("shared").await?.as_deref(), Some("value"));
        let encrypted = state.secret_box.encrypt("测试口令")?;
        assert_eq!(cloned.secret_box.decrypt(&encrypted)?, "测试口令");
        state
            .db
            .main_read(|conn| {
                let users: u32 =
                    conn.query_row("SELECT count(*) FROM users", [], |row| row.get(0))?;
                assert_eq!(users, 1);
                Ok(())
            })
            .await?;
        Ok(())
    }
}
