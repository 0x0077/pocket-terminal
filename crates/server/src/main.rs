mod auth;
mod chat;
mod cloudflare;
mod hosted;
mod http;
mod log;
mod native;
mod pairing;
mod remote;
mod tailscale;
mod tls;

use clap::Parser;
use std::{
    net::{SocketAddr, TcpListener},
    path::PathBuf,
};

type AppResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(
    version,
    about = "Pocket Terminal — 在手机上继续电脑终端里的工作",
    after_help = "示例：\n  pocket-terminal claude --continue     托管 Claude Code，自动选择 Tailscale 或 Cloudflare\n  pocket-terminal --tailscale zsh       指定通过 Tailscale 连接"
)]
struct Options {
    /// 默认仅监听本机 127.0.0.1:7443，被占用时自动换下一个端口；局域网监听须设置 --tls-host。
    #[arg(long)]
    listen: Option<SocketAddr>,
    /// 局域网 HTTPS 证书的 IP 或主机名；与 --remote 不同时使用。
    #[arg(long)]
    tls_host: Option<String>,
    /// 使用已有的公网 HTTPS 根地址直连，自动为该主机配置本机 TLS 并生成二维码。
    #[arg(long)]
    public_url: Option<String>,
    /// 启动临时 Cloudflare Tunnel（需要安装 cloudflared）。
    #[arg(long)]
    cloudflare: bool,
    /// 通过 Tailscale 私有网络连接：流量端到端加密，延迟低；手机需安装 Tailscale 并登录同一账号。
    #[arg(long)]
    tailscale: bool,
    /// 只在本机监听，不建立任何远程通道（调试用）。
    #[arg(long)]
    local: bool,
    /// 保存配对码、TLS 私钥和本地配对页面的目录。
    #[arg(long, default_value = ".pocket-terminal")]
    state_dir: PathBuf,
    /// 建立出站加密通道，手机可以使用移动数据连接。
    #[arg(long)]
    remote: bool,
    /// TCP 中继主机；--remote 必须显式指定，建议使用自有中继。
    #[arg(long)]
    relay: Option<String>,
    /// 从权限 600 的文件读取中继密钥；不会放入命令行或日志。
    #[arg(long)]
    relay_secret_file: Option<PathBuf>,
    /// 请求中继端口，0 表示首次连接自动分配；重连始终保留已分配端口。
    #[arg(long, default_value_t = 0)]
    remote_port: u16,
    /// 不自动打开本地配对页面（适合无界面运行和验证）。
    #[arg(long)]
    no_open: bool,
    /// 托管运行的程序及其参数，例如 `claude --continue`；手机实时查看和输入，锁屏可用。
    /// 未指定连接方式时自动选择：检测到 Tailscale 用 Tailscale，否则用 Cloudflare。
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "COMMAND"
    )]
    command: Vec<String>,
}

const DEFAULT_LISTEN: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 7443);
const PORT_ATTEMPTS: u16 = 32;

impl Options {
    fn listen(&self) -> SocketAddr {
        self.listen.unwrap_or(DEFAULT_LISTEN)
    }

    fn explicit_route(&self) -> bool {
        self.local
            || self.remote
            || self.cloudflare
            || self.tailscale
            || self.public_url.is_some()
            || self.tls_host.is_some()
            || !self.listen().ip().is_loopback()
    }

    fn choose_route(&mut self, tailnet: Option<std::net::Ipv4Addr>) {
        if self.command.is_empty() || self.explicit_route() {
            return;
        }
        if tailnet.is_some() {
            self.tailscale = true;
        } else {
            self.cloudflare = true;
        }
    }

