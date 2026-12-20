//! 音源实例创建、更新、删除与验证后提交。

use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use tokio::time::Duration;

use super::*;

impl Sources {
    pub(crate) async fn create(&self, input: CreateInstance) -> Result<SourceView, SourceError> {
        let service = self.clone();
        self.0
            .tasks
            .spawn(async move { service.create_inner(input, false).await })
            .await
            .map_err(|_| SourceError::new(ErrorCode::Internal, "音源创建任务异常结束"))?
    }
    pub(super) async fn create_inner(
        &self,
        input: CreateInstance,
        draft: bool,
    ) -> Result<SourceView, SourceError> {
        if self.0.stop.is_cancelled() {
            return Err(SourceError::unavailable());
        }
        let gate = self.operation(&format!("plugin/{}", input.plugin_id));
        let _gate = gate.lock().await;
        let plugin = self.plugin(&input.plugin_id)?;
        let source = plugin.manifest.source.as_ref().unwrap();
        if source.instances == InstanceMode::Single
            && self
                .0
                .records
                .read()
                .unwrap()
                .values()
                .any(|r| r.plugin_id == input.plugin_id)
        {
            return Err(SourceError::conflict());
        }
        let fields = encrypt_fields(&source.instance.fields, &input.fields, &self.0.secret_box)
            .map_err(|_| SourceError::bad_request("实例字段类型、选项或键不符合清单"))?;
        let base_tier = dispatch_tier(input.tier)?.unwrap_or(MIN_TIER);
        let base_role = input.role.and_then(|role| role_override(role, &plugin));
        let default_slot = input.dispatch.as_ref().and_then(|d| d.default.as_ref());
        let tx_slot = input.dispatch.as_ref().and_then(|d| d.tx.as_ref());
        let dispatch_enabled = default_slot.and_then(|s| s.enabled).unwrap_or(true);
        let role = match default_slot.and_then(|s| s.role) {
            Some(role) => role_override(role, &plugin),
            None => base_role,
        };
        let tier = dispatch_tier(default_slot.and_then(|s| s.tier))?.unwrap_or(base_tier);
        let tx_enabled = tx_slot.and_then(|s| s.enabled).unwrap_or(true);
        let tx_role = match tx_slot.and_then(|s| s.role) {
            Some(role) => role_override(role, &plugin),
            None => role,
        };
        let tx_tier = dispatch_tier(tx_slot.and_then(|s| s.tier))?.unwrap_or(tier);
        let url = updates::address(input.url.as_deref())?;
        updates::validate_import(&source.instance, url.as_deref(), input.auto_update)?;
        if input.payload_b64.is_some() && url.is_some() {
            return Err(SourceError::bad_request(
                "payloadB64 与 URL 导入不能同时提交",
            ));
        }
        let payload = if let Some(url) = &url {
            Some(self.download_payload(url, &source.instance).await?)
        } else {
            decode_payload(input.payload_b64.as_deref(), &source.instance, draft)?
        };
        let name = clean_optional_name(&input.name);
        let name_update = if name.is_none() {
            NameUpdate::Automatic
        } else {
            NameUpdate::Preserve
        };
        let now = self.next_created_at();
        let mut record = SourceInstance {
            id: format!("src-{}", random_token(12)),
            plugin_id: input.plugin_id,
            name: name.unwrap_or_else(|| plugin.manifest.name.clone()),
            enabled: input.enabled,
            payload,
            fields,
            fingerprint: String::new(),
            meta: Default::default(),
            capabilities: vec![],
            state: "unconfigured".into(),
            error: None,
            url,
            auto_update: input.auto_update,
            last_checked_at: None,
            update_result: None,
            update_error: None,
            retry_at: None,
            update_slot: 0,
            update_attempts: 0,
            role,
            tier,
            dispatch_enabled,
            tx_enabled,
            tx_role,
            tx_tier,
            created_at: now,
            updated_at: now,
        };
        if record.url.is_some() {
            record.last_checked_at = Some(now);
            record.update_result = Some("updated".into());
            record.update_slot = updates::plan_slot(now);
            record.update_attempts = 1;
        }
        record.fingerprint = self.fingerprint(&record, &plugin)?;
        let value = self
            .commit(record, None, &plugin, false, name_update)
            .await?;
        self.redact(&value)
    }

