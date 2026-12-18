/**
 * @name 全功能离线音源
 * @description 验证取链、歌词、封面及 musicInfo
 * @version 1.2.3
 * @author 测试作者
 * @homepage https://example.test/source
 */
lx.on('request', ({source, action, info}) => {
  if (action === 'musicUrl') {
    return `https://audio.example.test/${source}/${info.musicInfo.songmid}.${info.type}?id=${info.musicInfo.id}&album=${info.musicInfo.meta.albumId}`
  }
  if (action === 'lyric') return {lyric:'[00:00.00]中文歌词',tlyric:'译文',rlyric:'罗马音',lxlyric:null}
  if (action === 'pic') return 'https://image.example.test/cover.jpg'
  throw new Error('不支持的动作')
})
lx.send('inited', {sources:{
  wy:{type:'music',actions:['musicUrl','lyric','pic','unknown'],qualitys:['128k','hires','master','unknown']},
  ab12:{actions:['musicUrl'],qualitys:['192k']},
  local:['320k'],
  'bad-id':['320k'],
}})