    fn validate(&self) -> Result<(), &'static str> {
        if [
            self.local,
            self.remote,
            self.cloudflare,
            self.tailscale,
            self.public_url.is_some(),
        ]
        .into_iter()
        .filter(|enabled| *enabled)
        .count()
            > 1
        {
            return Err(
                "--local、--remote、--cloudflare、--tailscale、--public-url 只能选择一种连接方式",
            );
        }
        if self.tailscale {
            if self.tls_host.is_some() {
                return Err("Tailscale 网络已加密，不能同时使用 --tls-host");
            }
            if !self.listen().ip().is_loopback() || self.listen().port() == 0 {
                return Err(
                    "--tailscale 自动监听 Tailscale 地址，--listen 只用于指定端口，例如 127.0.0.1:7443",
                );
            }
        }
        if self.cloudflare || self.public_url.is_some() {
            if self.tls_host.is_some() {
                return Err("公网连接方式自动配置 TLS，不能同时使用 --tls-host");
            }
            if self.listen().port() == 0 {
                return Err("连接端口不能为 0");
            }
        }
        if self.cloudflare && !self.listen().ip().is_loopback() {
            return Err("Cloudflare 模式只允许监听回环地址，不能将本地 HTTP 暴露到网络");
        }
        if let Some(address) = &self.public_url {
            public_address(address)?;
        }
        if self.no_open
            && !(self.remote || self.cloudflare || self.tailscale || self.public_url.is_some())
        {
            return Err("--no-open 需要选择扫码连接方式");
        }
        if self.remote {
            if self.tls_host.is_some() {
                return Err("--remote 自动为中继主机启用 TLS，不能同时使用 --tls-host");
            }
            if !self.listen().ip().is_loopback() || self.listen().port() == 0 {
                return Err("--remote 要求 --listen 为回环地址且端口非 0，例如 127.0.0.1:7443");
            }
            let relay = self.relay.as_deref().ok_or(
                "--remote 必须显式指定 --relay <云服务器 IP 或主机名>；公共 bore.pub 当前未通过连通验证",
            )?;
            if !remote::valid_relay(relay) {
                return Err("--relay 只接受主机名或 IP，不含协议、端口、路径或凭据");
            }
        } else {
            if self.relay.is_some() || self.relay_secret_file.is_some() || self.remote_port != 0 {
                return Err("--relay、--relay-secret-file 和 --remote-port 需要同时启用 --remote");
            }
            if !self.listen().ip().is_loopback()
                && self.tls_host.is_none()
                && self.public_url.is_none()
            {
                return Err(
                    "跨设备访问必须使用 TLS：添加 --tls-host <电脑的局域网 IP>，或使用 --remote",
                );
            }
        }
        Ok(())
    }
}

fn bind_listener(first: SocketAddr, try_next: bool) -> std::io::Result<TcpListener> {
    let attempts = if try_next { PORT_ATTEMPTS } else { 1 };
    for port in (first.port()..=u16::MAX).take(attempts.into()) {
        match TcpListener::bind(SocketAddr::new(first.ip(), port)) {
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => continue,
            result => return result,
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AddrInUse,
        format!(
            "端口 {} 已被占用（可能有另一个 Pocket Terminal 在运行），请用 --listen 指定其他端口",
            first.port()
        ),
    ))
}

fn public_address(value: &str) -> Result<url::Url, &'static str> {
    let address =
        url::Url::parse(value).map_err(|_| "公网地址格式错误，需要 https://主机[:端口]")?;
    if address.scheme() != "https"
        || address.host().is_none()
        || !address.username().is_empty()
        || address.password().is_some()
        || address.path() != "/"
        || address.query().is_some()
        || address.fragment().is_some()
        || address.port() == Some(0)
    {
        return Err("公网地址必须为 HTTPS 根地址，不含用户名、密码、路径、查询或片段");
    }
    Ok(address)
}

fn show_pairing(
    directory: &std::path::Path,
    url: &str,
    token: &str,
    mode: pairing::Mode,
    no_open: bool,
) -> AppResult<()> {
    auth::prepare_directory(directory)?;
    let fingerprint = if matches!(mode, pairing::Mode::Cloudflare | pairing::Mode::Tailscale) {
        None
    } else {
        Some(pairing::certificate_fingerprint(
            &directory.join("certificate.pem"),
        )?)
    };
    let page = pairing::save(directory, url, token, fingerprint.as_deref(), mode)?;
    eprintln!("\n{}", pairing::terminal_qr(url, token)?);
    eprintln!("用手机相机扫描上方二维码（{}）", mode.label());
    eprintln!("Pocket Terminal 远程地址: {url}");
    eprintln!("本地配对页面: {}", page.display());
    if let Some(fingerprint) = fingerprint {
        eprintln!("TLS SHA-256: {fingerprint}");
    }
    eprintln!("电脑须保持开机联网；休眠或锁屏可能使操作不可用。");
    if !no_open && let Err(error) = pairing::open(&page) {
        eprintln!(
            "无法自动打开配对页面：{error}。请手动打开 {}",
            page.display()
        );
    }
    Ok(())
}

