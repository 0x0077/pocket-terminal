use qrcode::{
    QrCode,
    render::{svg, unicode},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
};

pub fn certificate_fingerprint(path: &Path) -> io::Result<String> {
    let file = fs::File::open(path)?;
    let certificate = rustls_pemfile::certs(&mut BufReader::new(file))
        .next()
        .ok_or_else(|| io::Error::other("证书文件不包含 X.509 证书"))??;
    Ok(Sha256::digest(certificate.as_ref())
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":"))
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[derive(Clone, Copy)]
pub enum Mode {
    Direct,
    Relay,
    Cloudflare,
    Tailscale,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Direct => "自有公网直连",
            Mode::Relay => "自有中继",
            Mode::Cloudflare => "临时 Cloudflare Tunnel",
            Mode::Tailscale => "Tailscale 私有网络",
        }
    }
}

pub fn terminal_qr(url: &str, token: &str) -> io::Result<String> {
    Ok(QrCode::new(format!("{url}/#pair={token}").as_bytes())
        .map_err(io::Error::other)?
        .render::<unicode::Dense1x2>()
        .dark_color(unicode::Dense1x2::Light)
        .light_color(unicode::Dense1x2::Dark)
        .quiet_zone(true)
        .build())
}

fn html(url: &str, token: &str, fingerprint: Option<&str>, mode: Mode) -> io::Result<String> {
    let pairing_url = format!("{url}/#pair={token}");
    let qr = QrCode::new(pairing_url.as_bytes())
        .map_err(io::Error::other)?
        .render::<svg::Color>()
        .min_dimensions(320, 320)
        .dark_color(svg::Color("#102a3a"))
        .light_color(svg::Color("#ffffff"))
        .build();
    let safe_url = escape(url);
    let safe_pairing_url = escape(&pairing_url);
    let label = mode.label();
    let connection_note = match mode {
        Mode::Direct => {
            "使用你配置的公网地址；请确认路由器端口映射和防火墙已放行。公网地址或凭据变化后重新扫码。"
        }
        Mode::Relay => {
            "中继须持续运行。通道断开会尝试恢复原地址，不会自动重发任何终端输入；重新启动后请重新扫码。"
        }
        Mode::Cloudflare => {
            "临时地址随隧道关闭失效，重新启动会更换地址，请重新扫码。临时服务没有在线时间保证。"
        }
        Mode::Tailscale => {
            "手机须安装 Tailscale 并登录与电脑相同的账号，扫码前先在手机上打开 Tailscale 连接。"
        }
    };
    let security = if matches!(mode, Mode::Tailscale) {
        r#"<h2>通过 Tailscale 直连</h2><p>流量走 Tailscale 的 WireGuard 加密隧道，只有登录同一账号的设备能访问，不经过第三方解密。</p>"#.to_owned()
    } else if matches!(mode, Mode::Cloudflare) {
        r#"<h2>通过 Cloudflare 安全连接</h2><p>公网地址使用 Cloudflare 的受信任 HTTPS 证书，无需安装电脑的自签名证书。若浏览器仍提示证书异常，请停止连接。</p><p class="warning">Cloudflare 会解密并转发请求，可能接触终端内容与配对凭据。这不是手机到电脑的端到端加密。</p>"#.to_owned()
    } else {
        let fingerprint =
            escape(fingerprint.ok_or_else(|| io::Error::other("本机 TLS 配对缺少证书指纹"))?);
        format!(
            r#"<h2>首次连接：核对电脑证书</h2><p>手机会提示自签名证书尚未受信任。先查看证书详情，确认 SHA-256 指纹与下方完全一致，再继续访问。如果浏览器无法展示指纹，请停止连接，不要盲目忽略证书警告。</p><div class="code">{fingerprint}</div><p class="muted">TLS 在电脑上终止，核对证书用于确认连接的是这台电脑。</p>"#
        )
    };
    Ok(format!(
        r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="referrer" content="no-referrer"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'">
<title>Pocket Terminal · 手机配对</title>
<style>
:root{{font-family:-apple-system,BlinkMacSystemFont,sans-serif;color:#152b39;background:#eef4f7;font-size:16px}}
body{{margin:0;padding:40px 20px}}main{{max-width:680px;margin:auto;background:white;border:1px solid #dce5eb;border-radius:24px;padding:32px;box-shadow:0 12px 40px #102a3a12}}
.brand{{color:#047c70;font-size:14px;letter-spacing:.14em;font-weight:700}}h1{{font-size:30px;letter-spacing:-.04em;margin:14px 0}}p,li{{line-height:1.7}}.muted{{color:#556d7c}}.qr{{text-align:center;margin:24px auto}}svg{{max-width:100%;height:auto}}.address{{word-break:break-all;background:#f0f6f7;border-radius:12px;padding:14px}}.code{{font-family:ui-monospace,monospace;font-size:14px;overflow-wrap:anywhere;background:#edf3f6;padding:16px;border-radius:12px;line-height:1.8}}.warning{{background:#fff5db;border:1px solid #f0d797;padding:14px 18px;border-radius:12px}}a{{color:#047c70}}h2{{font-size:18px;margin-top:28px}}li{{margin-bottom:8px}}@media(max-width:500px){{body{{padding:16px 12px}}main{{padding:22px}}h1{{font-size:26px}}}}
</style></head><body><main>
<div class="brand">POCKET TERMINAL · {label}</div><h1>把正在运行的终端带出门</h1>
<p class="muted">保持电脑上的服务运行，用手机相机扫描二维码。手机可以使用移动数据，无需和电脑连接同一 Wi-Fi。</p>
<div class="qr">{qr}</div>
<p class="address">连接地址：<a href="{safe_pairing_url}" rel="noreferrer">{safe_url}</a></p>
<p class="warning">这张二维码包含控制电脑的配对凭据。只用自己的手机扫码，不转发二维码、此页面或配对链接。</p>
{security}
<h2>出门前确认</h2><ul>
<li>先关闭手机 Wi-Fi，用移动数据打开页面，验证可以配对和读取一个可丢弃的终端任务。</li>
<li>电脑必须开机、联网且本服务持续运行。关机、休眠或合盖进入睡眠后，手机不能连接。</li>
<li>macOS 锁屏时，终端界面操作可能不可用。需要控制时保持电脑处于可操作状态。</li>
<li>{connection_note}</li>
</ul><p class="muted">按服务终端中的 Ctrl+C 停止远程连接。此配对文件仅保存在电脑本地。</p>
</main></body></html>"#
    ))
}

pub fn save(
    directory: &Path,
    url: &str,
    token: &str,
    fingerprint: Option<&str>,
    mode: Mode,
) -> io::Result<PathBuf> {
    let path = directory.join("pairing.html");
    match fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() || metadata.file_type().is_symlink() => {
            return Err(io::Error::other("配对页面必须是真实文件，不能是符号链接"));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let page = html(url, token, fingerprint, mode)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temporary.write_all(page.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary.persist(&path).map_err(|error| error.error)?;
    Ok(path)
}

pub fn open(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let result = std::process::Command::new("open").arg(path).status()?;
        if result.success() {
            Ok(())
        } else {
            Err(io::Error::other("系统浏览器未能打开配对页面"))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Err(io::Error::other("请手动用浏览器打开配对页面"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_is_in_fragment_and_dynamic_html_is_escaped() {
        let rendered = html(
            "https://relay.example:1234",
            "test-pairing-code",
            Some("AA:<>&\"'"),
            Mode::Relay,
        )
        .unwrap();
        assert!(rendered.contains("href=\"https://relay.example:1234/#pair=test-pairing-code\""));
        assert!(!rendered.contains("?pair="));
        assert!(rendered.contains("<svg"));
        assert!(!rendered.contains("<script"));
        assert!(rendered.contains("AA:&lt;&gt;&amp;&quot;&#39;"));
        let escaped = html(
            "https://host/\"<fake>&",
            "test",
            Some("fingerprint"),
            Mode::Relay,
        )
        .unwrap();
        assert!(!escaped.contains("<fake>"));
        assert!(escaped.contains("&quot;&lt;fake&gt;&amp;"));
    }

    #[test]
    fn connection_modes_describe_the_correct_trust_boundary() {
        let cloud = html(
            "https://test.trycloudflare.com",
            "test",
            None,
            Mode::Cloudflare,
        )
        .unwrap();
        assert!(cloud.contains("临时 Cloudflare Tunnel"));
        assert!(cloud.contains("不是手机到电脑的端到端加密"));
        assert!(!cloud.contains("SHA-256"));
        let direct = html("https://example.com", "test", Some("AA"), Mode::Direct).unwrap();
        assert!(direct.contains("自有公网直连"));
        assert!(direct.contains("SHA-256"));
        assert!(html("https://example.com", "test", None, Mode::Direct).is_err());
    }

    #[test]
    fn page_updates_atomically_and_stays_private() {
        let directory = tempfile::tempdir().unwrap();
        let path = save(
            directory.path(),
            "https://host:1234",
            "first",
            Some("AA"),
            Mode::Relay,
        )
        .unwrap();
        save(
            directory.path(),
            "https://host:1234",
            "second",
            Some("BB"),
            Mode::Relay,
        )
        .unwrap();
        let page = fs::read_to_string(&path).unwrap();
        assert!(page.contains("#pair=second"));
        assert!(!page.contains("#pair=first"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_page_is_rejected_without_overwriting_target() {
        let directory = tempfile::tempdir().unwrap();
        let protected = directory.path().join("other");
        fs::write(&protected, "keep me").unwrap();
        std::os::unix::fs::symlink(&protected, directory.path().join("pairing.html")).unwrap();
        assert!(
            save(
                directory.path(),
                "https://host",
                "test",
                Some("AA"),
                Mode::Relay
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(protected).unwrap(), "keep me");
    }
}
