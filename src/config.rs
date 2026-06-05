use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default = "default_host")]
    pub host: String,

    #[serde(default = "default_port")]
    pub port: u16,

    #[serde(default = "default_http_port")]
    pub http_port: u16,

    pub tls: Option<TlsConfig>,

    #[serde(default, rename = "static")]
    pub static_: Vec<StaticConfig>,

    #[serde(default)]
    pub proxy: Vec<ProxyConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TlsConfig {
    pub domain: Option<String>,
    pub email: Option<String>,

    #[serde(default)]
    pub staging: bool,

    #[serde(default = "default_cache_dir")]
    pub cache_dir: PathBuf,

    pub cert_path: Option<PathBuf>,
    pub key_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StaticConfig {
    pub path: String,
    pub root: PathBuf,

    #[serde(default = "default_index")]
    pub index: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProxyConfig {
    pub path: String,
    pub upstreams: Vec<String>,

    #[serde(default = "default_balancer")]
    pub balancer: String,

    pub health_path: Option<String>,

    #[serde(default = "default_health_interval")]
    pub health_interval: u64,

    #[serde(default = "default_health_timeout")]
    pub health_timeout: u64,
}

fn default_host() -> String {
    "0.0.0.0".to_string()
}

fn default_port() -> u16 {
    443
}

fn default_http_port() -> u16 {
    80
}

fn default_cache_dir() -> PathBuf {
    PathBuf::from("./letsencrypt")
}

fn default_index() -> Vec<String> {
    vec!["index.html".to_string()]
}

fn default_balancer() -> String {
    "round-robin".to_string()
}

fn default_health_interval() -> u64 {
    30
}

fn default_health_timeout() -> u64 {
    5
}

impl Config {
    pub fn load(path: &str) -> anyhow::Result<Self> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("Failed to read config file '{}': {}", path, e))?;
        let config: Config = toml::from_str(&content)
            .map_err(|e| anyhow::anyhow!("Failed to parse config file: {}", e))?;
        Ok(config)
    }
}
