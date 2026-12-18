CREATE TABLE meta (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);

CREATE TABLE users (
    -- 防止删除后复用 ID，使旧请求不会误操作同 ID 的新账户。
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    password_enc TEXT NOT NULL,
    credential_version TEXT NOT NULL,
    is_admin INTEGER NOT NULL DEFAULT 0,
    quality TEXT NOT NULL DEFAULT '320k',
    created_at INTEGER NOT NULL
);

CREATE TABLE api_keys (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    key_hash TEXT NOT NULL UNIQUE,
    label TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER,
    last_used_at INTEGER
);
CREATE INDEX api_keys_user ON api_keys(user_id);

CREATE TABLE settings (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);

CREATE TABLE plugins (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('source', 'platform', 'service')),
    version TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    origin TEXT NOT NULL CHECK(origin IN ('index', 'url', 'upload', 'local')),
    origin_url TEXT,
    segment TEXT,
    root_mount INTEGER NOT NULL DEFAULT 1,
    settings TEXT NOT NULL DEFAULT '{}',
    installed_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

-- 以 UTF-8 字节排序；不设外键，使卸载插件时可以选择保留数据。
CREATE TABLE plugin_storage (
    plugin_id TEXT NOT NULL,
    key BLOB NOT NULL CHECK(typeof(key) = 'blob' AND length(key) BETWEEN 1 AND 256),
    value TEXT NOT NULL CHECK(length(CAST(value AS BLOB)) <= 65536 AND json_valid(value)),
    expires_at INTEGER,
    PRIMARY KEY (plugin_id, key)
) WITHOUT ROWID;
CREATE INDEX plugin_storage_expiry ON plugin_storage(plugin_id, expires_at)
    WHERE expires_at IS NOT NULL;

