// lxsc Rust 插件新增（2026-12-27）：统一酷狗各入口的音质列表和按档索引。
import { sizeFormate } from '../../index'

export const buildQualities = (entries) => {
  const types = []
  const _types = {}
  for (const [type, rawSize, hash] of entries) {
    const bytes = typeof rawSize === 'string' ? Number(rawSize) : rawSize
    if (!Number.isSafeInteger(bytes) || bytes <= 0) continue
    const size = sizeFormate(bytes)
    types.push({ type, size, hash })
    _types[type] = { size, hash }
  }
  return { types, _types }
}

export const audioQualities = (audio) => buildQualities([
  ['128k', audio.filesize, audio.hash],
  ['320k', audio.filesize_320, audio.hash_320],
  ['flac', audio.filesize_flac, audio.hash_flac],
  ['flac24bit', audio.filesize_high, audio.hash_high],
])
