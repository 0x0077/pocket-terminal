use std::{
    ffi::CStr,
    net::Ipv4Addr,
    path::Path,
    process::{Command, Stdio},
};

const CLI_CANDIDATES: [&str; 2] = [
    "tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
];

pub fn address() -> Option<Ipv4Addr> {
    from_cli().or_else(from_interfaces)
}

fn from_cli() -> Option<Ipv4Addr> {
    CLI_CANDIDATES.iter().find_map(|cli| {
        if cli.starts_with('/') && !Path::new(cli).exists() {
            return None;
        }
        let output = Command::new(cli)
            .args(["ip", "-4"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .find(is_tailnet)
    })
}

// Carrier-grade NAT shares 100.64.0.0/10, so only tunnel interfaces count without the CLI.
fn from_interfaces() -> Option<Ipv4Addr> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return None;
    }
    let mut found = None;
    let mut cursor = list;
    while let Some(entry) = unsafe { cursor.as_ref() } {
        cursor = entry.ifa_next;
        let Some(address) = (unsafe { entry.ifa_addr.as_ref() }) else {
            continue;
        };
        if i32::from(address.sa_family) != libc::AF_INET {
            continue;
        }
        let name = unsafe { CStr::from_ptr(entry.ifa_name) }.to_string_lossy();
        if !(name.starts_with("utun") || name.starts_with("tailscale")) {
            continue;
        }
        let ipv4 = unsafe { &*(entry.ifa_addr as *const libc::sockaddr_in) };
        let ip = Ipv4Addr::from(u32::from_be(ipv4.sin_addr.s_addr));
        if is_tailnet(&ip) {
            found = Some(ip);
            break;
        }
    }
    unsafe { libc::freeifaddrs(list) };
    found
}

pub fn is_tailnet(ip: &Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 100 && (64..128).contains(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_shared_address_block_is_a_tailnet() {
        assert!(is_tailnet(&Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_tailnet(&Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_tailnet(&Ipv4Addr::new(100, 128, 0, 1)));
        assert!(!is_tailnet(&Ipv4Addr::new(192, 168, 3, 70)));
        assert!(!is_tailnet(&Ipv4Addr::new(198, 18, 64, 245)));
    }

    #[test]
    fn detection_never_panics() {
        let _ = address();
    }
}
