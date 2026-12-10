#!/usr/bin/env bash
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

set -Eeuo pipefail

finish() {
    local exit_code=$?
    trap - EXIT
    printf '__OX_EXIT_CODE__=%s\n' "$exit_code"
    exit "$exit_code"
}
trap finish EXIT

PAYLOAD_B64=${1:?payload is required.}
pad=$(( (4 - ${#PAYLOAD_B64} % 4) % 4 ))
padding=''
if ((pad > 0)); then
    printf -v padding '%*s' "$pad" ''
    padding=${padding// /=}
fi
PAYLOAD_JSON="$(printf '%s%s' "$PAYLOAD_B64" "$padding" | base64 --decode)"

STORAGE_ACCOUNT="$(jq -r '.STORAGE_ACCOUNT // empty' <<<"$PAYLOAD_JSON")"
CONTAINER="$(jq -r '.CONTAINER // empty' <<<"$PAYLOAD_JSON")"
BLOB_NAME="$(jq -r '.BLOB_NAME // empty' <<<"$PAYLOAD_JSON")"
EXPECTED_SHA256="$(jq -r '.EXPECTED_SHA256 // empty' <<<"$PAYLOAD_JSON")"
SERVER_PRIVATE_IP="$(jq -r '.SERVER_PRIVATE_IP // empty' <<<"$PAYLOAD_JSON")"
ROLE="$(jq -r '.ROLE // empty' <<<"$PAYLOAD_JSON")"

: "${STORAGE_ACCOUNT:?STORAGE_ACCOUNT is required.}"
: "${CONTAINER:?CONTAINER is required.}"
: "${BLOB_NAME:?BLOB_NAME is required.}"
: "${EXPECTED_SHA256:?EXPECTED_SHA256 is required.}"
: "${ROLE:?ROLE must be server or client.}"
: "${SERVER_PRIVATE_IP:?SERVER_PRIVATE_IP is required.}"

case "$ROLE" in
    server|client) ;;
    *) echo "Unsupported ROLE: $ROLE" >&2; exit 2 ;;
esac

archive="/var/tmp/$(basename "$BLOB_NAME")"
unpack_dir="/var/tmp/ox-bundle-unpack-${RANDOM}-$$"

/usr/local/bin/ox-blob-helper.sh download \
    "$STORAGE_ACCOUNT" "$CONTAINER" "$BLOB_NAME" "$archive"

actual_sha256="$(sha256sum "$archive" | cut -d' ' -f1)"
if [[ "$actual_sha256" != "$EXPECTED_SHA256" ]]; then
    echo "Bundle SHA-256 mismatch: expected $EXPECTED_SHA256, received $actual_sha256" >&2
    exit 1
fi

install -d -m 0755 "$unpack_dir"
tar -xzf "$archive" -C "$unpack_dir"

systemctl stop ox-load-server.service 2>/dev/null || true
previous_directory=/opt/ox-load-test.previous
rm -rf "$previous_directory"
if [[ -d /opt/ox-load-test ]]; then
    mv /opt/ox-load-test "$previous_directory"
fi
if ! mv "$unpack_dir" /opt/ox-load-test; then
    mv "$previous_directory" /opt/ox-load-test 2>/dev/null || true
    exit 1
fi
rm -rf "$previous_directory"
chmod +x /opt/ox-load-test/bin/*/* 2>/dev/null || true
chmod +x /opt/ox-load-test/*.ps1 /opt/ox-load-test/lib/*.ps1 2>/dev/null || true

if [[ "$ROLE" == server ]]; then
    openssl req -x509 -newkey rsa:2048 -nodes -days 7 \
        -keyout /opt/ox-load-test/key.pem \
        -out /opt/ox-load-test/cert.pem \
        -subj '/CN=oxidizer-cloud-load-test' \
        -addext "subjectAltName=IP:127.0.0.1,DNS:localhost,IP:${SERVER_PRIVATE_IP}"
    openssl pkcs12 -export \
        -out /opt/ox-load-test/cert.pfx \
        -inkey /opt/ox-load-test/key.pem \
        -in /opt/ox-load-test/cert.pem \
        -passout pass:
fi

rm -f "$archive"
printf 'Bundle %s deployed for %s on %s.\n' "$actual_sha256" "$ROLE" "$(uname -m)"
