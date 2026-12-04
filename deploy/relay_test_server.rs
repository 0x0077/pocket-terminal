use bore_cli::server::Server;
use std::net::{IpAddr, Ipv4Addr};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let secret = std::env::var("BORE_SECRET")
        .map_err(|_| "Set BORE_SECRET to a disposable integration-test value")?;
    if secret.len() < 32 {
        return Err("The disposable test secret must be at least 32 characters".into());
    }
    let mut server = Server::new(17445..=17445, Some(&secret));
    server.set_bind_addr(IpAddr::V4(Ipv4Addr::LOCALHOST));
    server.set_bind_tunnels(IpAddr::V4(Ipv4Addr::LOCALHOST));
    eprintln!("Local test relay: control 127.0.0.1:7835, tunnel 127.0.0.1:17445");
    server.listen().await?;
    Ok(())
}
