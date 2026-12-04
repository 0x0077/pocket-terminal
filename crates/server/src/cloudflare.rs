use std::{net::SocketAddr, path::PathBuf, process::Stdio, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::{Child, ChildStderr, Command},
    task::JoinHandle,
    time::timeout,
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Tunnel {
    child: Child,
    url: String,
    drain: Option<JoinHandle<()>>,
    _directory: TempDir,
}

impl Tunnel {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub async fn wait(&mut self) -> Result<(), String> {
        let status = self
            .child
            .wait()
            .await
            .map_err(|error| format!("无法等待 cloudflared 进程：{error}"))?;
        self.stop_drain().await;
        Err(format!(
            "Cloudflare 临时隧道已退出（{status}）。重新启动后需要使用新地址。"
        ))
    }

    pub async fn stop(&mut self) -> Result<(), String> {
        let running = self
            .child
            .try_wait()
            .map_err(|error| format!("无法检查 cloudflared 进程：{error}"))?
            .is_none();
        if running {
            self.child
                .start_kill()
                .map_err(|error| format!("无法停止 cloudflared 进程：{error}"))?;
        }
        self.child
            .wait()
            .await
            .map_err(|error| format!("无法回收 cloudflared 进程：{error}"))?;
        self.stop_drain().await;
        Ok(())
    }

    async fn stop_drain(&mut self) {
        if let Some(task) = self.drain.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Some(task) = self.drain.take() {
            task.abort();
        }
    }
}

pub async fn start(local: SocketAddr) -> Result<Tunnel, String> {
    if !local.ip().is_loopback() || local.port() == 0 {
        return Err("临时隧道只允许转发端口非 0 的回环 HTTP 服务".into());
    }
    let executable = find_executable()?;
    let directory = tempfile::Builder::new()
        .prefix("pocket-cloudflared-")
        .tempdir()
        .map_err(|error| format!("无法创建 cloudflared 隔离配置目录：{error}"))?;
    let command = isolated_command(executable, local, &directory)?;
    launch(command, directory, STARTUP_TIMEOUT).await
}

fn find_executable() -> Result<PathBuf, String> {
    let paths =
        std::env::var_os("PATH").ok_or("PATH 中找不到 cloudflared，请先安装官方 cloudflared")?;
    let name = if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    };
    for directory in std::env::split_paths(&paths) {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return candidate
                .canonicalize()
                .map_err(|error| format!("无法定位 cloudflared 可执行文件：{error}"));
        }
    }
    Err("PATH 中找不到 cloudflared，请先安装官方 cloudflared".into())
}

fn isolated_command(
    executable: PathBuf,
    local: SocketAddr,
    directory: &TempDir,
) -> Result<Command, String> {
    let config = directory.path().join("config.yml");
    std::fs::write(&config, "{}\n")
        .map_err(|error| format!("无法写入 cloudflared 隔离配置：{error}"))?;
    let mut command = Command::new(executable);
    // Clean env + empty config so inherited tunnel, credential or no-TLS-verify settings cannot apply.
    command
        .env_clear()
        .current_dir(directory.path())
        .arg("tunnel")
        .arg("--config")
        .arg(config)
        .arg("--origincert")
        .arg(directory.path().join("unused-origin.pem"))
        .arg("--no-autoupdate")
        .arg("--url")
        .arg(format!("http://{local}"))
        .arg("--metrics")
        .arg("127.0.0.1:0")
        .arg("--output")
        .arg("json")
        .arg("--loglevel")
        .arg("info")
        .arg("--transport-loglevel")
        .arg("warn")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SYSTEMROOT") {
        command.env("SYSTEMROOT", root);
    }
    Ok(command)
}

async fn launch(
    mut command: Command,
    directory: TempDir,
    limit: Duration,
) -> Result<Tunnel, String> {
    command.kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动 cloudflared：{error}"))?;
    let stderr = child.stderr.take().ok_or("无法读取 cloudflared 启动状态")?;
    let mut lines = BufReader::new(stderr).lines();
    let result = match timeout(limit, wait_ready(&mut child, &mut lines)).await {
        Ok(result) => result,
        Err(_) => Err(
            "Cloudflare 临时隧道启动超时：未同时获得有效访问地址和已注册连接。请检查电脑网络。"
                .into(),
        ),
    };
    let url = match result {
        Ok(url) => url,
        Err(error) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(error);
        }
    };
    // Keep draining, otherwise cloudflared blocks on a full stderr pipe.
    let drain = tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    Ok(Tunnel {
        child,
        url,
        drain: Some(drain),
        _directory: directory,
    })
}

