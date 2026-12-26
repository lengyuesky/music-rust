// lxsc Rust 插件修改标记（2026-12-26）：单曲改用云搜索，详见 js-bridge/vendor/PATCHES.md。
// lxsc 修改标记（2026-09-06 补记）：在歌曲结果中补充歌手 ID；详见 js-bridge/vendor/PATCHES.md。
import { formatPlayTime } from '../../index'
import { eapiRequest } from './utils/index'
import { buildQualitys } from './quality'

function toSearchTrack(item) {
  // 保留无效条目的位置，Rust 会过滤它们，并在缺少总数时按原始页长判断是否还有下一页。
  if (typeof item?.id !== 'number' && typeof item?.id !== 'string') return null
  if (typeof item.name !== 'string') return null
  const artists = Array.isArray(item.ar)
    ? item.ar.filter(artist => typeof artist?.name === 'string' && artist.name.trim())
    : []
  const { types, _types } = buildQualitys(item, item.privilege)
  return {
    singer: artists.map(artist => artist.name).join('、'),
    singerId: artists[0]?.id,
    name: item.name,
    albumName: item.al?.name,
    albumId: item.al?.id,
    source: 'wy',
    interval: formatPlayTime((item.dt ?? 0) / 1000),
    songmid: item.id,
    img: item.al?.picUrl,
    lrc: null,
    types,
    _types,
    typeUrl: {},
  }
}

export default {
  limit: 30,
  async search(str, page = 1, limit = this.limit) {
    const { body } = await eapiRequest('/api/cloudsearch/pc', {
      s: str,
      type: 1, // 单曲
      limit,
      total: page === 1,
      offset: limit * (page - 1),
    }).promise
    if (body?.code !== 200 || !body.result) throw new Error('平台搜索响应无效')

    const { songs, songCount: total } = body.result
    // 零命中时平台可能只返回 songCount。
    const rows = songs ?? (total === 0 || total === '0' ? [] : null)
    if (!Array.isArray(rows)) throw new Error('平台搜索列表无效')
    return {
      list: rows.map(toSearchTrack),
      allPage: total == null ? null : Math.ceil(total / limit),
      limit,
      total,
      source: 'wy',
    }
  },
}
