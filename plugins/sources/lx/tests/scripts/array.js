// 数组能力写法；同时声明标准名字与别名时应优先回传标准名字给脚本。
lx.on('request', ({source, info}) => `https://audio.example.test/${source}/${info.type}`)
lx.send('inited', {sources:{wy:['hires','flac24bit','320k','atmos_plus','unknown'],ab12:['192k'],local:['320k']}})
