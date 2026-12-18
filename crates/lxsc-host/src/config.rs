use std::{collections::HashMap, env, fs, io::ErrorKind, net::SocketAddr, path::PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use ipnet::IpNet;
use serde::{Deserialize, de::IgnoredAny};
use url::Url;

const DEFAULT_DATA_DIR: &str = "./data";
const DEFAULT_PLUGIN_INDEX: &str =
    "https://raw.githubusercontent.com/lengyuesky/music-rust/main/plugins/index.json";

// 不派生 Debug，以免启动配置中的凭据被写入日志。
#[derive(Clone)]
pub struct Config {
    pub listen: String,
    pub data_dir: PathBuf,
    pub admin_user: String,
    pub admin_password: String,
    pub proxy: Option<String>,
    pub secret_key: Option<String>,
    pub trust_proxy: bool,
    pub trusted_proxies: Vec<IpNet>,
    pub log_level: String,
    pub plugin_index: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:8080".into(),
            data_dir: DEFAULT_DATA_DIR.into(),
            admin_user: "admin".into(),
            admin_password: String::new(),
            proxy: None,
            secret_key: None,
            trust_proxy: false,
            trusted_proxies: Vec::new(),
            log_level: "info".into(),
            plugin_index: DEFAULT_PLUGIN_INDEX.into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
struct FileConfig {
    listen: String,
    admin_user: String,
    admin_password: Option<String>,
    proxy: Option<String>,
    secret_key: Option<String>,
    trust_proxy: bool,
    trusted_proxies: Vec<String>,
    log_level: String,
    plugin_index: String,
}

impl Default for FileConfig {
    fn default() -> Self {
        let config = Config::default();
        Self {
            listen: config.listen,
            admin_user: config.admin_user,
            admin_password: None,
            proxy: config.proxy,
            secret_key: config.secret_key,
            trust_proxy: config.trust_proxy,
            trusted_proxies: Vec::new(),
            log_level: config.log_level,
            plugin_index: config.plugin_index,
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        Self::load_with(|key| match env::var(key) {
            Ok(value) => Ok(Some(value)),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(env::VarError::NotUnicode(_)) => bail!("{key} 不是有效 UTF-8"),
        })
    }

    fn load_with(mut get_env: impl FnMut(&str) -> Result<Option<String>>) -> Result<Self> {
        let data_dir = get_env("LXSC_DATA_DIR")?.map_or_else(
            || PathBuf::from(DEFAULT_DATA_DIR),
            |value| PathBuf::from(value.trim()),
        );
        ensure!(!data_dir.as_os_str().is_empty(), "LXSC_DATA_DIR 不能为空");
        let data_dir = if data_dir.is_absolute() {
            data_dir
        } else {
            env::current_dir()
                .context("读取当前工作目录")?
                .join(data_dir)
        };
        let path = data_dir.join("config.yaml");
        let mut config = match fs::read(&path) {
            Ok(contents) => {
                // 只探测顶层键，避免其他配置的类型错误掩盖迁移提示。
                if serde_yaml::from_slice::<HashMap<String, IgnoredAny>>(&contents)
                    .is_ok_and(|keys| keys.contains_key("data_dir"))
                {
                    bail!(
                        "配置 {} 不接受 data_dir，请改用环境变量 LXSC_DATA_DIR",
                        path.display()
                    );
                }
                serde_yaml::from_slice::<Option<FileConfig>>(&contents)
                    .map_err(|error| match error.location() {
                        // 解析器错误可能包含字段原值，不回显口令或代理凭据。
                        Some(location) => anyhow!(
                            "配置 {} 格式无效（第 {} 行、第 {} 列）",
                            path.display(),
                            location.line(),
                            location.column()
                        ),
                        None => anyhow!("配置 {} 格式无效", path.display()),
                    })?
                    .unwrap_or_default()
            }
            Err(error) if error.kind() == ErrorKind::NotFound => FileConfig::default(),
            Err(error) => {
                return Err(error).with_context(|| format!("读取配置 {}", path.display()));
            }
        };
        if let Some(value) = get_env("LXSC_LISTEN")? {
            config.listen = value;
        }
        if let Some(value) = get_env("LXSC_ADMIN_USER")? {
            config.admin_user = value;
        }
        if let Some(value) = get_env("LXSC_ADMIN_PASSWORD")? {
            config.admin_password = Some(value);
        }
        if let Some(value) = get_env("LXSC_PROXY")? {
            config.proxy = Some(value);
        }
        if let Some(value) = get_env("LXSC_SECRET_KEY")? {
            config.secret_key = Some(value);
        }
        if let Some(value) = get_env("LXSC_TRUST_PROXY")? {
            config.trust_proxy = match value.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => true,
                "false" | "0" => false,
                _ => bail!("LXSC_TRUST_PROXY 必须为 true、false、1 或 0"),
            };
        }
        if let Some(value) = get_env("LXSC_TRUSTED_PROXIES")? {
            config.trusted_proxies = if value.trim().is_empty() {
                Vec::new()
            } else {
                value.split(',').map(str::to_owned).collect()
            };
        }
        if let Some(value) = get_env("LXSC_LOG_LEVEL")? {
            config.log_level = value;
        }
        if let Some(value) = get_env("LXSC_PLUGIN_INDEX")? {
            config.plugin_index = value;
        }
        config.finish(data_dir)
    }
}

impl FileConfig {
    fn finish(self, data_dir: PathBuf) -> Result<Config> {
        let log_level = self.log_level.trim().to_ascii_lowercase();
        ensure!(
            matches!(log_level.as_str(), "error" | "warn" | "info" | "debug"),
            "log_level 必须为 error、warn、info 或 debug"
        );
        let trusted_proxies = self
            .trusted_proxies
            .iter()
            .map(|value| {
                let prefix = value
                    .trim()
                    .parse::<IpNet>()
                    .map_err(|_| anyhow!("可信代理网段无效：{value:?}"))?;
                if let IpNet::V6(prefix) = prefix {
                    ensure!(
                        prefix.addr().to_ipv4_mapped().is_none(),
                        "可信代理网段不接受 IPv4 映射 IPv6：{value:?}"
                    );
                }
                Ok(prefix.trunc())
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            !self.trust_proxy || !trusted_proxies.is_empty(),
            "启用 trust_proxy 必须配置 trusted_proxies 可信代理网段"
        );
        let proxy = self
            .proxy
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        if let Some(proxy) = &proxy {
            validate_url(proxy, "proxy", &["http", "https", "socks5", "socks5h"])?;
        }
        let plugin_index = self.plugin_index.trim().to_owned();
        validate_url(&plugin_index, "plugin_index", &["http", "https"])?;
        let admin_user = self.admin_user;
        let admin_password = self.admin_password.unwrap_or_default();
        ensure!(!admin_user.trim().is_empty(), "admin_user 不能为空");
        if !admin_password.is_empty() {
            validate_admin_credentials(&admin_user, &admin_password)?;
        }
        Ok(Config {
            listen: normalize_listen(&self.listen)?,
            data_dir,
            admin_user,
            admin_password,
            proxy,
            secret_key: self.secret_key.filter(|value| !value.is_empty()),
            trust_proxy: self.trust_proxy,
            trusted_proxies,
            log_level,
            plugin_index,
        })
    }
}

pub(crate) fn validate_admin_credentials(user: &str, password: &str) -> Result<()> {
    ensure!(!user.trim().is_empty(), "admin_user 不能为空");
    let password = password.trim();
    ensure!(
        password.chars().count() >= 12 && password != user.trim(),
        "admin_password 或 LXSC_ADMIN_PASSWORD 须至少 12 个字符，且不同于用户名"
    );
    Ok(())
}

fn normalize_listen(value: &str) -> Result<String> {
    let value = value.trim();
    let address = if let Some(port) = value.strip_prefix(':').filter(|port| !port.contains(':')) {
        format!("0.0.0.0:{port}")
    } else {
        value.to_owned()
    };
    if address.parse::<SocketAddr>().is_ok() {
        return Ok(address);
    }
    // 主机名在实际绑定时再解析；这里不做任何网络访问。
    let is_hostname_with_port = address.rsplit_once(':').is_some_and(|(host, port)| {
        !host.is_empty()
            && host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
            && port.parse::<u16>().is_ok()
    });
    ensure!(
        is_hostname_with_port,
        "listen 必须为主机:端口、[IPv6]:端口或 :端口"
    );
    Ok(address)
}

fn validate_url(value: &str, field: &str, schemes: &[&str]) -> Result<()> {
    ensure!(
        Url::parse(value).is_ok_and(|url| schemes.contains(&url.scheme()) && url.has_host()),
        "{field} 必须是有效的 {} URL",
        schemes.join(" / ")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_defaults_and_environment_overrides() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join("config.yaml"),
            "listen: 127.0.0.1:1234\nadmin_user: editor\nadmin_password: a-long-value\nproxy: http://localhost:3128\nsecret_key: configured\ntrust_proxy: true\ntrusted_proxies: ['127.0.0.9/8']\nlog_level: warn\nplugin_index: https://example.test/plugins.json\n",
        )?;
        let config = Config::load_with(|key| {
            Ok(match key {
                "LXSC_DATA_DIR" => Some(dir.path().to_string_lossy().into_owned()),
                "LXSC_LISTEN" => Some(":0".into()),
                "LXSC_PROXY" | "LXSC_SECRET_KEY" | "LXSC_ADMIN_PASSWORD" => Some(String::new()),
                "LXSC_TRUSTED_PROXIES" => Some(" 192.0.2.123/24,2001:db8::2/64 ".into()),
                _ => None,
            })
        })?;
        assert_eq!(config.listen, "0.0.0.0:0");
        assert_eq!(config.data_dir, dir.path());
        assert_eq!(config.admin_user, "editor");
        assert!(config.admin_password.is_empty());
        assert!(config.proxy.is_none());
        assert!(config.secret_key.is_none());
        assert!(config.trust_proxy);
        assert_eq!(
            config.trusted_proxies,
            ["192.0.2.0/24".parse::<IpNet>()?, "2001:db8::/64".parse()?]
        );
        assert_eq!(config.log_level, "warn");
        assert_eq!(config.plugin_index, "https://example.test/plugins.json");
        let empty = tempfile::tempdir()?;
        let config = Config::load_with(|key| {
            Ok((key == "LXSC_DATA_DIR").then(|| empty.path().to_string_lossy().into_owned()))
        })?;
        assert_eq!(config.listen, "0.0.0.0:8080");
        assert_eq!(config.admin_user, "admin");
        assert!(!config.trust_proxy);
        assert!(config.trusted_proxies.is_empty());
        assert_eq!(config.plugin_index, DEFAULT_PLUGIN_INDEX);
        Ok(())
    }

    #[test]
    fn rejects_data_dir_in_yaml_even_with_an_environment_override() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.yaml");
        for yaml in [
            "data_dir: ignored",
            "data_dir:",
            "\"data_dir\": [one, two]\nlisten: [invalid]",
        ] {
            fs::write(&path, yaml)?;
            let Err(error) = Config::load_with(|key| {
                Ok((key == "LXSC_DATA_DIR").then(|| dir.path().to_string_lossy().into_owned()))
            }) else {
                panic!("应拒绝 YAML 中的 data_dir");
            };
            let message = error.to_string();
            assert!(message.contains("不接受 data_dir"));
            assert!(message.contains("改用环境变量 LXSC_DATA_DIR"));
        }
        Ok(())
    }

    #[test]
    fn resolves_relative_data_dir_against_the_working_directory() -> Result<()> {
        let dir = tempfile::tempdir_in(env::current_dir()?)?;
        fs::write(dir.path().join("config.yaml"), "admin_user: editor")?;
        let name = dir.path().file_name().context("缺少临时目录名")?;
        let config = Config::load_with(|key| {
            Ok((key == "LXSC_DATA_DIR").then(|| name.to_string_lossy().into_owned()))
        })?;
        assert_eq!(config.data_dir, dir.path());
        assert_eq!(config.admin_user, "editor");
        Ok(())
    }

    #[test]
    fn rejects_invalid_yaml_and_proxy_networks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let load = || {
            Config::load_with(|key| {
                Ok((key == "LXSC_DATA_DIR").then(|| dir.path().to_string_lossy().into_owned()))
            })
        };
        let path = dir.path().join("config.yaml");
        for yaml in [
            "trust_proxy: [",
            "trust_proxy: true",
            "trusted_proxies: [192.0.2.1]",
            "trusted_proxies: ['::ffff:192.0.2.1/120']",
            "trusted_proxies: ['192.0.2.0/33']",
        ] {
            fs::write(&path, yaml)?;
            assert!(load().is_err(), "应拒绝 {yaml}");
        }
        Ok(())
    }

    #[test]
    fn validates_supplied_credentials_without_changing_them() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let name = "  long-username  ";
        let load = |password: &str| {
            Config::load_with(|key| {
                Ok(match key {
                    "LXSC_DATA_DIR" => Some(dir.path().to_string_lossy().into_owned()),
                    "LXSC_ADMIN_USER" => Some(name.into()),
                    "LXSC_ADMIN_PASSWORD" => Some(password.into()),
                    _ => None,
                })
            })
        };
        assert!(Config::default().admin_password.is_empty());
        assert!(load("")?.admin_password.is_empty());
        assert!(load(" 十一十一十一十一十一一 ").is_err());
        assert!(load("   ").is_err());
        assert!(load("long-username").is_err());
        let password = "  十二十二十二十二十二十二  ";
        let config = load(password)?;
        assert_eq!(config.admin_user, name);
        assert_eq!(config.admin_password, password);
        Ok(())
    }
}
