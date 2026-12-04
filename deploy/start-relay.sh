#!/bin/sh
set -eu

if [ -z "${CREDENTIALS_DIRECTORY:-}" ]; then
    echo "Start this service through systemd with LoadCredential=relay-secret." >&2
    exit 1
fi

secret_file="$CREDENTIALS_DIRECTORY/relay-secret"
if [ ! -f "$secret_file" ] || [ ! -r "$secret_file" ]; then
    echo "Relay credential file is missing or unreadable; refusing to start." >&2
    exit 1
fi

BORE_SECRET=$(cat "$secret_file")
case "$BORE_SECRET" in
    ''|*[!0-9a-fA-F]*)
        echo "Relay credential must be 64 hexadecimal characters; refusing to start." >&2
        exit 1
        ;;
esac
if [ "${#BORE_SECRET}" -ne 64 ]; then
    echo "Relay credential must be 64 hexadecimal characters; refusing to start." >&2
    exit 1
fi

export BORE_SECRET
exec /opt/pocket-relay/bin/bore server \
    --min-port 7443 --max-port 7443 \
    --bind-addr 0.0.0.0 --bind-tunnels 0.0.0.0
