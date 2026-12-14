#!/usr/bin/env bash
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

set -Eeuo pipefail

export PATH="/root/.cargo/bin:$PATH"

scratch_directory=
finish() {
    local exit_code=$?
    trap - EXIT
    if [[ -n "$scratch_directory" && -d "$scratch_directory" ]]; then
        rm -rf -- "$scratch_directory" || true
    fi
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
SOURCE_BLOB="$(jq -r '.SOURCE_BLOB // empty' <<<"$PAYLOAD_JSON")"
EXPECTED_SOURCE_SHA256="$(jq -r '.EXPECTED_SOURCE_SHA256 // empty' <<<"$PAYLOAD_JSON")"
ARCHITECTURE="$(jq -r '.ARCHITECTURE // empty' <<<"$PAYLOAD_JSON")"

: "${STORAGE_ACCOUNT:?STORAGE_ACCOUNT is required.}"
: "${CONTAINER:?CONTAINER is required.}"
: "${SOURCE_BLOB:?SOURCE_BLOB is required.}"
: "${EXPECTED_SOURCE_SHA256:?EXPECTED_SOURCE_SHA256 is required.}"
: "${ARCHITECTURE:?ARCHITECTURE must be x64 or arm64.}"

case "$ARCHITECTURE" in
    x64)
        [[ "$(uname -m)" == x86_64 ]] ||
            { echo "ARCHITECTURE x64 does not match $(uname -m)." >&2; exit 2; }
        ;;
    arm64)
        [[ "$(uname -m)" == aarch64 ]] ||
            { echo "ARCHITECTURE arm64 does not match $(uname -m)." >&2; exit 2; }
        ;;
    *)
        echo "Unsupported ARCHITECTURE: $ARCHITECTURE" >&2
        exit 2
        ;;
esac

# Installs native build dependencies only when this VM lacks the required commands.
ensure_build_toolchain() {
    if ! command -v cargo >/dev/null 2>&1 ||
        ! command -v gcc >/dev/null 2>&1 ||
        ! command -v cmake >/dev/null 2>&1 ||
        ! command -v clang >/dev/null 2>&1 ||
        ! command -v pkg-config >/dev/null 2>&1 ||
        ! command -v rsync >/dev/null 2>&1; then
        apt-get update
        DEBIAN_FRONTEND=noninteractive apt-get install -y \
            build-essential pkg-config libssl-dev cmake clang rsync
    fi

    if ! command -v rustup >/dev/null 2>&1; then
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs |
            sh -s -- -y --profile minimal --default-toolchain none
    fi
}

build_root=/var/tmp/ox-build
source_directory="$build_root/src"
target_directory="$build_root/target"
stage_directory="$build_root/bundle-stage"

ensure_build_toolchain
install -d -m 0755 "$build_root"
scratch_directory="$(mktemp -d /var/tmp/ox-build-transfer.XXXXXX)"
source_archive="$scratch_directory/$(basename "$SOURCE_BLOB")"

/usr/local/bin/ox-blob-helper.sh download \
    "$STORAGE_ACCOUNT" "$CONTAINER" "$SOURCE_BLOB" "$source_archive"

actual_source_sha256="$(sha256sum "$source_archive" | cut -d' ' -f1)"
if [[ "$actual_source_sha256" != "$EXPECTED_SOURCE_SHA256" ]]; then
    echo "Source SHA-256 mismatch: expected $EXPECTED_SOURCE_SHA256, received $actual_source_sha256" >&2
    exit 1
fi

fresh_source="$scratch_directory/source"
install -d -m 0755 "$fresh_source"
tar -xzf "$source_archive" -C "$fresh_source"
install -d -m 0755 "$source_directory"
rsync -a --delete "$fresh_source/" "$source_directory/"

(
    cd "$source_directory"
    rustup show active-toolchain
    CARGO_TARGET_DIR="$target_directory" \
        cargo build --release -p http_load_client -p http_load_server
)

rm -rf "$stage_directory"
install -d -m 0755 "$stage_directory/bin/$ARCHITECTURE"
install -m 0755 "$target_directory/release/http_load_client" \
    "$stage_directory/bin/$ARCHITECTURE/http_load_client"
install -m 0755 "$target_directory/release/http_load_server" \
    "$stage_directory/bin/$ARCHITECTURE/http_load_server"

if [[ -d "$source_directory/load_testing/bin/$ARCHITECTURE" ]]; then
    # .NET publishes into the staging overlay, while Cargo-produced Rust binaries remain authoritative and cannot be replaced by that payload.
    cp -a --no-clobber "$source_directory/load_testing/bin/$ARCHITECTURE/." \
        "$stage_directory/bin/$ARCHITECTURE/"
fi

cp -a "$source_directory/load_testing/client.ps1" \
    "$source_directory/load_testing/server.ps1" "$stage_directory/"
cp -a "$source_directory/load_testing/lib" \
    "$source_directory/load_testing/test_data" "$stage_directory/"

bundle_path="$scratch_directory/bundle.tar.gz"
tar -czf "$bundle_path" -C "$stage_directory" .
bundle_sha256="$(sha256sum "$bundle_path" | cut -d' ' -f1)"
bundle_blob="bundle-$bundle_sha256.tar.gz"

/usr/local/bin/ox-blob-helper.sh upload \
    "$STORAGE_ACCOUNT" "$CONTAINER" "$bundle_blob" "$bundle_path"

printf '__OX_BUNDLE_SHA256__=%s\n' "$bundle_sha256"
printf '__OX_BUNDLE_BLOB__=%s\n' "$bundle_blob"
