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

PORT="$(jq -r '.PORT // empty' <<<"$PAYLOAD_JSON")"
TLS="$(jq -r '.TLS // empty' <<<"$PAYLOAD_JSON")"
SERVER_RUNTIME="$(jq -r '.SERVER_RUNTIME // empty' <<<"$PAYLOAD_JSON")"
LOGICAL_LATENCY="$(jq -r '.LOGICAL_LATENCY // empty' <<<"$PAYLOAD_JSON")"
PROCESSORS="$(jq -r '.PROCESSORS // empty' <<<"$PAYLOAD_JSON")"

: "${PORT:?PORT is required.}"
: "${TLS:?TLS must be true or false.}"
: "${SERVER_RUNTIME:?SERVER_RUNTIME must be rust or dotnet.}"
: "${LOGICAL_LATENCY:=}"
: "${PROCESSORS:=}"

architecture="$(uname -m)"
case "$architecture" in
    x86_64) architecture=x64 ;;
    aarch64) architecture=arm64 ;;
    *) echo "Unsupported architecture: $architecture" >&2; exit 1 ;;
esac

# Counts the logical processors selected by the CPU list without counting overlaps twice.
count_processors() {
    local processors=$1
    local processor_part range_start range_end processor_index
    local -a processor_parts=()
    local -A selected_processors=()

    IFS=',' read -r -a processor_parts <<<"$processors"
    for processor_part in "${processor_parts[@]}"; do
        if [[ "$processor_part" == *-* ]]; then
            range_start=${processor_part%%-*}
            range_end=${processor_part##*-}
            for ((processor_index = range_start; processor_index <= range_end; processor_index++)); do
                selected_processors["$processor_index"]=1
            done
        else
            selected_processors["$processor_part"]=1
        fi
    done
    printf '%s' "${#selected_processors[@]}"
}

processor_count=
if [[ -n "$PROCESSORS" ]]; then
    processor_count="$(count_processors "$PROCESSORS")"
fi

runner=/usr/local/sbin/ox-run-server.sh
{
    printf '%s\n' '#!/usr/bin/env bash' 'set -Eeuo pipefail'
    printf 'cd /opt/ox-load-test\n'

    command_path=
    command_args=()
    case "$SERVER_RUNTIME" in
        rust)
            command_path="/opt/ox-load-test/bin/${architecture}/http_load_server"
            command_args=(--port "$PORT" --serving-layer axum)
            if [[ "$TLS" == true ]]; then
                command_args+=(--cert /opt/ox-load-test/cert.pem --key /opt/ox-load-test/key.pem)
            elif [[ "$TLS" != false ]]; then
                echo "TLS must be true or false." >&2
                exit 2
            fi
            ;;
        dotnet)
            command_path="/opt/ox-load-test/bin/${architecture}/http_load_server_dotnet"
            command_args=(--port "$PORT")
            if [[ "$TLS" == true ]]; then
                printf '%s\n' \
                    "export ASPNETCORE_Kestrel__Certificates__Default__Path=/opt/ox-load-test/cert.pfx" \
                    "export ASPNETCORE_Kestrel__Certificates__Default__Password="
                command_args+=(--tls)
            elif [[ "$TLS" != false ]]; then
                echo "TLS must be true or false." >&2
                exit 2
            fi
            ;;
        *)
            echo "Unsupported SERVER_RUNTIME: $SERVER_RUNTIME" >&2
            exit 2
            ;;
    esac

    if [[ -n "$LOGICAL_LATENCY" ]]; then
        command_args+=(--logical-latency "$LOGICAL_LATENCY")
    fi
    if [[ -n "$processor_count" ]]; then
        command_args+=(--processors "$processor_count")
    fi

    printf 'exec'
    if [[ -n "$PROCESSORS" ]]; then
        # taskset needs the original CPU ranges, while the benchmark allocation needs their deduplicated count, matching load_testing/server.ps1.
        printf ' taskset --cpu-list %q' "$PROCESSORS"
    fi
    printf ' %q' "$command_path"
    printf ' %q' "${command_args[@]}"
    printf '\n'
} >"$runner"
chmod 0755 "$runner"

systemctl daemon-reload
invocation_id_file=/var/tmp/ox-load-server-invocation-id
rm -f -- "$invocation_id_file"
systemctl restart ox-load-server.service
invocation_id="$(systemctl show -p InvocationID --value ox-load-server.service || true)"
if [[ -n "$invocation_id" ]]; then
    printf '%s\n' "$invocation_id" >"$invocation_id_file"
fi

for attempt in {1..15}; do
    if systemctl is-active --quiet ox-load-server.service; then
        if command -v ss >/dev/null 2>&1 && ss -ltn | grep -qE "[:.]${PORT}[[:space:]]"; then
            echo "Load server is active on port $PORT."
            exit 0
        fi
        if curl -skf --max-time 2 "http://localhost:${PORT}/hello-world" >/dev/null 2>&1 ||
            curl -skf --max-time 2 "https://localhost:${PORT}/hello-world" >/dev/null 2>&1; then
            echo "Load server is active on port $PORT."
            exit 0
        fi
    fi
    sleep 1
done

if [[ -n "$invocation_id" ]]; then
    journalctl _SYSTEMD_INVOCATION_ID="$invocation_id" -n 50 --no-pager >&2
else
    echo "No systemd InvocationID was recorded for ox-load-server.service." >&2
fi
echo "Load server did not become active on port $PORT." >&2
exit 1
