// 现代 URL 类型由 lxsc-jsrt 提供；补充洛雪脚本常用的 node:url 旧式辅助函数。
const { URL, URLSearchParams } = globalThis

const parse = (input, parseQueryString = false) => {
  const text = String(input)
  const absolute = /^[a-z][a-z0-9+.-]*:/i.test(text)
  const url = new URL(text, 'http://localhost/')
  let query = url.search.slice(1)
  if (parseQueryString) {
    const object = Object.create(null)
    for (const [key, value] of url.searchParams) {
      if (!(key in object)) object[key] = value
      else if (Array.isArray(object[key])) object[key].push(value)
      else object[key] = [object[key], value]
    }
    query = object
  }
  return {
    href: absolute ? url.href : text,
    protocol: absolute ? url.protocol : null,
    slashes: absolute ? text.includes('://') : null,
    auth: url.username ? decodeURIComponent(url.username) + (url.password ? ':' + decodeURIComponent(url.password) : '') : null,
    host: absolute ? url.host || null : null,
    hostname: absolute ? url.hostname || null : null,
    port: absolute ? url.port || null : null,
    pathname: url.pathname,
    search: url.search || null,
    query,
    hash: url.hash || null,
    path: url.pathname + url.search,
  }
}
const format = value => {
  if (typeof value === 'string') return value
  if (value instanceof URL) return value.href
  const protocol = value.protocol ? String(value.protocol).replace(/:$/, '') + ':' : ''
  const host = value.host || (value.hostname ? value.hostname + (value.port ? ':' + value.port : '') : '')
  const auth = value.auth ? value.auth + '@' : ''
  let search = value.search
  if (search == null && value.query && typeof value.query === 'object') {
    const params = new URLSearchParams()
    for (const key of Object.keys(value.query)) {
      const values = Array.isArray(value.query[key]) ? value.query[key] : [value.query[key]]
      for (const item of values) params.append(key, item)
    }
    search = params.toString()
  }
  search = search ? '?' + String(search).replace(/^\?/, '') : ''
  const hash = value.hash ? '#' + String(value.hash).replace(/^#/, '') : ''
  return protocol + (host ? '//' + auth + host : '') + (value.pathname || '') + search + hash
}
const resolve = (base, relative) => new URL(String(relative), String(base)).href
export { URL, URLSearchParams, parse, format, resolve }
export default { URL, URLSearchParams, parse, format, resolve }
