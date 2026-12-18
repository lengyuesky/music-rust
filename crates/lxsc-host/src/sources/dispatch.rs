//! 音源候选排序、调度记录与歌词、封面元数据调用。

use super::*;

impl Sources {
    pub(crate) fn candidates(
        &self,
        platform: &str,
        action: SourceAction,
        role: SourceRole,
    ) -> Vec<Candidate> {
        let plugins = self.0.backend.plugins();
        let mut candidates: Vec<_> = self
            .0
            .records
            .read()
            .unwrap()
            .values()
            .filter(|r| r.enabled && r.state == "ready")
            .filter_map(|r| {
                let plugin = plugins.iter().find(|p| {
                    p.manifest.id == r.plugin_id
                        && p.enabled
                        && p.state == PluginState::Ready
                        && p.manifest.source.as_ref().is_some_and(|s| {
                            // 管理员覆盖的角色优先，否则跟随插件清单。
                            r.role.unwrap_or(s.role) == role
                        })
                })?;
                let candidate = Candidate {
                    id: r.id.clone(),
                    plugin_id: plugin.manifest.id.clone(),
                    name: r.name.clone(),
                    fingerprint: r.fingerprint.clone(),
                    role,
                    tier: r.tier,
                    capabilities: r.capabilities.clone(),
                    created_at: r.created_at,
                };
                candidate.supports(platform, action).then_some(candidate)
            })
            .collect();
        let now = now_ms();
        let action = action_name(action);
        let mut scheduler = self.0.scheduler.lock().unwrap();
        let mut ranked: Vec<_> = candidates
            .drain(..)
            .map(|c| {
                let (mut score, mut cooling) = if role == SourceRole::Normal {
                    scheduler.rank(&c.id, platform, action, now)
                } else {
                    (0.0, false)
                };
                if action == "musicUrl" && role == SourceRole::Normal {
                    let media = scheduler.rank(&c.id, platform, "media", now);
                    score += media.0;
                    cooling |= media.1;
                }
                (c, score, cooling)
            })
            .collect();
        // 管理员层级优先；同层内冷却排后，再按评分、创建顺序。
        ranked.sort_by(|a, b| {
            a.0.tier
                .cmp(&b.0.tier)
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| a.0.created_at.cmp(&b.0.created_at))
                .then_with(|| a.0.id.cmp(&b.0.id))
        });
        ranked.into_iter().map(|r| r.0).collect()
    }
    pub(crate) fn can_call(&self, candidate: &Candidate, platform: &str) -> bool {
        candidate.role == SourceRole::Fallback
            || self
                .0
                .scheduler
                .lock()
                .unwrap()
                .can_call(&candidate.id, platform, now_ms())
    }

    #[cfg(test)]
    pub(crate) async fn music_url(
        &self,
        candidate: &Candidate,
        track: &Track,
        quality: Quality,
    ) -> Result<MusicUrlResponse, SourceError> {
        self.music_url_for(candidate, track, quality, quality).await
    }
    pub(crate) async fn music_url_for(
        &self,
        candidate: &Candidate,
        track: &Track,
        quality: Quality,
        requested: Quality,
    ) -> Result<MusicUrlResponse, SourceError> {
        if !self.can_call(candidate, &track.platform) {
            return Err(SourceError::unavailable());
        }
        let mut guard = self
            .statistics(&candidate.id)
            .begin(track, "musicUrl", Some(requested));
        let started = Instant::now();
        let result = self
            .music_url_inner(candidate, track, quality, Some(&mut guard))
            .await;
        guard.finish(
            result.as_ref().err().map(|e| e.0.code.as_str()),
            result.as_ref().ok().map(|r| r.quality.unwrap_or(quality)),
        );
        self.record_action(
            candidate,
            &track.platform,
            "musicUrl",
            &result,
            result
                .as_ref()
                .is_ok_and(|r| r.quality.unwrap_or(quality).rank() < requested.rank()),
            started.elapsed(),
        );
        result
    }
    pub(crate) async fn music_url_for_prefetch(
        &self,
        candidate: &Candidate,
        track: &Track,
        quality: Quality,
        requested: Quality,
    ) -> Result<MusicUrlResponse, SourceError> {
        if !self.can_call(candidate, &track.platform) {
            return Err(SourceError::unavailable());
        }
        let _ = requested;
        self.music_url_inner(candidate, track, quality, None).await
    }
    pub(super) fn record_action<T>(
        &self,
        candidate: &Candidate,
        platform: &str,
        action: &str,
        result: &Result<T, SourceError>,
        downgraded: bool,
        elapsed: Duration,
    ) {
        if candidate.role != SourceRole::Normal {
            return;
        }
        let mut scheduler = self.0.scheduler.lock().unwrap();
        let now = now_ms();
        scheduler.record(
            &candidate.id,
            platform,
            action,
            &candidate.fingerprint,
            result
                .as_ref()
                .map_or_else(|error| error.outcome(), |_| Outcome::Success),
            downgraded,
            elapsed.as_millis().min(i64::MAX as u128) as i64,
            now,
        );
        if !result.as_ref().is_err_and(|error| {
            matches!(
                error.0.code,
                ErrorCode::Busy | ErrorCode::Unavailable | ErrorCode::Conflict
            )
        }) {
            scheduler.heard(
                &candidate.id,
                platform,
                &candidate.fingerprint,
                result.as_ref().map_or_else(|error| error.1, |_| true),
                now,
            );
        }
        if let Err(error) = result
            && error.0.code == ErrorCode::RateLimited
        {
            scheduler.backoff(
                &candidate.id,
                platform,
                &candidate.fingerprint,
                error.0.retry_after_ms.unwrap_or(5000),
                now,
            );
        }
    }
    async fn music_url_inner(
        &self,
        candidate: &Candidate,
        track: &Track,
        quality: Quality,
        mut guard: Option<&mut statistics::CallGuard>,
    ) -> Result<MusicUrlResponse, SourceError> {
        let mut loaded = self.reload_instance(&candidate.id, None).await?;
        if loaded.record.fingerprint != candidate.fingerprint {
            return Err(SourceError::conflict());
        }
        let input = MusicUrlRequest {
            track: track.clone(),
            quality,
        };
        for retry in 0..=1 {
            if retry != 0
                && let Some(guard) = guard.as_deref_mut()
            {
                guard.retry();
            }
            let result = tokio::time::timeout(
                Duration::from_secs(4),
                self.0
                    .backend
                    .music_url(&candidate.plugin_id, &loaded.handle, &input),
            )
            .await
            .map_err(|_| SourceError::new(ErrorCode::Timeout, "音源取链超时"))
            .and_then(|r| r);
            if retry == 0
                && result
                    .as_ref()
                    .is_err_and(|e| e.0.code == ErrorCode::InstanceNotLoaded)
            {
                loaded = self
                    .reload_instance(&candidate.id, Some(&loaded.handle))
                    .await?;
                if loaded.record.fingerprint != candidate.fingerprint {
                    return Err(SourceError::conflict());
                }
                continue;
            }
            let response = result?;
            response
                .validate()
                .map_err(|_| SourceError::new(ErrorCode::InvalidResponse, "播放地址不符合协议"))?;
            if url_contains_secret(
                &response.url,
                &loaded.plaintext,
                &self
                    .plugin(&candidate.plugin_id)?
                    .manifest
                    .source
                    .as_ref()
                    .unwrap()
                    .instance
                    .fields,
            ) {
                return Err(SourceError::new(
                    ErrorCode::InvalidResponse,
                    "播放地址包含实例密钥，已拒绝交付",
                ));
            }
            return Ok(response);
        }
        unreachable!("取链最多重装后重试一次")
    }

    pub(crate) fn report_media(&self, candidate: &Candidate, platform: &str, ok: bool, ms: i64) {
        if candidate.role == SourceRole::Normal {
            self.0.scheduler.lock().unwrap().record(
                &candidate.id,
                platform,
                "media",
                &candidate.fingerprint,
                if ok {
                    Outcome::Success
                } else {
                    Outcome::StrongFail
                },
                false,
                ms,
                now_ms(),
            );
        }
    }
    pub(crate) fn backoff_media(&self, candidate: &Candidate, platform: &str, delay: u64) {
        if candidate.role == SourceRole::Normal {
            self.0.scheduler.lock().unwrap().backoff(
                &candidate.id,
                platform,
                &candidate.fingerprint,
                delay,
                now_ms(),
            );
        }
    }
    pub(crate) async fn reset_schedule(&self, id: &str) -> Result<(), SourceError> {
        self.record(id)?;
        let _flush = self.0.flush.lock().await;
        self.0.scheduler.lock().unwrap().reset(id);
        self.persist_schedules().await;
        Ok(())
    }
    pub(super) async fn flush_schedules(&self) {
        let _flush = self.0.flush.lock().await;
        self.persist_schedules().await;
    }
    async fn persist_schedules(&self) {
        let values = self.0.scheduler.lock().unwrap().drain_dirty(now_ms());
        for (id, fingerprint, payload) in values {
            let result = match payload {
                Some(payload) => {
                    self.0
                        .db
                        .save_source_schedule(id.clone(), fingerprint, payload)
                        .await
                }
                None => self.0.db.delete_source_schedule(&id).await,
            };
            if result.is_err() {
                self.0.scheduler.lock().unwrap().retry_persist(id);
            }
        }
    }

    async fn metadata(
        &self,
        track: &Track,
        action: SourceAction,
    ) -> Result<Option<Metadata>, PluginError> {
        self.ensure_action(&track.platform, action).await;
        let candidates = [SourceRole::Normal, SourceRole::Fallback]
            .into_iter()
            .flat_map(|role| self.candidates(&track.platform, action, role));
        for candidate in candidates {
            if !self.can_call(&candidate, &track.platform) {
                continue;
            }
            let mut guard = self
                .statistics(&candidate.id)
                .begin(track, action_name(action), None);
            let started = Instant::now();
            let result = self
                .metadata_inner(&candidate, track, action, &mut guard)
                .await;
            guard.finish(result.as_ref().err().map(|e| e.0.code.as_str()), None);
            self.record_action(
                &candidate,
                &track.platform,
                action_name(action),
                &result,
                false,
                started.elapsed(),
            );
            if let Ok(value) = result {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }
    async fn metadata_inner(
        &self,
        c: &Candidate,
        track: &Track,
        action: SourceAction,
        guard: &mut statistics::CallGuard,
    ) -> Result<Metadata, SourceError> {
        let mut loaded = self.reload_instance(&c.id, None).await?;
        if loaded.record.fingerprint != c.fingerprint {
            return Err(SourceError::conflict());
        }
        let input = TrackMediaRequest {
            track: track.clone(),
        };
        for retry in 0..=1 {
            if retry != 0 {
                guard.retry();
            }
            let result = tokio::time::timeout(Duration::from_secs(8), async {
                match action {
                    SourceAction::Lyric => self
                        .0
                        .backend
                        .lyric(&c.plugin_id, &loaded.handle, &input)
                        .await
                        .map(Metadata::Lyric),
                    SourceAction::Pic => self
                        .0
                        .backend
                        .pic(&c.plugin_id, &loaded.handle, &input)
                        .await
                        .map(Metadata::Pic),
                    SourceAction::MusicUrl => Err(SourceError::bad_request("元数据动作无效")),
                }
            })
            .await
            .map_err(|_| SourceError::new(ErrorCode::Timeout, "音源元数据调用超时"))
            .and_then(|result| result);
            if retry == 0
                && result
                    .as_ref()
                    .is_err_and(|e| e.0.code == ErrorCode::InstanceNotLoaded)
            {
                loaded = self.reload_instance(&c.id, Some(&loaded.handle)).await?;
                if loaded.record.fingerprint != c.fingerprint {
                    return Err(SourceError::conflict());
                }
                continue;
            }
            let result = result?;
            match &result {
                Metadata::Lyric(lyrics)
                    if lyrics.lyric.trim().is_empty()
                        && lyrics
                            .lxlyric
                            .as_deref()
                            .is_none_or(|s| s.trim().is_empty()) =>
                {
                    return Err(SourceError::new(ErrorCode::InvalidResponse, "音源歌词为空"));
                }
                Metadata::Lyric(lyrics) => {
                    lyrics.validate().map_err(|_| {
                        SourceError::new(ErrorCode::InvalidResponse, "音源歌词不符合协议")
                    })?;
                }
                Metadata::Pic(url) => {
                    MusicUrlResponse {
                        url: url.clone(),
                        quality: None,
                    }
                    .validate()
                    .map_err(|_| {
                        SourceError::new(ErrorCode::InvalidResponse, "音源封面地址无效")
                    })?;
                    if url_contains_secret(
                        url,
                        &loaded.plaintext,
                        &self
                            .plugin(&c.plugin_id)?
                            .manifest
                            .source
                            .as_ref()
                            .unwrap()
                            .instance
                            .fields,
                    ) {
                        return Err(SourceError::new(
                            ErrorCode::InvalidResponse,
                            "封面地址包含实例密钥",
                        ));
                    }
                }
            }
            return Ok(result);
        }
        unreachable!("元数据最多重装后重试一次")
    }
}

enum Metadata {
    Lyric(Lyrics),
    Pic(String),
}
#[async_trait]
impl SourceMetadata for Sources {
    fn cache_key(&self) -> String {
        Sources::cache_key(self)
    }
    async fn lyric(&self, track: &Track) -> Result<Option<Lyrics>, PluginError> {
        Ok(match self.metadata(track, SourceAction::Lyric).await? {
            Some(Metadata::Lyric(value)) => Some(value),
            _ => None,
        })
    }
    async fn pic(&self, track: &Track) -> Result<Option<String>, PluginError> {
        Ok(match self.metadata(track, SourceAction::Pic).await? {
            Some(Metadata::Pic(value)) => Some(value),
            _ => None,
        })
    }
}