    pub(crate) async fn update(
        &self,
        id: &str,
        patch: InstancePatch,
    ) -> Result<SourceView, SourceError> {
        let service = self.clone();
        let id = id.to_owned();
        self.0
            .tasks
            .spawn(async move { service.update_inner(&id, patch).await })
            .await
            .map_err(|_| SourceError::new(ErrorCode::Internal, "音源更新任务异常结束"))?
    }
    async fn update_inner(
        &self,
        id: &str,
        patch: InstancePatch,
    ) -> Result<SourceView, SourceError> {
        let gate = self.operation(id);
        let _gate = gate.lock().await;
        let mut record = self.record(id)?;
        let expected = record.updated_at;
        let tier = dispatch_tier(patch.tier)?;
        let default_slot = patch.dispatch.as_ref().and_then(|d| d.default.as_ref());
        let tx_slot = patch.dispatch.as_ref().and_then(|d| d.tx.as_ref());
        let default_tier = dispatch_tier(default_slot.and_then(|s| s.tier))?;
        let tx_tier = dispatch_tier(tx_slot.and_then(|s| s.tier))?;
        if record.update_result.as_deref() == Some("checking") {
            record.update_result = Some("cancelled".into());
            record.update_error = None;
            record.retry_at = None;
        }
        let plugin = self.plugin(&record.plugin_id)?;
        let source = plugin.manifest.source.as_ref().unwrap();
        if let Some(role) = patch.role {
            record.role = role_override(role, &plugin);
        }
        if let Some(tier) = tier {
            record.tier = tier;
        }
        if let Some(slot) = default_slot {
            if let Some(enabled) = slot.enabled {
                record.dispatch_enabled = enabled;
            }
            if let Some(role) = slot.role {
                record.role = role_override(role, &plugin);
            }
            if let Some(tier) = default_tier {
                record.tier = tier;
            }
        }
        if let Some(slot) = tx_slot {
            if let Some(enabled) = slot.enabled {
                record.tx_enabled = enabled;
            }
            if let Some(role) = slot.role {
                record.tx_role = role_override(role, &plugin);
            }
            if let Some(tier) = tx_tier {
                record.tx_tier = tier;
            }
        }
        if patch.dispatch_only() {
            // 调度设置只影响宿主选源顺序：不装载、不验证主体，内容指纹与评分保持不变。
            record.updated_at = now_ms().max(expected.saturating_add(1));
            self.save_record(
                record.clone(),
                Some(expected),
                source.instances == InstanceMode::Single,
            )
            .await?;
            return self.redact(&record);
        }
        // 根据更新前的名称与元数据判断，不能把本次显式提交的别名误当作自动名称。
        let mut name_update = NameUpdate::for_reload(&record, &plugin);
        let submitted_url = patch
            .url
            .as_deref()
            .map(|url| updates::address(Some(url)))
            .transpose()?;
        if patch.payload_b64.is_some() && submitted_url.as_ref().is_some_and(Option::is_some) {
            return Err(SourceError::bad_request(
                "payloadB64 与 URL 导入不能同时提交",
            ));
        }
        let import_first_payload =
            record.payload.is_none() && submitted_url.as_ref().is_some_and(Option::is_some);
        let encrypted = encrypt_fields(&source.instance.fields, &patch.fields, &self.0.secret_box)
            .map_err(|_| SourceError::bad_request("实例字段类型、选项或键不符合清单"))?;
        for (key, value) in patch.fields {
            if value.is_null() {
                record.fields.remove(&key);
            } else {
                record.fields.insert(key.clone(), encrypted[&key].clone());
            }
        }
        if let Some(raw) = patch.name {
            let name = clean_optional_name(&raw);
            name_update = if name.is_none() {
                NameUpdate::Automatic
            } else {
                NameUpdate::Preserve
            };
            record.name = name.unwrap_or_else(|| plugin.manifest.name.clone());
        }
        if let Some(enabled) = patch.enabled {
            record.enabled = enabled;
        }
        if let Some(payload) = patch.payload_b64 {
            record.payload = decode_payload(Some(&payload), &source.instance, false)?;
        }
        if let Some(next) = submitted_url {
            if next != record.url {
                record.update_slot = 0;
                record.update_attempts = 0;
                record.retry_at = None;
                record.last_checked_at = None;
                record.update_result = None;
                record.update_error = None;
            }
            record.url = next;
        }
        if let Some(auto) = patch.auto_update {
            record.auto_update = auto;
        }
        updates::validate_import(&source.instance, record.url.as_deref(), record.auto_update)?;
        if import_first_payload {
            let url = record.url.as_deref().expect("首配已校验非空 URL");
            record.payload = Some(self.download_payload(url, &source.instance).await?);
            let now = now_ms();
            record.last_checked_at = Some(now);
            record.update_result = Some("updated".into());
            record.update_error = None;
            record.retry_at = None;
            record.update_slot = updates::plan_slot(now);
            record.update_attempts = 1;
        }
        record.fingerprint = self.fingerprint(&record, &plugin)?;
        record.updated_at = now_ms().max(expected.saturating_add(1));
        match self
            .commit(record, Some(expected), &plugin, false, name_update)
            .await
        {
            Ok(value) => self.redact(&value),
            Err(error)
                if matches!(
                    error.0.code,
                    ErrorCode::LoadFailed | ErrorCode::InvalidResponse
                ) =>
            {
                // 只记固定诊断，旧内容、旧能力和旧句柄不动。
                let mut old = self.record(id)?;
                old.error = Some("新内容装载失败，旧内容已保留".into());
                old.updated_at = now_ms().max(old.updated_at.saturating_add(1));
                self.save_record(
                    old,
                    Some(expected),
                    source.instances == InstanceMode::Single,
                )
                .await?;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn delete(&self, id: &str) -> Result<(), SourceError> {
        let service = self.clone();
        let id = id.to_owned();
        self.0
            .tasks
            .spawn(async move {
                let gate = service.operation(&id);
                let _gate = gate.lock().await;
                service.record(&id)?;
                if !service
                    .0
                    .db
                    .delete_source_instance(&id)
                    .await
                    .map_err(SourceError::database)?
                {
                    return Err(SourceError::conflict());
                }
                service.0.records.write().unwrap().remove(&id);
                service.0.scheduler.lock().unwrap().forget(&id);
                service.0.statistics.lock().unwrap().remove(&id);
                let old = service.0.loaded.write().unwrap().remove(&id);
                service.changed();
                if let Some(old) = old {
                    service.unload(&old).await;
                }
                Ok(())
            })
            .await
            .map_err(|_| SourceError::new(ErrorCode::Internal, "音源删除任务异常结束"))?
    }

    pub(super) fn plaintext(
        &self,
        r: &SourceInstance,
        plugin: &PluginView,
    ) -> Result<Settings, SourceError> {
        decrypt_fields(
            &plugin.manifest.source.as_ref().unwrap().instance.fields,
            &r.fields,
            &self.0.secret_box,
        )
        .map_err(|_| SourceError::new(ErrorCode::LoadFailed, "实例字段解密失败，请重新保存字段"))
    }
    pub(super) fn fingerprint(
        &self,
        r: &SourceInstance,
        plugin: &PluginView,
    ) -> Result<String, SourceError> {
        let fields = self.plaintext(r, plugin)?;
        let bytes = serde_json::to_vec(&fields).expect("字段对象可序列化");
        let mut hash = Sha256::new();
        let payload = r.payload.as_deref().unwrap_or_default();
        hash.update((payload.len() as u64).to_be_bytes());
        hash.update(payload);
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
        Ok(hex::encode(hash.finalize()))
    }
    pub(super) fn configured(
        &self,
        r: &SourceInstance,
        plugin: &PluginView,
        fields: &Settings,
    ) -> bool {
        let spec = &plugin.manifest.source.as_ref().unwrap().instance;
        (spec.payload.is_none() || r.payload.as_ref().is_some_and(|p| !p.is_empty()))
            && spec.fields.iter().filter(|f| f.required).all(|f| {
                fields.get(&f.key).is_some_and(|v| {
                    !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty())
                })
            })
    }

    /// 装载候选成功后才落库/切指针；失败或原进程变化时只卸载候选。
    pub(super) async fn commit(
        &self,
        mut record: SourceInstance,
        expected: Option<i64>,
        plugin: &PluginView,
        force: bool,
        name_update: NameUpdate,
    ) -> Result<SourceInstance, SourceError> {
        if self.0.stop.is_cancelled() {
            return Err(SourceError::unavailable());
        }
        record.name = clean_name(&record.name)?;
        let plaintext = self.plaintext(&record, plugin)?;
        let old = self.0.loaded.read().unwrap().get(&record.id).cloned();
        let mut prepared = None;
        record.error = None;
        if !self.configured(&record, plugin, &plaintext) {
            record.state = if record.enabled {
                "unconfigured"
            } else {
                "disabled"
            }
            .into();
        } else if !plugin.enabled || plugin.state != PluginState::Ready {
            if old
                .as_ref()
                .is_some_and(|loaded| loaded.record.fingerprint != record.fingerprint)
            {
                return Err(SourceError::unavailable());
            }
            record.state = if record.enabled {
                "waiting_plugin"
            } else {
                "disabled"
            }
            .into();
        } else if !force
            && (old.as_ref().is_some_and(|old| {
                old.record.fingerprint == record.fingerprint && old.epoch == plugin.epoch
            }) || (!record.enabled
                && self
                    .0
                    .records
                    .read()
                    .unwrap()
                    .get(&record.id)
                    .is_some_and(|previous| previous.fingerprint == record.fingerprint)))
        {
            record.state = if record.enabled { "ready" } else { "disabled" }.into();
        } else {
            let handle = random_token(24);
            let input = LoadInstanceRequest {
                payload_b64: record.payload.as_ref().map(|p| STANDARD.encode(p)),
                fields: plaintext.clone(),
            };
            input
                .validate_payload(&plugin.manifest.source.as_ref().unwrap().instance)
                .map_err(|_| SourceError::new(ErrorCode::LoadFailed, "实例主体不符合清单"))?;
            let response = match tokio::time::timeout(
                Duration::from_secs(15),
                self.0.backend.load(&record.plugin_id, &handle, &input),
            )
            .await
            {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    self.unload_handle(&record.plugin_id, plugin.epoch, &handle)
                        .await;
                    return Err(error);
                }
                Err(_) => {
                    self.unload_handle(&record.plugin_id, plugin.epoch, &handle)
                        .await;
                    return Err(SourceError::new(ErrorCode::Timeout, "音源装载超时"));
                }
            };
            if let Err(error) = validate_loaded(&response) {
                self.unload_handle(&record.plugin_id, plugin.epoch, &handle)
                    .await;
                return Err(error);
            }
            if self.0.backend.plugin(&record.plugin_id).is_none_or(|now| {
                !now.enabled || now.state != PluginState::Ready || now.epoch != plugin.epoch
            }) {
                self.unload_handle(&record.plugin_id, plugin.epoch, &handle)
                    .await;
                return Err(SourceError::conflict());
            }
            record.meta = response.meta;
            record.capabilities = response.capabilities;
            record.state = if record.enabled { "ready" } else { "disabled" }.into();
            prepared = Some(handle);
        }
        // 包括未重装时沿用的元数据，也须先脱敏再用于自动命名；运行快照使用最终名称。
        redact_meta(
            &mut record.meta,
            &plaintext,
            &plugin.manifest.source.as_ref().unwrap().instance.fields,
        );
        if (name_update == NameUpdate::Automatic
            || (name_update == NameUpdate::OnLoad && prepared.is_some()))
            && let Some(name) = record.meta.name.as_deref().and_then(clean_optional_name)
        {
            record.name = name;
        }
        let mut prepared = prepared.map(|handle| {
            Arc::new(Loaded {
                handle,
                epoch: plugin.epoch,
                record: record.clone(),
                plaintext,
            })
        });
        if let Err(error) = self
            .save_record(
                record.clone(),
                expected,
                plugin.manifest.source.as_ref().unwrap().instances == InstanceMode::Single,
            )
            .await
        {
            if let Some(new) = prepared {
                self.unload(&new).await;
            }
            return Err(error);
        }
        let old = if record.state == "ready" {
            prepared.take().and_then(|new| {
                self.0
                    .loaded
                    .write()
                    .unwrap()
                    .insert(record.id.clone(), new)
            })
        } else {
            self.0.loaded.write().unwrap().remove(&record.id)
        };
        if let Some(new) = prepared {
            self.unload(&new).await;
        }
        if let Some(old) = old {
            self.unload(&old).await;
        }
        self.changed();
        Ok(record)
    }
    pub(super) async fn save_record(
        &self,
        r: SourceInstance,
        expected: Option<i64>,
        single: bool,
    ) -> Result<(), SourceError> {
        if !self
            .0
            .db
            .save_source_instance(r.clone(), expected, single)
            .await
            .map_err(SourceError::database)?
        {
            return Err(SourceError::conflict());
        }
        if self.0.backend.plugin(&r.plugin_id).is_none() {
            return Err(SourceError::conflict());
        }
        // 生效角色可随时被管理员切换，所有实例都登记内容指纹；评分只由 normal 调用写入，
        // fallback 期间不产生调度样本，切回 normal 时沿用（并按时间窗淘汰）原有评分。
        self.0
            .scheduler
            .lock()
            .unwrap()
            .register(&r.id, &r.fingerprint);
        self.0.records.write().unwrap().insert(r.id.clone(), r);
        self.changed();
        Ok(())
    }
    async fn unload(&self, loaded: &Loaded) {
        self.unload_handle(&loaded.record.plugin_id, loaded.epoch, &loaded.handle)
            .await;
    }
    async fn unload_handle(&self, plugin: &str, epoch: Option<u64>, handle: &str) {
        if self
            .0
            .backend
            .plugin(plugin)
            .is_some_and(|view| view.state == PluginState::Ready && view.epoch == epoch)
        {
            let _ = tokio::time::timeout(
                Duration::from_secs(8),
                self.0.backend.unload(plugin, handle),
            )
            .await;
        }
    }
}
