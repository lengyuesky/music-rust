// 在原生闭包中完成 URL 解析与表单编码，JS 侧负责 WHATWG 对象的可变视图和迭代接口。
(schedule, clear, writeLog, parseURL, mutateURL, parseQuery, encodeQuery) => {
  const g = globalThis
  const wrap = repeat => (fn, ms, ...args) => {
    if (typeof fn !== 'function') throw new TypeError('timer callback required')
    const n = Math.trunc(Number(ms))
    return schedule(() => fn(...args), n >= 1 && n <= 2147483647 ? n : 1, repeat)
  }
  g.setTimeout = wrap(false)
  g.setInterval = wrap(true)
  g.setImmediate = (fn, ...args) => {
    if (typeof fn !== 'function') throw new TypeError('timer callback required')
    return schedule(() => fn(...args), 0, false)
  }
  g.clearTimeout = g.clearInterval = g.clearImmediate = id => {
    const n = Number(id)
    if ((n >>> 0) === n) clear(n)
  }
  g.queueMicrotask = fn => {
    if (typeof fn !== 'function') throw new TypeError('microtask callback required')
    Promise.resolve().then(fn)
  }

  const inspect = value => {
    if (typeof value === 'string') return value
    if (value instanceof Error) return value.stack || String(value)
    try {
      const text = JSON.stringify(value)
      return text === undefined ? String(value) : text
    } catch (_) { return '[Circular]' }
  }
  const format = args => {
    if (!args.length) return ''
    if (typeof args[0] !== 'string') return args.map(inspect).join(' ')
    let index = 1
    const text = args[0].replace(/%[sdifjoO%]/g, code => {
      if (code === '%%') return '%'
      if (index >= args.length) return code
      const value = args[index++]
      switch (code) {
        case '%s': return String(value)
        case '%d': case '%f': return String(Number(value))
        case '%i': return String(parseInt(value, 10))
        default: return inspect(value)
      }
    })
    return [text, ...args.slice(index).map(inspect)].join(' ')
  }
  const timers = new Map(), counts = new Map()
  const console = {}
  for (const level of ['log', 'info', 'warn', 'error', 'debug']) {
    console[level] = (...args) => writeLog(level === 'log' ? 'info' : level, format(args))
  }
  console.trace = (...args) => writeLog('error', `${format(args)}\n${new Error().stack}`)
  console.assert = (condition, ...args) => { if (!condition) console.error('Assertion failed:', ...args) }
  console.dir = console.table = value => console.log(inspect(value))
  console.count = (label = 'default') => {
    const key = String(label), value = (counts.get(key) || 0) + 1
    counts.set(key, value); console.log(`${key}: ${value}`)
  }
  console.countReset = (label = 'default') => counts.delete(String(label))
  console.time = (label = 'default') => timers.set(String(label), Date.now())
  console.timeLog = (label = 'default', ...args) => {
    const key = String(label)
    if (timers.has(key)) console.log(`${key}: ${Date.now() - timers.get(key)}ms`, ...args)
  }
  console.timeEnd = (label = 'default') => { console.timeLog(label); timers.delete(String(label)) }
  console.group = console.groupCollapsed = console.log
  console.groupEnd = console.clear = () => {}
  g.console = console

  class URLSearchParams {
    constructor(init = '') {
      this._change = null
      if (init == null) this._pairs = []
      else if (typeof init === 'string') this._pairs = parseQuery(init.replace(/^\?/, ''))
      else if (init != null && typeof init[Symbol.iterator] === 'function') {
        this._pairs = Array.from(init, item => {
          const pair = Array.from(item)
          if (pair.length !== 2) throw new TypeError('Each query pair must contain two values')
          return pair.map(String)
        })
      } else if (init != null && typeof init === 'object') {
        this._pairs = Object.keys(init).map(key => [key, String(init[key])])
      } else this._pairs = parseQuery(String(init).replace(/^\?/, ''))
    }
    _notify() { if (this._change) this._change(this.toString()) }
    append(name, value) { this._pairs.push([String(name), String(value)]); this._notify() }
    delete(name, value) {
      const key = String(name), matching = arguments.length > 1, expected = String(value)
      this._pairs = this._pairs.filter(([k, v]) => k !== key || (matching && v !== expected)); this._notify()
    }
    get(name) { const pair = this._pairs.find(([k]) => k === String(name)); return pair ? pair[1] : null }
    getAll(name) { return this._pairs.filter(([k]) => k === String(name)).map(([, v]) => v) }
    has(name, value) {
      const matching = arguments.length > 1
      return this._pairs.some(([k, v]) => k === String(name) && (!matching || v === String(value)))
    }
    set(name, value) {
      const key = String(name), text = String(value)
      let found = false
      this._pairs = this._pairs.filter(pair => {
        if (pair[0] !== key) return true
        if (found) return false
        pair[1] = text; found = true; return true
      })
      if (!found) this._pairs.push([key, text])
      this._notify()
    }
    sort() { this._pairs.sort((a, b) => a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0); this._notify() }
    get size() { return this._pairs.length }
    *keys() { for (let i = 0; i < this._pairs.length; i++) yield this._pairs[i][0] }
    *values() { for (let i = 0; i < this._pairs.length; i++) yield this._pairs[i][1] }
    *entries() { for (let i = 0; i < this._pairs.length; i++) yield this._pairs[i].slice() }
    [Symbol.iterator]() { return this.entries() }
    forEach(callback, thisArg) {
      for (let i = 0; i < this._pairs.length; i++) {
        const [key, value] = this._pairs[i]; callback.call(thisArg, value, key, this)
      }
    }
    toString() { return encodeQuery(this._pairs) }
  }
  Object.defineProperty(URLSearchParams.prototype, Symbol.toStringTag, { value: 'URLSearchParams' })
  class URL {
    constructor(input, base) {
      this._parts = parseURL(String(input), base === undefined ? undefined : String(base))
      this._params = new URLSearchParams(this._parts.search)
      this._params._change = query => { this._parts = mutateURL(this.href, 'search', query ? `?${query}` : '') }
    }
    get href() { return this._parts.href }
    set href(value) { this._parts = parseURL(String(value)); this._params._pairs = parseQuery(this._parts.search.slice(1)) }
    get origin() { return this._parts.origin }
    get searchParams() { return this._params }
    toString() { return this.href }
    toJSON() { return this.href }
    static canParse(input, base) { try { new URL(input, base); return true } catch (_) { return false } }
    static parse(input, base) { try { return new URL(input, base) } catch (_) { return null } }
  }
  for (const name of ['protocol', 'host', 'hostname', 'port', 'username', 'password', 'pathname', 'search', 'hash']) {
    Object.defineProperty(URL.prototype, name, {
      enumerable: true,
      get() { return this._parts[name] },
      set(value) {
        this._parts = mutateURL(this.href, name, String(value))
        if (name === 'search') this._params._pairs = parseQuery(this._parts.search.slice(1))
      },
    })
  }
  Object.defineProperty(URL.prototype, Symbol.toStringTag, { value: 'URL' })
  g.URL = URL
  g.URLSearchParams = URLSearchParams
}
