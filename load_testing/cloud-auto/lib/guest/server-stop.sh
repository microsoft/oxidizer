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
JOB_ID="$(jq -r '.JOB_ID // empty' <<<"$PAYLOAD_JSON")"

: "${STORAGE_ACCOUNT:?STORAGE_ACCOUNT is required.}"
: "${CONTAINER:?CONTAINER is required.}"
: "${JOB_ID:?JOB_ID is required.}"

systemctl stop ox-load-server.service 2>/dev/null || true
log_path="/var/tmp/ox-server-${JOB_ID}.log"
invocation_id_file=/var/tmp/ox-load-server-invocation-id
capture_exit_code=0
invocation_id=
if [[ -e "$invocation_id_file" ]]; then
    invocation_id="$(<"$invocation_id_file")"
    rm -f -- "$invocation_id_file"
fi
if [[ -n "$invocation_id" ]]; then
    journalctl _SYSTEMD_INVOCATION_ID="$invocation_id" -n 2000 \
        --no-pager >"$log_path" || capture_exit_code=$?
else
    printf 'No server invocation ID was recorded for this job. Server journal entries were not captured.\n' \
        >"$log_path"
fi
if ((capture_exit_code != 0)); then
    exit "$capture_exit_code"
fi

/usr/local/bin/ox-blob-helper.sh upload \
    "$STORAGE_ACCOUNT" "$CONTAINER" "${JOB_ID}/server.log" "$log_path"
echo "Server log uploaded for job $JOB_ID."
