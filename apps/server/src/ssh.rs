use crate::config::Config;
use anyhow::{Context, bail};
use russh::{
    Channel, ChannelId,
    keys::{Algorithm, HashAlg, PrivateKey, PublicKey, ssh_key::LineEnding},
    server::{self, Msg, Server as _, Session},
};
use sqlx::SqlitePool;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    process::{ChildStdin, Command},
    sync::Mutex,
};

#[derive(Clone)]
struct GitSsh {
    db: SqlitePool,
    repo_dir: PathBuf,
    inputs: Arc<Mutex<HashMap<ChannelId, ChildStdin>>>,
}
impl server::Server for GitSsh {
    type Handler = Self;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self {
        self.clone()
    }
}
impl server::Handler for GitSsh {
    type Error = anyhow::Error;
    async fn auth_publickey(
        &mut self,
        _: &str,
        key: &PublicKey,
    ) -> Result<server::Auth, Self::Error> {
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ssh_keys WHERE fingerprint=?")
            .bind(fingerprint)
            .fetch_one(&self.db)
            .await?;
        Ok(if exists > 0 {
            server::Auth::Accept
        } else {
            server::Auth::Reject {
                proceed_with_methods: None,
                partial_success: false,
            }
        })
    }
    async fn channel_open_session(
        &mut self,
        _: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }
    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data);
        let (service, slug) = parse_command(&command)?;
        let repo = self.repo_dir.join(format!("{slug}.git"));
        if !repo.is_dir() {
            session.channel_failure(channel)?;
            return Ok(());
        }
        let mut child = Command::new("git")
            .arg(service)
            .arg(&repo)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take().context("git stdin")?;
        let mut stdout = child.stdout.take().context("git stdout")?;
        let mut stderr = child.stderr.take().context("git stderr")?;
        self.inputs.lock().await.insert(channel, stdin);
        session.channel_success(channel)?;
        let handle = session.handle();
        tokio::spawn(async move {
            let stdout_handle = handle.clone();
            let stderr_handle = handle.clone();
            let stdout_task = tokio::spawn(async move {
                let mut buffer = vec![0; 32 * 1024];
                loop {
                    match stdout.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(size) => {
                            let _ = stdout_handle.data(channel, buffer[..size].to_vec()).await;
                        }
                    }
                }
            });
            let stderr_task = tokio::spawn(async move {
                let mut buffer = vec![0; 8 * 1024];
                loop {
                    match stderr.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(size) => {
                            let _ = stderr_handle
                                .extended_data(channel, 1, buffer[..size].to_vec())
                                .await;
                        }
                    }
                }
            });
            let status = child.wait().await.ok();
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            let code = status.and_then(|status| status.code()).unwrap_or(1) as u32;
            let _ = handle.exit_status_request(channel, code).await;
            let _ = handle.eof(channel).await;
            let _ = handle.close(channel).await;
        });
        Ok(())
    }
    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(input) = self.inputs.lock().await.get_mut(&channel) {
            input.write_all(data).await?;
        }
        Ok(())
    }
    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(mut input) = self.inputs.lock().await.remove(&channel) {
            input.shutdown().await?;
        }
        Ok(())
    }
}

pub async fn start(config: &Config, db: SqlitePool) -> anyhow::Result<String> {
    let key = host_key(&config.data_dir).await?;
    let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
    let ssh_config = Arc::new(server::Config {
        inactivity_timeout: Some(Duration::from_secs(3600)),
        auth_rejection_time: Duration::from_millis(200),
        keys: vec![key],
        ..Default::default()
    });
    let address = format!("{}:{}", config.ssh_host, config.ssh_port);
    let listener = TcpListener::bind(&address)
        .await
        .with_context(|| format!("failed to listen for SSH on {address}"))?;
    let mut server = GitSsh {
        db,
        repo_dir: config.repo_dir.clone(),
        inputs: Arc::new(Mutex::new(HashMap::new())),
    };
    tokio::spawn(async move {
        if let Err(error) = server.run_on_socket(ssh_config, &listener).await {
            tracing::error!(%error,"SSH server stopped");
        }
    });
    Ok(fingerprint)
}

