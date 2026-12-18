//! 设置写入与曲库展开共用同一个模板解析器，连接时仍由安全出站客户端逐跳检查。

use crate::template::parse_template;

pub(super) fn validate_template(value: &str) -> Result<(), &'static str> {
    if value.is_empty() {
        return Ok(());
    }
    parse_template(value).map(|_| ()).map_err(|_| {
        "必须为空串或公网标准端口 HTTP(S) 模板；占位符仅支持 title、artist、album、id、source、trackId、duration，且只能位于路径或查询值"
    })
}
