import { api } from './api'
import type { BackupExport, BackupRestoreRequest, BackupSettingsPatch, BackupUpload, BackupsView, CreateBackupResult, RemoteTarget, RestorePlan, TestRemoteRequest, TestRemoteResponse } from './types'

export const backupsApi = {
  list: () => api<BackupsView>('/backups'),
  settings: (body: BackupSettingsPatch) => api<BackupsView>('/backups/settings', { method: 'PUT', body }),
  create: (target?: RemoteTarget) => api<CreateBackupResult>('/backups', { method: 'POST', body: target ? { target } : {} }),
  test: (body: TestRemoteRequest) => api<TestRemoteResponse>('/backups/test', { method: 'POST', body }),
  remove: (target: RemoteTarget, name: string) => api<void>(`/backups/${target}/${encodeURIComponent(name)}`, { method: 'DELETE' }),
  export: (target: RemoteTarget, name: string, passphrase: string) => api<BackupExport>(`/backups/${target}/${encodeURIComponent(name)}/export`, { method: 'POST', body: passphrase ? { passphrase } : {} }),
  exportLive: (passphrase: string) => api<BackupExport>('/backups/export', { method: 'POST', body: passphrase ? { passphrase } : {} }),
  upload: (file: Blob) => api<BackupUpload>('/backups/restore/upload', { method: 'POST', raw: file, contentType: 'application/octet-stream' }),
  prepare: (body: BackupRestoreRequest) => api<RestorePlan>('/backups/restore/prepare', { method: 'POST', body }),
  cancel: (token: string, keepalive = false) => api<void>(`/backups/restore/plans/${encodeURIComponent(token)}`, { method: 'DELETE', keepalive }),
  confirm: (token: string) => api<{ restarting: true }>('/backups/restore/confirm', { method: 'POST', body: { token } }),
}
