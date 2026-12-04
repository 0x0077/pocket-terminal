#!/bin/sh
set -eu
umask 077

if [ "$(id -u)" -ne 0 ]; then
    echo "Run this installer as root on the Linux relay server." >&2
    exit 1
fi
for tool in cargo systemctl openssl install; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "Required command is unavailable: $tool" >&2
        exit 1
    fi
done

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
credential=/etc/pocket-relay/relay-secret
if [ -L /etc/pocket-relay ] || [ -L "$credential" ]; then
    echo "Credential paths cannot be symbolic links." >&2
    exit 1
fi

install -d -m 755 /opt/pocket-relay /opt/pocket-relay/bin
cargo install bore-cli --version '=0.6.0' --locked --root /opt/pocket-relay
chmod 755 /opt/pocket-relay/bin/bore
install -d -m 700 /etc/pocket-relay
if [ ! -e "$credential" ]; then
    openssl rand -hex 32 > "$credential"
fi
if [ ! -f "$credential" ]; then
    echo "Credential path must be a regular file." >&2
    exit 1
fi
chmod 600 "$credential"
chown root:root "$credential"
install -d -m 755 /usr/local/libexec
install -m 755 "$script_dir/start-relay.sh" /usr/local/libexec/pocket-relay-start
install -m 644 "$script_dir/pocket-relay.service" /etc/systemd/system/pocket-relay.service
systemctl daemon-reload
systemctl enable --now pocket-relay.service
echo "Relay installed. Control TCP: 7835; forwarded TLS TCP: 7443."
echo "Credential is stored at /etc/pocket-relay/relay-secret (not printed)."
echo "Allow those two TCP ports in the server firewall and cloud security group."
