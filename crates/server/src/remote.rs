use bore_cli::client::Client;
use std::{
    net::{IpAddr, SocketAddr},
    path::Path,
    time::Duration,
};
use tokio::time::{Instant, sleep};

pub fn valid_relay(host: &str) -> bool {
    if host.parse::<IpAddr>().is_ok() {
        return true;
    }
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

pub fn public_url(relay: &str, port: u16) -> String {
    if relay.contains(':') {
        format!("https://[{relay}]:{port}")
    } else {
        format!("https://{relay}:{port}")
    }
}

pub fn read_secret(path: &Path) -> Result<String, String> {
    let contents = crate::auth::read_private(path)
        .map_err(|error| format!("无法读取中继密钥文件（须为权限 600 的普通文件）：{error}"))?;
    let secret = contents.trim();
    if !(32..=512).contains(&secret.len()) || !secret.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(
            "中继密钥须为 32–512 字节的非空白 ASCII 文本；建议使用 64 位随机十六进制值".into(),
        );
    }
    Ok(secret.to_owned())
}

pub async fn connect(
    local: SocketAddr,
    relay: &str,
    port: u16,
    secret: Option<&str>,
) -> Result<Client, String> {
    let client = Client::new(&local.ip().to_string(), local.port(), relay, port, secret)
        .await
        .map_err(|error| format!("无法建立远程通道：{error}"))?;
    verify_port(port, client.remote_port())?;
    Ok(client)
}

fn verify_port(requested: u16, assigned: u16) -> Result<(), String> {
    if assigned == 0 || (requested != 0 && requested != assigned) {
        Err("中继返回了不同端口，已拒绝切换地址。请检查中继或原端口占用。".into())
    } else {
        Ok(())
    }
}

fn retry_delay(attempt: u32) -> Duration {
    Duration::from_secs((1_u64 << attempt.min(5)).min(30))
}

pub async fn maintain(mut client: Client, local: SocketAddr, relay: &str, secret: Option<&str>) {
    let port = client.remote_port();
    let mut attempt = 0_u32;
    loop {
        let started = Instant::now();
        match client.listen().await {
            Ok(()) => crate::say!("远程通道已断开，手机暂时无法连接。"),
            Err(error) => crate::say!("远程通道已断开：{error}"),
        }
        if started.elapsed() >= Duration::from_secs(60) {
            attempt = 0;
        }
        loop {
            let delay = retry_delay(attempt);
            crate::say!(
                "{} 秒后重连原地址 {}；终端输入不会重发。",
                delay.as_secs(),
                public_url(relay, port)
            );
            sleep(delay).await;
            attempt = attempt.saturating_add(1);
            match connect(local, relay, port, secret).await {
                Ok(reconnected) => {
                    client = reconnected;
                    crate::say!("远程通道已恢复：{}", public_url(relay, port));
                    break;
                }
                Err(error) => crate::say!("{error}；继续保留原端口 {port}。"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_secret_is_private_and_never_echoed_in_errors() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("relay-secret");
        let secret = "a".repeat(64);
        crate::auth::write_private(&path, format!("{secret}\n").as_bytes()).unwrap();
        assert_eq!(read_secret(&path).unwrap(), secret);
        std::fs::write(&path, "short-test-value").unwrap();
        let error = read_secret(&path).unwrap_err();
        assert!(!error.contains("short-test-value"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(&path, &secret).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(read_secret(&path).is_err());
        }
    }

    #[tokio::test]
    #[ignore = "isolated TCP test; requires localhost:7835 to be free"]
    async fn authenticated_relay_forwards_tcp_and_rejects_wrong_secret() {
        use bore_cli::server::Server;
        use std::net::{IpAddr, Ipv4Addr};
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::{TcpListener, TcpStream},
            time::timeout,
        };

        let control_check = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 7835))
            .expect("test requires an unused localhost:7835");
        drop(control_check);
        let local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let local_address = local.local_addr().unwrap();
        let secret = "disposable-integration-test-secret-0001";
        let mut relay = Server::new(0..=0, Some(secret));
        relay.set_bind_addr(IpAddr::V4(Ipv4Addr::LOCALHOST));
        relay.set_bind_tunnels(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let relay_task = tokio::spawn(relay.listen());
        timeout(Duration::from_secs(2), async {
            loop {
                if TcpStream::connect((Ipv4Addr::LOCALHOST, 7835))
                    .await
                    .is_ok()
                {
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("local test relay failed to start");

        assert!(
            connect(local_address, "127.0.0.1", 0, Some("incorrect-secret"))
                .await
                .is_err()
        );
        let client = connect(local_address, "127.0.0.1", 0, Some(secret))
            .await
            .unwrap();
        let port = client.remote_port();
        let client_task = tokio::spawn(client.listen());
        let echo_task = tokio::spawn(async move {
            let (mut stream, _) = local.accept().await.unwrap();
            let mut bytes = [0_u8; 13];
            stream.read_exact(&mut bytes).await.unwrap();
            stream.write_all(&bytes).await.unwrap();
        });
        timeout(Duration::from_secs(5), async {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .await
                .unwrap();
            stream.write_all(b"pocket-echo-1").await.unwrap();
            let mut reply = [0_u8; 13];
            stream.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply, b"pocket-echo-1");
        })
        .await
        .expect("authenticated TCP round trip timed out");
        echo_task.await.unwrap();
        client_task.abort();
        relay_task.abort();
        let _ = client_task.await;
        let _ = relay_task.await;
    }

    #[test]
    fn reconnect_keeps_the_original_port() {
        assert!(verify_port(0, 50000).is_ok());
        assert!(verify_port(50000, 50000).is_ok());
        assert!(verify_port(50000, 50001).is_err());
        assert!(verify_port(0, 0).is_err());
        let delays: Vec<u64> = (0..8).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(retry_delay(u32::MAX).as_secs(), 30);
    }

    #[test]
    fn relay_must_be_a_host_without_url_or_credentials() {
        for host in ["bore.pub", "relay.example.com", "127.0.0.1", "::1"] {
            assert!(valid_relay(host));
        }
        for host in [
            "",
            "https://bore.pub",
            "bore.pub:7835",
            "host/route",
            "a@bore.pub",
            "a\nb",
            "-host",
            "a..b",
            "<script>",
        ] {
            assert!(!valid_relay(host));
        }
        assert_eq!(public_url("::1", 1234), "https://[::1]:1234");
    }
}
