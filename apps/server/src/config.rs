use std::{env, path::PathBuf};

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Config {
    pub addr: String,
    pub data_dir: PathBuf,
    pub repo_dir: PathBuf,
    pub db_path: PathBuf,
    pub tmp_dir: PathBuf,
    pub max_blob_bytes: u64,
    pub public_url: String,
    pub ssh_enabled: bool,
    pub ssh_port: u16,
    pub ssh_host: String,
}

impl Config {
    pub fn load() -> Self {
        let data_dir = PathBuf::from(value("GITBASE_DATA", "./data"));
        Self {
            addr: value("GITBASE_ADDR", ":3000"),
            repo_dir: data_dir.join("repos"),
            db_path: data_dir.join("app.db"),
            tmp_dir: data_dir.join("tmp"),
            data_dir,
            max_blob_bytes: number("GITBASE_MAX_BLOB_BYTES", 5 * 1024 * 1024),
            public_url: value("GITBASE_PUBLIC_URL", ""),
            ssh_enabled: boolean("SSH_ENABLED", false),
            ssh_port: number("SSH_PORT", 2222),
            ssh_host: value("SSH_HOST", "0.0.0.0"),
        }
    }
}

fn value(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.into())
}

fn number<T>(key: &str, default: T) -> T
where
    T: std::str::FromStr,
{
    env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn boolean(key: &str, default: bool) -> bool {
    match env::var(key)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}
