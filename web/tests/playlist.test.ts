import { describe, expect, it } from 'vitest'
import type { Playlist, Track } from '../src/types'
import { playlistPositions, replacementCandidates, trackReplacement } from '../src/utils/playlist'

const original: Track = {
  id: 'tr-wy-1', platform: 'wy', key: '1', name: '云层（现场版）',
  artists: [{ name: '乐队' }], durationMs: 187000,
}
const candidate: Track = {
  ...original, id: 'tr-tx-2', platform: 'tx', key: '2', name: '云层 (现场版)', durationMs: 189000,
}
const another: Track = {
  ...original, id: 'tr-wy-3', key: '3', name: '晴天之后', artists: [{ name: '另一位歌手' }],
}
const playlist: Playlist = {
  id: 'pl-1', name: '片段', ownerId: 1, ownerName: '歌单所有者', comment: '', public: false, coverId: null,
  createdAt: 0, updatedAt: 0, revision: Number.MAX_SAFE_INTEGER, trackCount: 4, durationMs: 0,
  trackIds: [original.id, 'tr-kw-missing', candidate.id, original.id],
}

describe('歌单内更换歌曲', () => {
  it('跳过缺失元数据后只提交第二次出现的位置、原曲、新曲和打开时的版本', () => {
    const positions = playlistPositions(playlist.trackIds!, [original, candidate, original])
    expect(positions).toEqual([0, 2, 3])
    const body = trackReplacement(playlist, positions[2]!, original, candidate)
    expect(body).toEqual({
      position: 3,
      expectedTrackId: original.id,
      trackId: candidate.id,
      expectedRevision: Number.MAX_SAFE_INTEGER,
    })
    expect(playlist.trackIds?.[3]).toBe(original.id)
  })

  it('允许换成同平台其他歌手的歌曲，拒绝原曲或位置错配', () => {
    expect(trackReplacement(playlist, 0, original, another).trackId).toBe(another.id)
    expect(() => trackReplacement(playlist, 2, original, candidate)).toThrow('曲目位置')
    expect(() => trackReplacement(playlist, 0, original, original)).toThrow('另一首歌曲')
  })

  it('按搜索顺序展示候选，排除原曲和重复结果，可筛选任一平台', () => {
    const results = [another, original, candidate, another, candidate]
    expect(replacementCandidates(original.id, '', results)).toEqual([another, candidate])
    expect(replacementCandidates(original.id, 'wy', results)).toEqual([another])
    expect(replacementCandidates(original.id, 'tx', results)).toEqual([candidate])
  })
})