async fn wait_ready(
    child: &mut Child,
    lines: &mut Lines<BufReader<ChildStderr>>,
) -> Result<String, String> {
    let mut progress = Progress::default();
    loop {
        tokio::select! {
            status = child.wait() => {
                let status = status.map_err(|error| format!("无法读取 cloudflared 退出状态：{error}"))?;
                return Err(format!("cloudflared 在隧道就绪前退出（{status}）。未发布访问地址。"));
            }
            line = lines.next_line() => {
                match line.map_err(|_| "无法读取 cloudflared 启动日志")? {
                    Some(line) => progress.observe(&line),
                    None => return Err("cloudflared 启动输出已结束，但隧道尚未就绪。未发布访问地址。".into()),
                }
                if let Some(url) = progress.ready_url() {
                    if let Some(status) = child.try_wait().map_err(|_| "无法检查 cloudflared 运行状态")? {
                        return Err(format!("cloudflared 在隧道就绪时已退出（{status}）。未发布访问地址。"));
                    }
                    return Ok(url.to_owned());
                }
            }
        }
    }
}

#[derive(Default)]
struct Progress {
    url: Option<String>,
    registered: bool,
}

impl Progress {
    fn observe(&mut self, line: &str) {
        let json = serde_json::from_str::<serde_json::Value>(line).ok();
        let message = json
            .as_ref()
            .and_then(|value| value.get("message"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or(line);
        if message == "Registered tunnel connection"
            || message
                .split_once(" INF ")
                .is_some_and(|(_, rest)| rest.starts_with("Registered tunnel connection "))
        {
            self.registered = true;
        }
        for word in message.split_whitespace() {
            if let Some(url) = parse_url(word.trim_matches(|c: char| "|\"'()<>".contains(c))) {
                self.url = Some(url);
            }
        }
    }

    fn ready_url(&self) -> Option<&str> {
        if self.registered {
            self.url.as_deref()
        } else {
            None
        }
    }
}

fn parse_url(value: &str) -> Option<String> {
    let authority = value.strip_prefix("https://")?;
    let host = authority.strip_suffix('/').unwrap_or(authority);
    let label = host.strip_suffix(".trycloudflare.com")?;
    if label.is_empty()
        || label.len() > 63
        || label.starts_with('-')
        || label.ends_with('-')
        || !label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return None;
    }
    Some(format!("https://{host}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_announcement_alone_is_not_readiness() {
        let mut progress = Progress::default();
        progress.observe(
            r#"{"level":"info","message":"| https://sample-terminal.trycloudflare.com |"}"#,
        );
        assert!(progress.ready_url().is_none());
        progress.observe(r#"{"level":"error","message":"failed to register tunnel connection"}"#);
        assert!(progress.ready_url().is_none());
        progress
            .observe(r#"{"level":"info","connIndex":0,"message":"Registered tunnel connection"}"#);
        assert_eq!(
            progress.ready_url(),
            Some("https://sample-terminal.trycloudflare.com")
        );
    }

    #[test]
    fn rejects_lookalike_or_credential_bearing_urls() {
        for url in [
            "http://sample.trycloudflare.com",
            "https://trycloudflare.com",
            "https://sample.trycloudflare.com.evil.test",
            "https://sample.trycloudflare.com@evil.test",
            "https://user:secret@sample.trycloudflare.com",
            "https://sample.trycloudflare.com:443",
            "https://sample.trycloudflare.com/path",
            "https://sample.trycloudflare.com/#pair=secret",
            "https://a.b.trycloudflare.com",
            "https://-bad.trycloudflare.com",
        ] {
            assert!(parse_url(url).is_none());
        }
        assert_eq!(
            parse_url("https://one-2.trycloudflare.com/"),
            Some("https://one-2.trycloudflare.com".into())
        );
    }

    #[test]
    fn configuration_is_isolated_and_never_disables_tls_validation() {
        let directory = tempfile::tempdir().unwrap();
        let command = isolated_command(
            PathBuf::from("/test/cloudflared"),
            "127.0.0.1:7443".parse().unwrap(),
            &directory,
        )
        .unwrap();
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|arg| arg == "--no-autoupdate"));
        assert!(args.iter().any(|arg| arg == "http://127.0.0.1:7443"));
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--no-tls-verify" || arg == "run")
        );
        assert_eq!(
            std::fs::read_to_string(directory.path().join("config.yml")).unwrap(),
            "{}\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn process_exit_before_registration_is_an_error() {
        let directory = tempfile::tempdir().unwrap();
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "printf '%s\\n' '{\"message\":\"https://sample.trycloudflare.com\"}' >&2; exit 7",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let result = launch(command, directory, Duration::from_secs(2)).await;
        assert!(result.is_err());
        let error = result.err().unwrap();
        assert!(!error.contains("https://sample.trycloudflare.com"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_reaps_the_registered_child() {
        let directory = tempfile::tempdir().unwrap();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf '%s\\n' '{\"message\":\"https://sample.trycloudflare.com\"}' '{\"message\":\"Registered tunnel connection\"}' >&2; exec /bin/sleep 60"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut tunnel = launch(command, directory, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(tunnel.url(), "https://sample.trycloudflare.com");
        tunnel.stop().await.unwrap();
        assert!(tunnel.child.try_wait().unwrap().is_some());
    }

    #[tokio::test]
    async fn non_loopback_origin_is_rejected_before_spawning() {
        assert!(start("0.0.0.0:7443".parse().unwrap()).await.is_err());
        assert!(start("127.0.0.1:0".parse().unwrap()).await.is_err());
    }
}
