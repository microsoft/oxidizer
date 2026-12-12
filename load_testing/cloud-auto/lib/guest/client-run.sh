#!/usr/bin/env bash
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

set -Eeuo pipefail

finish() {
    local exit_code=$?
    trap - EXIT

    if [[ -n "${RESULT_DIR:-}" && -d "$RESULT_DIR" ]]; then
        set +e
        upload_exit_code=0
        while IFS= read -r -d '' file; do
            relative_path="${file#"${RESULT_DIR}/"}"
            /usr/local/bin/ox-blob-helper.sh upload \
                "$STORAGE_ACCOUNT" "$CONTAINER" "${JOB_ID}/${relative_path}" "$file"
            file_upload_exit_code=$?
            if ((file_upload_exit_code != 0)); then
                upload_exit_code=$file_upload_exit_code
            fi
        done < <(find "$RESULT_DIR" -type f -print0)
        set -e
        if ((upload_exit_code != 0)); then
            echo "Result upload failed with exit code $upload_exit_code." >&2
            if ((exit_code == 0)); then
                exit_code=$upload_exit_code
            fi
        fi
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
JOB_ID="$(jq -r '.JOB_ID // empty' <<<"$PAYLOAD_JSON")"
SERVER_URL="$(jq -r '.SERVER_URL // empty' <<<"$PAYLOAD_JSON")"
SERVER_RUNTIME="$(jq -r '.SERVER_RUNTIME // empty' <<<"$PAYLOAD_JSON")"
TLS="$(jq -r '.TLS // empty' <<<"$PAYLOAD_JSON")"

: "${STORAGE_ACCOUNT:?STORAGE_ACCOUNT is required.}"
: "${CONTAINER:?CONTAINER is required.}"
: "${JOB_ID:?JOB_ID is required.}"
: "${SERVER_URL:?SERVER_URL is required.}"
: "${SERVER_RUNTIME:?SERVER_RUNTIME is required.}"
: "${TLS:?TLS is required.}"

mapfile -d '' client_args < <(
    jq -j '.CLIENT_ARGS // [] | .[] | ., "\u0000"' <<<"$PAYLOAD_JSON"
)

RESULT_DIR="/var/tmp/ox-results/${JOB_ID}"
rm -rf "$RESULT_DIR"
install -d -m 0755 "$RESULT_DIR"
: >"${RESULT_DIR}/client.log"

probe_url="${SERVER_URL%/}/hello-world"
probe_ready=false
probe_deadline=$((SECONDS + 30))
probe_options=()
if [[ "$TLS" == false && "$SERVER_RUNTIME" == dotnet ]]; then
    probe_options+=(--http2-prior-knowledge)
fi
while ((SECONDS < probe_deadline)); do
    if curl -skf --max-time 5 "${probe_options[@]}" "$probe_url" \
        >>"${RESULT_DIR}/client.log" 2>&1; then
        probe_ready=true
        break
    fi
    sleep 1
done
if [[ "$probe_ready" != true ]]; then
    echo "Server probe failed after 30 seconds: $probe_url" | tee -a "${RESULT_DIR}/client.log" >&2
    exit 1
fi

set +e
pwsh -NoProfile -File /opt/ox-load-test/client.ps1 \
    "${client_args[@]}" \
    -OutputDir "$RESULT_DIR" \
    2>&1 | tee -a "${RESULT_DIR}/client.log"
client_exit_code=${PIPESTATUS[0]}
set -e

exit "$client_exit_code"
