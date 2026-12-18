import type { Track } from '../types'

export function formatPlaylistTxt(name: string, tracks: Track[]): string {
  return [`# ${name}`, ...tracks.map((track, index) => `${index + 1}. ${track.name} - ${track.artists.map(artist => artist.name).join(' / ')}`)].join('\n')
}
export function formatPlaylistM3u(name: string, tracks: Track[]): string {
  return ['#EXTM3U', `#PLAYLIST:${name}`, ...tracks.flatMap(track => [`#EXTINF:${Math.floor(track.durationMs / 1000)},${track.artists.map(artist => artist.name).join(' / ')} - ${track.name}`, `lxsc:${track.platform}:${encodeURIComponent(track.key)}`])].join('\n')
}
export function formatPlaylistJson(playlist: unknown, tracks: Track[]): string { return JSON.stringify({ playlist, tracks }, null, 2) }
export function downloadTextFile(filename: string, content: string, mime: string): void {
  const url = URL.createObjectURL(new Blob([content], { type: mime }))
  const anchor = document.createElement('a'); anchor.href = url; anchor.download = filename; anchor.click()
  setTimeout(() => URL.revokeObjectURL(url), 0)
}
