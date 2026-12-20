//! 音源插件与实例的恢复、重启及生命周期切换。

use super::*;

impl Sources {
    #[cfg(test)]
    pub(crate) async fn ensure_ready(&self) {
        self.reconcile().await;
    }
    pub(crate) async fn ensure_instance(&self, id: &str) -> Result<(), SourceError> {
        self.reload_instance(id, None).await.map(|_| ())
    }
    fn action_ready(&self, platform: &str, action: SourceAction) -> bool {
        self.0.loaded.read().unwrap().values().any(|loaded| {
            loaded.record.enabled
                && loaded
                    .record
                    .capabilities
                    .iter()
                    .any(|cap| cap.platform == platform && cap.actions.contains(&action))
                && self
                    .0
                    .backend
                    .plugin(&loaded.record.plugin_id)
                    .is_some_and(|plugin| {
                        plugin.enabled
                            && plugin.state == PluginState::Ready
                            && plugin.epoch == loaded.epoch
                    })
        })
    }
    pub(crate) async fn ensure_platform(&self, platform: &str) {
        self.ensure_action(platform, SourceAction::MusicUrl).await;
    }
    pub(super) async fn ensure_action(&self, platform: &str, action: SourceAction) {
        if self.action_ready(platform, action) || self.0.stop.is_cancelled() {
            return;
        }
        let mut changed = self.subscribe();
        let service = self.clone();
        let mut recovery = self.0.tasks.spawn(async move {
            service.reconcile().await;
        });
        loop {
            if self.action_ready(platform, action) {
                return;
            }
            tokio::select! {
                biased;
                () = self.0.stop.cancelled() => return,
                _ = &mut recovery => return,
                result = changed.changed() => { if result.is_err() { return; } },
            }
        }
    }
    pub(super) async fn reconcile(&self) {
        let plugins = self.0.backend.plugins();
        let missing: Vec<_> = self
            .0
            .records
            .read()
            .unwrap()
            .values()
            .filter(|record| {
                !plugins
                    .iter()
                    .any(|plugin| plugin.manifest.id == record.plugin_id)
            })
            .map(|record| record.plugin_id.clone())
            .collect();
        for plugin in missing {
            self.plugin_removed(&plugin);
        }
        futures_util::stream::iter(plugins)
            .for_each_concurrent(4, |plugin| async move {
                if plugin.enabled && plugin.state == PluginState::Ready {
                    let _ = self.reload_plugin(&plugin.manifest.id).await;
                } else {
                    self.plugin_stopped(&plugin.manifest.id).await;
                }
            })
            .await;
    }
    pub(super) async fn reload_plugin(&self, id: &str) -> Result<(), SourceError> {
        let plugin = self.plugin(id)?;
        if !plugin.enabled || plugin.state != PluginState::Ready {
            return Ok(());
        }
        // Ready 以数据库补齐快照；历史 Removed/漏通知不能让已配实例永久消失。
        for stored in self
            .0
            .db
            .source_instances_for_plugin(id)
            .await
            .map_err(SourceError::database)?
        {
            let gate = self.operation(&stored.id);
            let _gate = gate.lock().await;
            if self.0.records.read().unwrap().contains_key(&stored.id) {
                continue;
            }
            // 等待实例锁期间可能已被删除，不能把陈旧查询结果重新放回内存。
            let Some(record) = self
                .0
                .db
                .source_instance(&stored.id)
                .await
                .map_err(SourceError::database)?
            else {
                continue;
            };
            self.0
                .scheduler
                .lock()
                .unwrap()
                .register(&record.id, &record.fingerprint);
            self.0
                .records
                .write()
                .unwrap()
                .insert(record.id.clone(), record);
            self.changed();
        }
        if plugin.manifest.source.as_ref().unwrap().instances == InstanceMode::Single
            && !self
                .0
                .records
                .read()
                .unwrap()
                .values()
                .any(|r| r.plugin_id == id)
        {
            let input = CreateInstance {
                plugin_id: id.into(),
                name: String::new(),
                enabled: true,
                payload_b64: None,
                fields: Settings::new(),
                url: None,
                auto_update: false,
                role: None,
                tier: None,
                dispatch: None,
            };
            let service = self.clone();
            if let Err(error) = self
                .0
                .tasks
                .spawn(async move { service.create_inner(input, true).await })
                .await
                .map_err(|_| SourceError::new(ErrorCode::Internal, "自动实例创建任务异常结束"))?
                && error.0.code != ErrorCode::Conflict
            {
                return Err(error);
            }
        }
        let ids: Vec<_> = self
            .0
            .records
            .read()
            .unwrap()
            .values()
            .filter(|r| r.plugin_id == id && r.enabled)
            .map(|r| r.id.clone())
            .collect();
        futures_util::stream::iter(ids)
            .for_each_concurrent(4, |id| async move {
                if !self.0.stop.is_cancelled() {
                    let _ = self.reload_instance(&id, None).await;
                }
            })
            .await;
        Ok(())
    }
    pub(super) async fn reload_instance(
        &self,
        id: &str,
        missing: Option<&str>,
    ) -> Result<Arc<Loaded>, SourceError> {
        let record = self.record(id)?;
        let plugin = self.plugin(&record.plugin_id)?;
        if !record.enabled || !plugin.enabled || plugin.state != PluginState::Ready {
            return Err(SourceError::unavailable());
        }
        if let Some(old) = self.0.loaded.read().unwrap().get(id).cloned()
            && old.epoch == plugin.epoch
            && old.record.fingerprint == record.fingerprint
            && missing.is_none_or(|handle| handle != old.handle)
        {
            return Ok(old);
        }
        if record.state == "unconfigured"
            && !self.configured(&record, &plugin, &self.plaintext(&record, &plugin)?)
        {
            return Err(SourceError::unavailable());
        }
        // 提交不随外层等待者取消：DB 提交、指针发布和卸载必须完整执行。
        let service = self.clone();
        let id = id.to_owned();
        let missing = missing.map(str::to_owned);
        self.0
            .tasks
            .spawn(async move { service.reload_instance_inner(&id, missing.as_deref()).await })
            .await
            .map_err(|_| SourceError::new(ErrorCode::Internal, "实例恢复任务异常结束"))?
    }
    pub(super) async fn reload_instance_inner(
        &self,
        id: &str,
        missing: Option<&str>,
    ) -> Result<Arc<Loaded>, SourceError> {
        let gate = self.operation(id);
        let _gate = gate.lock().await;
        let mut record = self.record(id)?;
        let plugin = self.plugin(&record.plugin_id)?;
        if !record.enabled || !plugin.enabled || plugin.state != PluginState::Ready {
            return Err(SourceError::unavailable());
        }
        if let Some(old) = self.0.loaded.read().unwrap().get(id).cloned()
            && old.epoch == plugin.epoch
            && old.record.fingerprint == record.fingerprint
            && missing.is_none_or(|handle| handle != old.handle)
        {
            return Ok(old);
        }
        let expected = record.updated_at;
        let name_update = NameUpdate::for_reload(&record, &plugin);
        record.updated_at = now_ms().max(expected.saturating_add(1));
        if let Err(error) = self
            .commit(
                record.clone(),
                Some(expected),
                &plugin,
                missing.is_some(),
                name_update,
            )
            .await
        {
            if self.0.loaded.read().unwrap().get(id).is_none() {
                record.state = "load_failed".into();
                record.error = Some("实例装载失败，请检查内容与字段".into());
                let _ = self
                    .save_record(
                        record,
                        Some(expected),
                        plugin.manifest.source.as_ref().unwrap().instances == InstanceMode::Single,
                    )
                    .await;
            }
            return Err(error);
        }
        self.0
            .loaded
            .read()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(SourceError::unavailable)
    }
    pub(super) async fn plugin_stopped(&self, plugin: &str) {
        // 队列里的旧停止事件不能清掉已经恢复的进程；重核对当前监管状态。
        if self
            .0
            .backend
            .plugin(plugin)
            .is_some_and(|p| p.enabled && p.state == PluginState::Ready)
        {
            return;
        }
        self.0
            .loaded
            .write()
            .unwrap()
            .retain(|_, r| r.record.plugin_id != plugin);
        self.changed();
        let ids: Vec<_> = self
            .0
            .records
            .read()
            .unwrap()
            .values()
            .filter(|record| record.plugin_id == plugin && record.state == "ready")
            .map(|record| record.id.clone())
            .collect();
        for id in ids {
            let gate = self.operation(&id);
            let _gate = gate.lock().await;
            if self
                .0
                .backend
                .plugin(plugin)
                .is_some_and(|view| view.enabled && view.state == PluginState::Ready)
            {
                return;
            }
            let Ok(mut record) = self.record(&id) else {
                continue;
            };
            if record.state != "ready" {
                continue;
            }
            let expected = record.updated_at;
            record.state = "waiting_plugin".into();
            record.updated_at = now_ms().max(expected.saturating_add(1));
            let _ = self.save_record(record, Some(expected), false).await;
        }
    }
    pub(super) fn plugin_removed(&self, plugin: &str) {
        // Removed 不删除库或目录；store 层完成卸载后，外键级联会清理实例与调度。
        if self.0.backend.plugin(plugin).is_some() {
            return;
        }
        let ids: Vec<_> = self
            .0
            .records
            .read()
            .unwrap()
            .values()
            .filter(|record| record.plugin_id == plugin)
            .map(|record| record.id.clone())
            .collect();
        self.0
            .loaded
            .write()
            .unwrap()
            .retain(|_, loaded| loaded.record.plugin_id != plugin);
        self.0
            .records
            .write()
            .unwrap()
            .retain(|_, record| record.plugin_id != plugin);
        for id in ids {
            self.0.scheduler.lock().unwrap().forget(&id);
            self.0.statistics.lock().unwrap().remove(&id);
        }
        self.changed();
    }
}
