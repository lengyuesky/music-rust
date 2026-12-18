// lxsc Rust 插件修改标记（2026-12-02）：本文件已修改，具体内容见 js-bridge/vendor/PATCHES.md。
// Rust 插件修改：封面接口等待 HTTP 并返回 URL，不返回含 Promise 的请求对象，也不重试。
import { httpFetch } from '../../request'
import getSongId from './songId'

export default {
  async getPicUrl(songId) {
    const { body } = await httpFetch(`http://music.migu.cn/v3/api/music/audioPlayer/getSongPic?songId=${songId}`, {
      headers: { Referer: 'http://music.migu.cn/v3/music/player/audio?from=migu' },
    }).promise
    if (body.returnCode !== '000000') throw new Error('平台封面响应无效')
    let url = body.largePic || body.mediumPic || body.smallPic
    if (!url) return null
    if (!/^https?:/.test(url)) url = 'http:' + url
    return url
  },
  async getPic(songInfo) {
    const songId = await getSongId(songInfo)
    return this.getPicUrl(songId)
  },
}
