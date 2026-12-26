// 公共类型严格对应 docs/web-api；不包含平台私有 extra 或任何凭据。
import type { AriaAttributes, HTMLAttributes } from 'vue'
// Naive UI 将无障碍属性透传根元素；保持属性值的 Vue 原生类型，而非放开任意 props。
declare module 'vue' { interface ComponentCustomProps extends AriaAttributes { role?: HTMLAttributes['role'] } }
export type Quality = '128k' | '192k' | '320k' | 'flac' | 'flac24bit' | 'master' | 'atmos' | 'atmos_plus' | 'dolby'
export interface User { id: number; name: string; isAdmin: boolean; quality: Quality; createdAt: number; credentialVersion: string }
export interface Session { user: User; defaultPublic: boolean }
export interface DbPoolMetrics { readOps: number; writeOps: number; readWaitMsTotal: number; writeWaitMsTotal: number; maxWaitMs: number; readExecMsTotal: number; writeExecMsTotal: number; maxExecMs: number; slowQueries: number; sizeBytes?: number }
export interface DbMetrics { main: DbPoolMetrics; cache: DbPoolMetrics }
export interface Page<T> { items: T[]; total: number | null; hasMore: boolean }
export interface Platform { id: string; name: string }
export interface ArtistRef { platform: string; id?: string | null; name: string; avatar?: string | null; albumCount?: number | null }
export interface AlbumRef { platform: string; id?: string | null; name: string; artist?: string | null; artistId?: string | null; cover?: string | null; publishTime?: number | null; trackCount?: number | null }
export interface Track { id: string; platform: string; key: string; name: string; artists: { name: string; id?: string | null }[]; album?: { name: string; id?: string | null } | null; durationMs: number; cover?: string | null; qualities?: Quality[] }
export interface Lyrics { lyric: string; tlyric: string | null; rlyric: string | null; lxlyric: string | null }
export interface Board { id: string; platform: string; name: string; trackCount: number; durationMs: number; updatedAt: number }
export interface Songlist { id: string; name: string; cover: string | null; author: string | null; description: string | null; playCount: number | null }
export interface SonglistOption { id: string; name: string }
export interface SonglistTagGroup { name: string; tags: SonglistOption[] }
export interface SonglistTagsResponse { sorts: SonglistOption[]; hotTags: SonglistOption[]; categories: SonglistTagGroup[] }
export interface SonglistPage extends Page<Track> { pageSize: number; info: Omit<Songlist, 'id' | 'playCount'> }
export interface ArtistDetail { artist: ArtistRef; description: string | null; trackCount: number | null }
export interface ErrorDetail { code: string; message: string; retryAfterMs?: number; reason?: string }
export interface SearchLine<T> { platform: string; items: T[]; error: ErrorDetail | null }
export interface Playlist { id: string; ownerId: number; ownerName: string; name: string; comment: string; public: boolean; coverId: string | null; trackCount: number; durationMs: number; createdAt: number; updatedAt: number; revision: number; trackIds?: string[] }
export interface PlaylistHistory { id: number; createdAt: number; count: number; revision: number; trackIds: string[] }
export interface Subscription { playlistId: string; platform: string; remoteId: string; auto: boolean; version: string; nextAt: number | null; lastAt: number | null; error: string | null }
export type StarItem = { kind: 'track'; trackId: string; createdAt?: number } | { kind: 'album'; album: AlbumRef; createdAt?: number } | { kind: 'artist'; artist: ArtistRef; createdAt?: number }
export interface Rating { trackId: string; rating: number }
export interface Queue { trackIds: string[]; currentId: string | null; positionMs: number; changedAt: number; changedBy: string }
export interface ApiKey { id: number; label: string; createdAt: number; expiresAt: number | null; lastUsedAt: number | null }
export interface Service { id: string; name: string; label: string; segment: string; rootMount: boolean; rootPaths: string[]; state: string }
export type FieldValue = string | number | boolean | null
export interface SecretRead { isSet: boolean }
export type FieldRead = FieldValue | SecretRead
export interface FieldSpec { key: string; label: string; type: 'string' | 'secret' | 'number' | 'boolean' | 'select'; required: boolean; default?: FieldValue; help?: string; options?: { value: string; label: string }[]; min?: number; max?: number }
export interface PayloadSpec { label: string; accept: string[]; maxBytes: number; urlImport: boolean }
export type SourceRole = 'normal' | 'fallback'
export type DispatchScope = 'default' | 'tx'
export interface SourceDispatchSlot { enabled: boolean; role: SourceRole }
export interface SourceDispatch { default: SourceDispatchSlot; tx: SourceDispatchSlot }
export type DispatchState = 'healthy' | 'degraded' | 'halfOpen' | 'backoff' | 'quarantined'
export interface DispatchPlanItem { instanceId: string; name: string; startMs: number | null; state: DispatchState; until: number | null; successRate: number | null; typicalMs: number | null; samples: number }
/** 宿主按真实选源规则推算的顺序；normal 已按启动先后排好，前端只展示、不重排。 */
export interface DispatchPlan { platform: string; quality: Quality; selection: 'quality' | 'speed'; concurrency: number; hedgeMs: number; normal: DispatchPlanItem[]; paused: DispatchPlanItem[]; fallback: DispatchPlanItem[] }
export interface SourceManifest { role: SourceRole; instances: 'single' | 'multiple'; instance: { payload: PayloadSpec | null; fields: FieldSpec[] } }
export type PluginKind = 'source' | 'platform' | 'service'
export interface Plugin { id: string; name: string; version: string; kind: PluginKind; protocol: number; description: string; homepage: string | null; settingsSchema: FieldSpec[]; settings: Record<string, FieldRead>; source: SourceManifest | null; platform: { platforms: (Platform & { capabilities: string[] })[] } | null; service: { segment: string; rootPaths: string[]; label: string } | null; enabled: boolean; segment: string | null; rootMount: boolean; state: string; lastError: string | null; fault: boolean; manifestMissing: boolean; origin: 'index' | 'url' | 'upload' | 'local'; originUrl: string | null; installedAt: number; updatedAt: number }
export interface IndexVersion { version: string; protocol: number; url: string; sha256: string; size: number; compatible: boolean; updateAvailable: boolean }
export interface IndexPlugin { id: string; kind: PluginKind; name: string; description: string; versions: IndexVersion[]; installed: boolean; installedVersion: string | null; installedKind: PluginKind | null; latestCompatibleVersion: string | null; updateAvailable: boolean }
export interface IndexView { index: number; url: string; plugins: IndexPlugin[] }
export interface Preview { confirmToken: string; expiresAt: number; plugin: { id: string; name: string; version: string; kind: PluginKind; protocol: number; description: string; origin: string; originUrl: string | null; upgrade: boolean; previousVersion: string | null; unpackedBytes: number } }
export interface SourceInstance { id: string; pluginId: string; name: string; enabled: boolean; payloadBytes: number | null; fields: Record<string, FieldRead>; fingerprint: string; meta: Record<string, unknown>; capabilities: { platform: string; actions: string[]; qualities: Quality[] }[]; state: string; error: string | null; url: string | null; autoUpdate: boolean; lastCheckedAt: number | null; updateResult: string | null; updateError: string | null; retryAt: number | null; nextCheckAt: number | null; createdAt: number; updatedAt: number; role?: SourceRole; dispatch?: SourceDispatch }
export interface SourcePlugin { id: string; name: string; version: string; description: string; enabled: boolean; state: string; source: SourceManifest; instances: SourceInstance[] }
export interface Schedule { platform: string; action: string; score: number; samples: number; success: number; failed: number; consecutiveFailures: number; coolingUntil: number; retryUntil: number; p50Ms: number; p95Ms: number; p99Ms: number }
export interface CallSummary { calls: number; success: number; failed: number; cancelled: number; downgrades: number; attempts: number; durationMs: number; averageMs: number; maxMs: number; errors: Record<string, number> }
export interface SourceStatistics { since: number; from: number; to: number; bucketMinutes: number; inFlight: number; total: CallSummary; summary: CallSummary; groups: (CallSummary & { platform: string; action: string })[]; trend: (CallSummary & { at: number })[]; recent: { song: string; singer: string; platform: string; action: string; requestedQuality: Quality | null; quality: Quality | null; outcome: string; errorCategory: string | null; durationMs: number; attempts: number; downgraded: boolean; at: number }[] }
export interface Media { quality: Quality; contentType: string; length: number | null; etag: string | null; lastModified: string | null; digest: string; delivery: 'proxy' | 'redirect' }
export interface PlaybackLog { id: number; userId: number | null; pluginId: string | null; client: string | null; playbackKey: string; trackId: string; resolvedTrackId: string | null; instanceId: string | null; instanceName: string | null; requestedQuality: Quality | null; quality: Quality | null; delivery: string | null; outcome: string | null; status: string | null; cached: boolean; startedAt: number; updatedAt: number }
export interface PlaybackEvent { id: number; at: number; stage: string; instanceId: string | null; platform: string | null; quality: Quality | null; status: string | null; cached: boolean; error: string | null; elapsedMs: number | null }
export interface HistoryItem { id: number; playedAt: number; track: Track }
export interface NowPlaying { userName: string; trackId: string; client: string; updatedAt: number }
export interface Counters { webMs: number; clientMs: number; totalMs: number; plays: number; unknownDuration: number }
export interface Daily extends Counters { day: string }
export interface Stats extends Counters { from: string; to: string; timezone: string; tracks: number; activeDays: number; countedDays: number; averageMs: number; daily: Daily[]; topTracks: (Counters & { track: Track })[]; topArtists: (Counters & { artist: ArtistRef })[]; platforms: (Counters & { platform: string })[]; recent: HistoryItem[] }
export interface RuntimeSettings { searchSources: string[]; streamMode: 'redirect' | 'force_redirect' | 'proxy'; sourceSelection: 'quality' | 'speed'; sourceConcurrency: number; coverMode: 'redirect' | 'proxy'; customLyricsURL: string; customCoverURL: string; urlCacheTTL: number; searchCacheTTL: number; defaultQuality: Quality; showBoards: boolean; boardSources: string[]; boardSelections: Record<string, string[]>; boardLimit: number; boardTrackLimit: number; artistSongLimit: number; artistAlbumLimit: number; searchLimit: number; publicPlaylists: boolean; serverName: string; pluginMirrorEnabled: boolean; pluginMirrorUrl: string; networkAllowPrivate: boolean; networkMaxConcurrent: number; networkTimeoutMs: number; networkMaxBodyBytes: number }
export interface SettingsView { settings: RuntimeSettings; configured: (keyof RuntimeSettings)[]; platforms: Platform[]; searchPlatforms: Platform[]; boardPlatforms: Platform[] }
export type CoverTarget = { trackId: string } | { album: AlbumRef } | { artist: ArtistRef } | { playlistId: string } | { coverId: string } | { boardId: string }
export type BackupKind = 'auto' | 'manual' | 'pre_restore'
export type RemoteTarget = 'webdav' | 's3'
export interface WebDavSettingsView { enabled: boolean; url: string; username: string; hasPassword: boolean; path: string }
export interface S3SettingsView { enabled: boolean; endpoint: string; region: string; bucket: string; accessKeyId: string; hasSecretAccessKey: boolean; prefix: string; forcePathStyle: boolean }
export interface WebDavPatch { enabled?: boolean; url?: string; username?: string; password?: string; clearPassword?: boolean; path?: string }
export interface S3Patch { enabled?: boolean; endpoint?: string; region?: string; bucket?: string; accessKeyId?: string; secretAccessKey?: string; clearSecretAccessKey?: boolean; prefix?: string; forcePathStyle?: boolean }
export interface BackupSettingsPatch { auto?: boolean; time?: string; keep?: number; passphrase?: string; webdav?: WebDavPatch; s3?: S3Patch }
export interface BackupSettings { auto: boolean; time: string; keep: number; hasPassphrase: boolean; webdav: WebDavSettingsView; s3: S3SettingsView }
export interface RemoteTargetStatus { target: RemoteTarget; enabled: boolean; ok: boolean; count: number; usageBytes: number; error?: string | null }
export interface BackupEntry { name: string; kind: string; createdAt: number; size: number; hostVersion: string; schemaVersion: number; keyIncluded: boolean; target: RemoteTarget; encrypted?: boolean | null }
export interface TargetPushResult { target: RemoteTarget; ok: boolean; error?: string | null }
export interface CreateBackupResult { name: string; size: number; encrypted: boolean; results: TargetPushResult[] }
export interface TestRemoteRequest { target: RemoteTarget; webdav?: WebDavPatch; s3?: S3Patch }
export interface TestRemoteResponse { ok: boolean; message: string }
export interface BackupsView {
  items: BackupEntry[]; targets: RemoteTargetStatus[]; settings: BackupSettings; nextAutoAt: number | null
  lastAuto: { at: number; ok: boolean; error: string | null; name: string | null } | null
  running: boolean; keyMode: 'file' | 'external'; usageBytes: number
  lastRestore: { at: number; source: string; backupCreatedAt: number | null; ok: boolean; error: string | null } | null
}
export interface BackupExport { url: string; expiresAt: number; encrypted: boolean; filename: string }
export interface BackupUpload { uploadId: string; encrypted: boolean; size: number }
export type BackupRestoreSource = { target: RemoteTarget; backup: string; uploadId?: never } | { uploadId: string; target?: never; backup?: never }
export type BackupRestoreRequest = BackupRestoreSource & { passphrase?: string }
export interface RestorePlan {
  token: string; expiresAt: number
  summary: {
    name: string; kind: BackupKind | null; createdAt: number; hostVersion: string; schemaVersion: number; currentSchemaVersion: number
    keyMode: 'file' | 'external'; users: number; playlists: number; sourceInstances: number
    plugins: { id: string; kind: string; version: string; installedHere: boolean }[]
  }
  warnings: string[]
}
export type BackupHealthResult = 'ready' | 'timeout' | 'cancelled'
export interface BackupHealthOptions {
  fetch?: typeof globalThis.fetch; signal?: AbortSignal
  setTimer?: (callback: () => void, delay: number) => ReturnType<typeof setTimeout>
  clearTimer?: (timer: ReturnType<typeof setTimeout>) => void
}