#[tokio::main]
async fn main() -> AppResult<()> {
    let mut options = Options::parse();
    options.choose_route(tailscale::address());
    run(options).await
}

async fn run(options: Options) -> AppResult<()> {
    options.validate()?;
    let relay_secret = options
        .relay_secret_file
        .as_deref()
        .map(remote::read_secret)
        .transpose()?;
    auth::prepare_directory(&options.state_dir)?;
    // Quick-tunnel domains get reassigned; a stale QR must not unlock a later tunnel.
    let token = if options.cloudflare {
        auth::fresh_token()?
    } else {
        auth::load_or_create_token(&options.state_dir)?
    };
    let direct = options
        .public_url
        .as_deref()
        .map(public_address)
        .transpose()?;
    let direct_host = direct
        .as_ref()
        .map(|address| match address.host().unwrap() {
            url::Host::Domain(host) => host.to_owned(),
            url::Host::Ipv4(host) => host.to_string(),
            url::Host::Ipv6(host) => host.to_string(),
        });
    let tailnet =
        if options.tailscale {
            Some(tailscale::address().ok_or(
                "没有检测到 Tailscale 地址：请先安装并登录 Tailscale，或改用 --cloudflare",
            )?)
        } else {
            None
        };
    let tls_directory = if options.cloudflare {
        options.state_dir.join("cloudflare")
    } else if tailnet.is_some() {
        options.state_dir.join("tailscale")
    } else if direct.is_some() {
        options.state_dir.join("direct")
    } else if options.remote {
        options.state_dir.join("remote")
    } else {
        options.state_dir.clone()
    };
    let tls_host = if options.remote {
        options.relay.as_deref()
    } else if direct.is_some() {
        direct_host.as_deref()
    } else {
        options.tls_host.as_deref()
    };
    let tls_config = if let Some(host) = tls_host {
        auth::prepare_directory(&tls_directory)?;
        Some(tls::configuration(&tls_directory, host).await?)
    } else {
        None
    };
    let slot = (!options.command.is_empty()).then(http::HostSlot::default);
    let hosting = slot.is_some();
    let app = http::router(
        match &slot {
            Some(slot) => http::Backend::Hosted(slot.clone()),
            None => http::Backend::Native(native::Desktop::new()),
        },
        token.clone(),
        if tls_config.is_some() || options.cloudflare {
            "https"
        } else {
            "http"
        },
    );

    // Bind before tunnelling so an occupied port never exposes another local service.
    let bind = match tailnet {
        Some(ip) => SocketAddr::new(ip.into(), options.listen().port()),
        None => options.listen(),
    };
    let listener = bind_listener(bind, options.listen.is_none())?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    let handle = axum_server::Handle::new();
    let server_handle = handle.clone();
    let server = async move {
        if let Some(config) = tls_config {
            axum_server::from_tcp_rustls(listener, config)?
                .handle(server_handle)
                .serve(app.into_make_service())
                .await
        } else {
            axum_server::from_tcp(listener)?
                .handle(server_handle)
                .serve(app.into_make_service())
                .await
        }
    };

    let ready = tokio::sync::Notify::new();
    let mut tunnel = None;
    let mut exit_code = None;
    let result = {
        let connection = async {
            handle.listening().await.ok_or("本地服务未能开始监听")?;
            if options.cloudflare {
                eprintln!("正在创建临时 Cloudflare Tunnel；公网 HTTPS 由 Cloudflare 终止。");
                tunnel = Some(cloudflare::start(address).await?);
                let active = tunnel.as_mut().unwrap();
                show_pairing(
                    &tls_directory,
                    active.url(),
                    &token,
                    pairing::Mode::Cloudflare,
                    options.no_open,
                )?;
                ready.notify_one();
                active.wait().await?;
            } else if let Some(ip) = tailnet {
                show_pairing(
                    &tls_directory,
                    &format!("http://{ip}:{}", address.port()),
                    &token,
                    pairing::Mode::Tailscale,
                    options.no_open,
                )?;
                ready.notify_one();
                std::future::pending::<()>().await;
            } else if let Some(direct) = &direct {
                show_pairing(
                    &tls_directory,
                    &direct.origin().ascii_serialization(),
                    &token,
                    pairing::Mode::Direct,
                    options.no_open,
                )?;
                ready.notify_one();
                eprintln!("请确认公网地址已路由到本机监听端口；程序不会修改路由器配置。");
                std::future::pending::<()>().await;
            } else if options.remote {
                let relay = options.relay.as_deref().ok_or("缺少中继地址")?;
                if relay == "bore.pub" {
                    eprintln!(
                        "公共 bore.pub 仅作实验用途，当前环境未通过握手验证，不保证可用。建议部署自有中继。"
                    );
                }
                let client =
                    remote::connect(address, relay, options.remote_port, relay_secret.as_deref())
                        .await?;
                let url = remote::public_url(relay, client.remote_port());
                show_pairing(
                    &tls_directory,
                    &url,
                    &token,
                    pairing::Mode::Relay,
                    options.no_open,
                )?;
                ready.notify_one();
                remote::maintain(client, address, relay, relay_secret.as_deref()).await;
            } else {
                if let Some(host) = tls_host {
                    eprintln!(
                        "Pocket Terminal: {}",
                        remote::public_url(host, address.port())
                    );
                    eprintln!("证书: {}", tls_directory.join("certificate.pem").display());
                    eprintln!("首次连接需要在手机上确认此电脑的自签名证书。");
                } else {
                    eprintln!("Pocket Terminal: http://{address}");
                }
                eprintln!("配对码文件: {}", options.state_dir.join("token").display());
                ready.notify_one();
                std::future::pending::<()>().await;
            }
            Ok::<(), Box<dyn std::error::Error>>(())
        };

        let hosted = async {
            let Some(slot) = &slot else {
                return std::future::pending().await;
            };
            ready.notified().await;
            let log = options.state_dir.join("pocket.log");
            log::redirect(&log)?;
            eprintln!(
                "托管启动 {}；Pocket Terminal 运行日志写入 {}",
                options.command.join(" "),
                log.display()
            );
            let raw = hosted::RawMode::enter();
            let (command, session) = if chat::wants_chat(&options.command) {
                let session = std::path::absolute(options.state_dir.join("claude-session.json"))?;
                (chat::with_session_hook(&options.command), Some(session))
            } else {
                (options.command.clone(), None)
            };
            let (host, mut child) =
                hosted::Host::spawn(&command, options.command.join(" "), session.as_deref())?;
            let _ = slot.set(host.clone());
            let mut resized =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
            let status = loop {
                tokio::select! {
                    status = child.wait() => break status?,
                    _ = resized.recv() => host.fit_local(),
                    _ = tick.tick() => host.release_if_unwatched(),
                }
            };
            drop(raw);
            host.drain(std::time::Duration::from_secs(1)).await;
            Ok::<i32, Box<dyn std::error::Error>>(status.code().unwrap_or(1))
        };

        tokio::pin!(server, connection, hosted);
        let (mut server_live, mut connection_live) = (true, true);
        loop {
            tokio::select! {
                result = &mut server, if server_live => {
                    let result: AppResult<()> = result.map_err(Into::into);
                    if !hosting {
                        break result;
                    }
                    server_live = false;
                    say!("本地服务已停止（{result:?}）；托管程序继续在电脑上运行。");
                }
                result = &mut connection, if connection_live => {
                    if !hosting {
                        break result;
                    }
                    connection_live = false;
                    if let Err(error) = result {
                        say!("远程连接已停止：{error}；托管程序继续在电脑上运行，重启后需重新扫码。");
                    }
                }
                code = &mut hosted => break code.map(|code| exit_code = Some(code)),
                signal = tokio::signal::ctrl_c(), if !hosting => {
                    signal?;
                    eprintln!("正在停止 Pocket Terminal 和远程通道；电脑上的原任务继续运行。");
                    break Ok(());
                }
            }
        }
    };
    handle.shutdown();
    if let Some(mut active) = tunnel {
        active.stop().await?;
    }
    if let Some(code) = exit_code {
        std::process::exit(code);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_port_moves_on_when_taken_but_an_explicit_one_does_not() {
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let first = taken.local_addr().unwrap();
        let next = bind_listener(first, true).unwrap();
        assert_ne!(next.local_addr().unwrap().port(), first.port());
        let error = bind_listener(first, false).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
    }

    #[test]
    fn public_modes_reject_unsafe_and_conflicting_configuration() {
        for args in [
            vec!["app", "--cloudflare", "--no-open"],
            vec![
                "app",
                "--public-url",
                "https://example.com:7443",
                "--listen",
                "0.0.0.0:7443",
            ],
        ] {
            assert!(Options::try_parse_from(args).unwrap().validate().is_ok());
        }
        for args in [
            vec!["app", "--cloudflare", "--listen", "0.0.0.0:7443"],
            vec!["app", "--cloudflare", "--listen", "127.0.0.1:0"],
            vec!["app", "--cloudflare", "--tls-host", "example.com"],
            vec!["app", "--cloudflare", "--remote", "--relay", "example.com"],
            vec!["app", "--cloudflare", "--public-url", "https://example.com"],
            vec!["app", "--public-url", "http://example.com"],
            vec![
                "app",
                "--public-url",
                "https://example.com",
                "--tls-host",
                "other.example",
            ],
        ] {
            assert!(Options::try_parse_from(args).unwrap().validate().is_err());
        }
        for address in [
            "https://user:pass@example.com",
            "https://example.com/path",
            "https://example.com?x=1",
            "https://example.com#x",
            "https://example.com:0",
        ] {
            assert!(public_address(address).is_err());
        }
        assert_eq!(
            public_address("https://[::1]:7443/")
                .unwrap()
                .origin()
                .ascii_serialization(),
            "https://[::1]:7443"
        );
    }

    #[test]
    fn hosting_picks_tailscale_first_and_respects_explicit_routes() {
        let tailnet = Some(std::net::Ipv4Addr::new(100, 100, 1, 2));
        let chosen = |args: &[&str], tailnet| {
            let mut options = Options::try_parse_from(args).unwrap();
            options.choose_route(tailnet);
            (options.tailscale, options.cloudflare, options.command)
        };
        assert_eq!(
            chosen(&["app", "claude", "--continue"], tailnet),
            (true, false, vec!["claude".into(), "--continue".into()])
        );
        assert!(chosen(&["app", "claude"], None).1);
        assert_eq!(
            chosen(&["app", "--cloudflare", "claude"], tailnet),
            (false, true, vec!["claude".into()])
        );
        assert_eq!(
            chosen(&["app", "--", "claude", "-p"], None).2,
            vec!["claude", "-p"]
        );
        assert!(!chosen(&["app"], tailnet).0);
        assert_eq!(
            chosen(&["app", "--local", "zsh"], tailnet),
            (false, false, vec!["zsh".into()])
        );
        assert!(
            Options::try_parse_from(["app", "--tailscale", "--cloudflare", "zsh"])
                .unwrap()
                .validate()
                .is_err()
        );
        assert!(
            Options::try_parse_from(["app", "--tailscale", "--listen", "0.0.0.0:7443", "zsh"])
                .unwrap()
                .validate()
                .is_err()
        );
    }

    #[test]
    fn remote_configuration_keeps_tls_local_and_rejects_conflicts() {
        assert!(
            Options::try_parse_from(["pocket-terminal", "--remote", "--relay", "relay.example"])
                .unwrap()
                .validate()
                .is_ok()
        );
        assert!(
            Options::try_parse_from(["pocket-terminal"])
                .unwrap()
                .validate()
                .is_ok()
        );
        for args in [
            vec!["pocket-terminal", "--remote"],
            vec!["pocket-terminal", "--remote", "--listen", "0.0.0.0:7443"],
            vec!["pocket-terminal", "--remote", "--listen", "127.0.0.1:0"],
            vec!["pocket-terminal", "--remote", "--tls-host", "localhost"],
            vec!["pocket-terminal", "--remote", "--relay", "https://bore.pub"],
            vec!["pocket-terminal", "--remote-port", "1234"],
            vec!["pocket-terminal", "--relay-secret-file", "private-file"],
            vec!["pocket-terminal", "--listen", "0.0.0.0:7443"],
        ] {
            assert!(Options::try_parse_from(args).unwrap().validate().is_err());
        }
    }
}
