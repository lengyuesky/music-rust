// 错误分类与不降档测试，每次进入都记录次数。
globalThis.calls = 0
globalThis.__calls = () => calls
lx.on('request', ({action, info}) => {
  calls++
  const music = info.musicInfo
  if (music.mode === 'throw') {
    const error = new Error('不应回显的签名或密钥原文')
    if (music.code != null) error.code = music.code
    if (music.retryAfter != null) error.retryAfter = music.retryAfter
    throw error
  }
  if (music.mode === 'never') return new Promise(() => {})
  if (music.mode === 'loop') { while (true) {} }
  if (music.mode === 'delay') return new Promise(resolve => setTimeout(() => resolve('https://audio.example.test/delayed'), music.delay || 60))
  if (action === 'lyric') return music.mode === 'empty' ? {lyric:'',lxlyric:null} : {lyric:'[00:00.00]歌词'}
  if (action === 'pic') return music.url || 'https://image.example.test/pic'
  return music.mode === 'object' ? {url:'https://audio.example.test/invalid'} : music.url || `https://audio.example.test/${info.type}`
})
lx.send('inited', {sources:{wy:{actions:['musicUrl','lyric','pic'],qualitys:['128k','320k','flac']}}})