CREATE TABLE source_instances (
    id TEXT PRIMARY KEY NOT NULL,
    plugin_id TEXT NOT NULL REFERENCES plugins(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    payload BLOB,
    fields TEXT NOT NULL DEFAULT '{}',
    fingerprint TEXT NOT NULL,
    meta TEXT NOT NULL DEFAULT '{}',
    capabilities TEXT NOT NULL DEFAULT '[]',
    state TEXT NOT NULL,
    error TEXT,
    url TEXT,
    auto_update INTEGER NOT NULL DEFAULT 0,
    last_checked_at INTEGER,
    update_result TEXT,
    update_error TEXT,
    retry_at INTEGER,
    -- 每日更新批次与尝试数须跨宿主重启保留，避免失败更新无限重试。
    update_slot INTEGER NOT NULL DEFAULT 0,
    update_attempts INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX source_instances_plugin ON source_instances(plugin_id);

CREATE TABLE source_schedules (
    instance_id TEXT PRIMARY KEY NOT NULL REFERENCES source_instances(id) ON DELETE CASCADE,
    payload TEXT NOT NULL
);

CREATE TABLE tracks (
    id TEXT PRIMARY KEY NOT NULL,
    platform TEXT NOT NULL,
    key TEXT NOT NULL,
    name TEXT NOT NULL,
    artists TEXT NOT NULL,
    album TEXT,
    duration_ms INTEGER NOT NULL,
    json TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (platform, key)
);

-- 独立的整数检索键不会被 VACUUM 重排；曲目的逻辑主键仍然是 id。
CREATE TABLE track_fts_keys (
    id INTEGER PRIMARY KEY,
    track_id TEXT NOT NULL UNIQUE
);
CREATE VIRTUAL TABLE tracks_fts USING fts5(name, artists, album, tokenize='trigram');
CREATE TRIGGER tracks_fts_insert AFTER INSERT ON tracks BEGIN
    INSERT INTO track_fts_keys(track_id) VALUES (new.id);
    INSERT INTO tracks_fts(rowid, name, artists, album)
        SELECT id, new.name, new.artists, new.album FROM track_fts_keys WHERE track_id=new.id;
END;
CREATE TRIGGER tracks_fts_delete AFTER DELETE ON tracks BEGIN
    DELETE FROM tracks_fts WHERE rowid=(SELECT id FROM track_fts_keys WHERE track_id=old.id);
    DELETE FROM track_fts_keys WHERE track_id=old.id;
END;
CREATE TRIGGER tracks_fts_update AFTER UPDATE OF id, name, artists, album ON tracks
WHEN old.id IS NOT new.id OR old.name IS NOT new.name OR old.artists IS NOT new.artists OR old.album IS NOT new.album BEGIN
    DELETE FROM tracks_fts WHERE rowid=(SELECT id FROM track_fts_keys WHERE track_id=old.id);
    UPDATE track_fts_keys SET track_id=new.id WHERE track_id=old.id;
    INSERT INTO tracks_fts(rowid, name, artists, album)
        SELECT id, new.name, new.artists, new.album FROM track_fts_keys WHERE track_id=new.id;
END;

-- 曲库浏览缓存独立于长期曲目与 FTS，保证返回后的 1 小时写入窗口，不按容量提前淘汰。
CREATE TABLE catalog_track_cache (
    id TEXT PRIMARY KEY NOT NULL,
    json TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX catalog_track_cache_expiry ON catalog_track_cache(expires_at);
CREATE INDEX tracks_updated_id ON tracks(updated_at DESC, id);

-- 配置指纹隔离歌词回落链；这里只保存有正文的成功结果。
CREATE TABLE catalog_lyrics (
    track_id TEXT NOT NULL,
    config_key TEXT NOT NULL,
    json TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (track_id, config_key)
);
CREATE INDEX catalog_lyrics_expiry ON catalog_lyrics(expires_at);

CREATE TABLE board_snapshots (
    board_id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    track_ids TEXT NOT NULL,
    -- 完整快照不随同 ID 的长期曲目元数据更新而悄悄改变。
    json TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    -- 内容版本与最近成功刷新时间分开，重读同一榜单不制造客户端版本变化。
    updated_at INTEGER NOT NULL,
    refreshed_at INTEGER NOT NULL
);

CREATE TABLE playlist_covers (
    id TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    content_type TEXT NOT NULL,
    data BLOB NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX playlist_covers_user ON playlist_covers(user_id);

CREATE TABLE playlists (
    id TEXT PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    comment TEXT NOT NULL DEFAULT '',
    public INTEGER NOT NULL DEFAULT 0,
    cover_id TEXT REFERENCES playlist_covers(id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX playlists_user ON playlists(user_id);
CREATE INDEX playlists_cover ON playlists(cover_id);

CREATE TABLE playlist_tracks (
    playlist_id TEXT NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    track_id TEXT NOT NULL,
    PRIMARY KEY (playlist_id, position)
);

CREATE TABLE playlist_history (
    id INTEGER PRIMARY KEY,
    playlist_id TEXT NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    track_ids TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX playlist_history_recent ON playlist_history(playlist_id, created_at DESC, id DESC);

CREATE TABLE playlist_subscriptions (
    playlist_id TEXT PRIMARY KEY NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    platform TEXT NOT NULL,
    remote_id TEXT NOT NULL,
    auto INTEGER NOT NULL DEFAULT 0,
    -- 配置/同步代次阻止迟到请求覆盖新配置；失败次数持久化指数退避。
    version TEXT NOT NULL,
    seen TEXT NOT NULL DEFAULT '[]',
    next_at INTEGER,
    last_at INTEGER,
    error TEXT,
    failures INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX playlist_subscriptions_due ON playlist_subscriptions(next_at,playlist_id) WHERE auto=1;
CREATE INDEX playlist_tracks_track ON playlist_tracks(track_id);

CREATE TABLE stars (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    item_key TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('track', 'album', 'artist')),
    ref TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, item_key)
);

CREATE INDEX stars_recent ON stars(user_id,kind,created_at DESC,item_key);

CREATE TABLE ratings (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    track_id TEXT NOT NULL,
    rating INTEGER NOT NULL CHECK(rating BETWEEN 1 AND 5),
    PRIMARY KEY (user_id, track_id)
);

CREATE TABLE play_queues (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    track_ids TEXT NOT NULL,
    current_id TEXT,
    position_ms INTEGER NOT NULL,
    changed_at INTEGER NOT NULL,
    changed_by TEXT NOT NULL
);

CREATE TABLE now_playing (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    client TEXT NOT NULL,
    track_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, client)
);
CREATE INDEX now_playing_recent ON now_playing(updated_at);

CREATE TABLE history (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    track_id TEXT NOT NULL,
    played_at INTEGER NOT NULL
);
CREATE INDEX history_recent ON history(user_id, played_at DESC, id DESC);
CREATE INDEX history_frequent ON history(user_id,track_id,played_at DESC);

CREATE TABLE listening_sessions (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    origin TEXT NOT NULL CHECK(origin IN ('web', 'client')),
    session_key TEXT NOT NULL,
    track_id TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    unknown_duration INTEGER NOT NULL,
    -- 正式播放的外部会话用于五秒防重；内部 session_key 每次播放独立，网页进度则稳定。
    report_key TEXT,
    reported_at INTEGER NOT NULL,
    history_recorded INTEGER NOT NULL DEFAULT 0,
    UNIQUE (user_id, origin, session_key)
);
CREATE INDEX listening_sessions_report ON listening_sessions(user_id,origin,report_key,reported_at DESC);
CREATE INDEX listening_sessions_track ON listening_sessions(user_id,track_id);

CREATE TABLE listening_days (
    session_id INTEGER NOT NULL REFERENCES listening_sessions(id) ON DELETE CASCADE,
    day INTEGER NOT NULL,
    milliseconds INTEGER NOT NULL CHECK(milliseconds>=0),
    PRIMARY KEY (session_id, day)
);
CREATE INDEX listening_days_day ON listening_days(day);

CREATE TABLE playback_logs (
    id INTEGER PRIMARY KEY,
    user_id INTEGER,
    plugin_id TEXT,
    client TEXT,
    playback_key TEXT NOT NULL,
    track_id TEXT NOT NULL,
    resolved_track_id TEXT,
    instance_id TEXT,
    instance_name TEXT,
    requested_quality TEXT,
    quality TEXT,
    delivery TEXT,
    outcome TEXT,
    status TEXT,
    cached INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX playback_logs_recent ON playback_logs(started_at);
CREATE INDEX playback_logs_key ON playback_logs(playback_key);

CREATE TABLE playback_events (
    id INTEGER PRIMARY KEY,
    log_id INTEGER NOT NULL REFERENCES playback_logs(id) ON DELETE CASCADE,
    at INTEGER NOT NULL,
    stage TEXT NOT NULL,
    instance_id TEXT,
    platform TEXT,
    quality TEXT,
    status TEXT,
    cached INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    elapsed_ms INTEGER
);
CREATE INDEX playback_events_log ON playback_events(log_id, at, id);
