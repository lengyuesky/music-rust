export function adminApiUrls(origin: string): { base: string; diagnostics: string } {
  const base = `${new URL(origin).origin}/api/admin`
  return { base, diagnostics: `${base}/diagnostics` }
}

export function adminApiPrompt(origin: string): string {
  const { base, diagnostics } = adminApiUrls(origin)
  return `请通过管理员 API 帮我排查音乐服务问题，先读取证据，再提出最小修复建议。

管理员 API 基址：${base}
认证请求头：Authorization: Bearer <你的管理员 API Key>
仅使用管理员本人创建的个人 API key；普通用户及其 API key 无权访问。请由本地客户端安全注入密钥，不要让我在 AI 对话中粘贴真实密钥，也不要将密钥放入 URL、提示词或日志。

能力发现：GET /api/admin
完整地址：${base}
诊断快照：GET /api/admin/diagnostics
完整地址：${diagnostics}

排障步骤：
1. 先请求能力发现接口，确认当前版本公开的接口、方法与参数；不要猜测接口路径或字段。
2. 再请求诊断快照，检查设置、插件、音源实例及最近播放诊断，按响应中的故障信息定位问题。
3. 需要补充证据时，仅调用能力发现列出的只读接口，并说明依据、可能原因及验证步骤；不要批量抓取无关用户数据。
4. 遇到 401，检查 Bearer 请求头及密钥是否有效、过期或撤销；遇到 403，确认密钥所属账户当前仍是管理员。不要尝试绕过权限。
5. 修改配置、重启、安装或卸载、删除及恢复等操作必须先说明影响并征得我明确确认，再按已公开的接口执行。
6. 输出结论时区分已验证事实与推测；对用户信息、口令、密钥及签名地址脱敏，不输出任何真实密钥。`
}
