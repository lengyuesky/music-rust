CREATE TABLE playback_urls (
    track_id TEXT NOT NULL,
    quality TEXT NOT NULL,
    url TEXT NOT NULL,
    resolved_quality TEXT NOT NULL,
    instance_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    last_used_at INTEGER NOT NULL,
    PRIMARY KEY (track_id, quality)
);
CREATE INDEX playback_urls_expiry ON playback_urls(expires_at);

CREATE TABLE cache_meta (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
