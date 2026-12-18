import { describe, expect, it } from 'vitest'
import { formatPlaylistJson, formatPlaylistM3u, formatPlaylistTxt } from '../src/utils/export'
import type { Track } from '../src/types'
const tracks: Track[] = [{ id: 'tr-wy-1', platform: 'wy', key: '1', name: 'Song', artists: [{ name: 'Artist' }], album: { name: 'Album' }, durationMs: 61000 }]
describe('playlist text export', () => {
  it('formats a readable TXT listing', () => { expect(formatPlaylistTxt('Mix', tracks)).toBe('# Mix\n1. Song - Artist') })
  it('formats M3U metadata and encoded platform track locator', () => { expect(formatPlaylistM3u('Mix', tracks)).toBe('#EXTM3U\n#PLAYLIST:Mix\n#EXTINF:61,Artist - Song\nlxsc:wy:1') })
  it('exports playlist metadata and tracks as JSON', () => { expect(JSON.parse(formatPlaylistJson({ id: 'pl-1', name: 'Mix' }, tracks))).toEqual({ playlist: { id: 'pl-1', name: 'Mix' }, tracks }) })
})
