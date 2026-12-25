import type { Playlist, Track } from '../types'

// 批量元数据按顺序返回，跳过缺失项。相同 ID 的每个位置仍是独立的一行。
export function playlistPositions(ids: string[], tracks: Track[]): number[] {
  const visible = new Set(tracks.map(track => track.id))
  return ids.flatMap((id, position) => visible.has(id) ? [position] : [])
}

export function trackReplacement(playlist: Playlist, position: number, original: Track, candidate: Track) {
  if (!playlist.trackIds || playlist.trackIds[position] !== original.id) {
    throw new Error('曲目位置已变化，请刷新歌单后重试')
  }
  if (candidate.id === original.id) throw new Error('请选择另一首歌曲')
  return {
    position,
    expectedRevision: playlist.revision,
    expectedTrackId: original.id,
    trackId: candidate.id,
  }
}

export function replacementCandidates(originalId: string, platform: string, items: Track[]): Track[] {
  const seen = new Set([originalId])
  return items.filter(track => {
    if ((platform && track.platform !== platform) || seen.has(track.id)) return false
    seen.add(track.id)
    return true
  })
}