async fn host_key(data: &Path) -> anyhow::Result<PrivateKey> {
    let dir = data.join("ssh");
    let path = dir.join("ssh_host_ed25519_key");
    if let Ok(value) = tokio::fs::read_to_string(&path).await {
        return Ok(PrivateKey::from_openssh(&value)?);
    }
    tokio::fs::create_dir_all(&dir).await?;
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?;
    tokio::fs::write(&path, key.to_openssh(LineEnding::LF)?.as_bytes()).await?;
    Ok(key)
}
fn parse_command(command: &str) -> anyhow::Result<(&'static str, String)> {
    let command = command.trim();
    let (service, path) = if let Some(v) = command.strip_prefix("git-upload-pack ") {
        ("upload-pack", v)
    } else if let Some(v) = command.strip_prefix("git-receive-pack ") {
        ("receive-pack", v)
    } else {
        bail!("unsupported SSH command")
    };
    let slug = path
        .trim()
        .trim_matches(|c| c == '\'' || c == '\"')
        .trim_start_matches('/')
        .trim_end_matches(".git");
    if slug.is_empty() || slug.contains("..") || slug.split('/').any(|part| part.is_empty()) {
        bail!("invalid repository path");
    }
    Ok((service, slug.into()))
}

pub fn parse_public_key(value: &str) -> anyhow::Result<(String, String)> {
    let key = PublicKey::from_openssh(value.trim())?;
    Ok((
        key.to_openssh()?,
        key.fingerprint(HashAlg::Sha256).to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn clones_and_pushes_with_an_authorized_key() {
        if Command::new("ssh-keygen").arg("-V").output().await.is_err() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let key = temp.path().join("client_key");
        let status = Command::new("ssh-keygen")
            .args([
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-f",
                key.to_string_lossy().as_ref(),
            ])
            .status()
            .await
            .unwrap();
        assert!(status.success());
        let public = tokio::fs::read_to_string(key.with_extension("pub"))
            .await
            .unwrap();
        let (public, fingerprint) = parse_public_key(&public).unwrap();
        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let config = Config {
            addr: ":0".into(),
            data_dir: temp.path().into(),
            repo_dir: temp.path().join("repos"),
            db_path: temp.path().join("app.db"),
            tmp_dir: temp.path().join("tmp"),
            max_blob_bytes: 1024,
            public_url: String::new(),
            ssh_enabled: true,
            ssh_port: port,
            ssh_host: "127.0.0.1".into(),
        };
        tokio::fs::create_dir_all(&config.repo_dir).await.unwrap();
        let repo = config.repo_dir.join("test/repo.git");
        tokio::fs::create_dir_all(repo.parent().unwrap())
            .await
            .unwrap();
        crate::git::run_plain(&["init", "--bare", repo.to_string_lossy().as_ref()])
            .await
            .unwrap();
        let db = crate::db::open(&config.db_path).await.unwrap();
        sqlx::query("INSERT INTO ssh_keys(name,fingerprint,public_key) VALUES('test',?,?)")
            .bind(fingerprint)
            .bind(public)
            .execute(&db)
            .await
            .unwrap();
        start(&config, db).await.unwrap();
        let destination = temp.path().join("clone");
        let ssh_command = format!(
            "ssh -i {} -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null",
            key.display()
        );
        let output = Command::new("git")
            .args([
                "clone",
                &format!("ssh://git@127.0.0.1:{port}/test/repo.git"),
                destination.to_string_lossy().as_ref(),
            ])
            .env("GIT_SSH_COMMAND", &ssh_command)
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(destination.join(".git").is_dir());
        tokio::fs::write(destination.join("README.md"), "# SSH test\n")
            .await
            .unwrap();
        for args in [
            vec!["-C", destination.to_str().unwrap(), "add", "README.md"],
            vec![
                "-C",
                destination.to_str().unwrap(),
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "initial",
            ],
            vec![
                "-C",
                destination.to_str().unwrap(),
                "push",
                "origin",
                "HEAD:main",
            ],
        ] {
            let output = Command::new("git")
                .args(args)
                .env("GIT_SSH_COMMAND", &ssh_command)
                .output()
                .await
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        crate::git::run(&repo, &["rev-parse", "--verify", "refs/heads/main"])
            .await
            .unwrap();
    }
}
