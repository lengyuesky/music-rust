import { describe, expect, it } from 'vitest'
import { adminApiPrompt, adminApiUrls } from '../src/utils/admin-api'

describe('管理员 API 同源接入地址', () => {
  it('始终使用宿主根路径，不带网页路径、查询或片段', () => {
    expect(adminApiUrls('https://music.invalid:8443/web/account?tab=keys#admin-api')).toEqual({
      base: 'https://music.invalid:8443/api/admin', diagnostics: 'https://music.invalid:8443/api/admin/diagnostics',
    })
  })
  it.each(['https://music.invalid', 'https://music.invalid/', 'https://music.invalid/web/'])('来源 %s 不会产生重复斜线或 /web 前缀', origin => {
    expect(adminApiUrls(origin)).toEqual({ base: 'https://music.invalid/api/admin', diagnostics: 'https://music.invalid/api/admin/diagnostics' })
  })
  it.each(['http://localhost:8080', 'https://[::1]:8443'])('保留来源 %s 的协议、主机与端口', origin => {
    expect(adminApiUrls(origin)).toEqual({ base: `${origin}/api/admin`, diagnostics: `${origin}/api/admin/diagnostics` })
  })
})

describe('管理员 API 的 AI 接入提示词', () => {
  it('包含完整基址、Bearer 占位符与能力发现和诊断接口', () => {
    const origin = 'https://music.invalid:8443'
    const prompt = adminApiPrompt(origin)
    expect(prompt).toContain(`管理员 API 基址：${origin}/api/admin`)
    expect(prompt).toContain('Authorization: Bearer <你的管理员 API Key>')
    expect(prompt).toContain('能力发现：GET /api/admin')
    expect(prompt).toContain(`完整地址：${origin}/api/admin`)
    expect(prompt).toContain('诊断快照：GET /api/admin/diagnostics')
    expect(prompt).toContain(`完整地址：${origin}/api/admin/diagnostics`)
    expect(prompt).not.toContain('/web/api')
  })
  it('明确管理员限制、只读排障顺序、错误检查与变更确认', () => {
    const prompt = adminApiPrompt('https://music.invalid')
    expect(prompt).toContain('管理员本人创建的个人 API key')
    expect(prompt).toContain('普通用户及其 API key 无权访问')
    expect(prompt.indexOf('1. 先请求能力发现接口')).toBeLessThan(prompt.indexOf('2. 再请求诊断快照'))
    expect(prompt).toContain('只读接口')
    expect(prompt).toContain('不要猜测接口路径或字段')
    expect(prompt).toContain('遇到 401')
    expect(prompt).toContain('遇到 403')
    expect(prompt).toContain('征得我明确确认')
    expect(prompt).toContain('不输出任何真实密钥')
  })
  it('来源中的凭据、查询密钥与片段不会进入地址或提示词', () => {
    const secret = 'fixture-private-key-not-for-output'
    const origin = `https://admin:${secret}@music.invalid/web/account?apiKey=${secret}#${secret}`
    expect(adminApiUrls(origin)).toEqual({ base: 'https://music.invalid/api/admin', diagnostics: 'https://music.invalid/api/admin/diagnostics' })
    expect(adminApiPrompt(origin)).not.toContain(secret)
    expect(adminApiPrompt(origin)).not.toContain('admin:')
    expect(adminApiPrompt(origin)).not.toContain('?apiKey=')
  })
})
