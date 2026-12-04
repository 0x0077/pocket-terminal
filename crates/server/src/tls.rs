use crate::auth::{read_private, write_private};
use axum_server::tls_rustls::RustlsConfig;
use std::{fs, path::Path};

pub async fn configuration(
    directory: &Path,
    host: &str,
) -> Result<RustlsConfig, Box<dyn std::error::Error>> {
    if host.is_empty() || host.contains('/') || host.contains(char::is_whitespace) {
        return Err("--tls-host 只接受 IP 或主机名，不含协议、路径或空格".into());
    }
    let cert_path = directory.join("certificate.pem");
    let key_path = directory.join("private-key.pem");
    let host_path = directory.join("certificate-host");
    if cert_path.exists() || key_path.exists() || host_path.exists() {
        let saved_host = fs::read_to_string(&host_path)?;
        if saved_host.trim() != host {
            return Err("TLS 主机名与已保存证书不同；请使用原主机名，或指定新的 --state-dir 生成另一套配对凭据".into());
        }
        read_private(&key_path)?;
    } else {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec![host.to_owned(), "localhost".to_owned()])?;
        write_private(&key_path, signing_key.serialize_pem().as_bytes())?;
        write_private(&cert_path, cert.pem().as_bytes())?;
        write_private(&host_path, host.as_bytes())?;
    }
    Ok(RustlsConfig::from_pem_file(cert_path, key_path).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn certificates_are_reused_and_host_mismatch_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        configuration(directory.path(), "127.0.0.1").await.unwrap();
        let certificate = fs::read(directory.path().join("certificate.pem")).unwrap();
        configuration(directory.path(), "127.0.0.1").await.unwrap();
        assert_eq!(
            certificate,
            fs::read(directory.path().join("certificate.pem")).unwrap()
        );
        assert!(
            configuration(directory.path(), "192.168.1.10")
                .await
                .is_err()
        );
    }
}
