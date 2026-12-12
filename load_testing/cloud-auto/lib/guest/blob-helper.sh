#!/usr/bin/env bash
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

set -Eeuo pipefail

finish() {
    local exit_code=$?
    trap - EXIT
    if [[ -n "$upload_temporary_directory" ]]; then
        rm -rf -- "$upload_temporary_directory"
    fi
    printf '__OX_EXIT_CODE__=%s\n' "$exit_code"
    exit "$exit_code"
}
trap finish EXIT

readonly IMDS_TOKEN_URL='http://169.254.169.254/metadata/identity/oauth2/token?api-version=2018-02-01&resource=https%3A%2F%2Fstorage.azure.com%2F'
readonly BLOB_API_VERSION='2023-11-03'
readonly RETRY_DEADLINE_SECONDS=180
readonly LARGE_BLOB_THRESHOLD=$((100 * 1024 * 1024))
readonly BLOCK_SIZE=$((4 * 1024 * 1024))

upload_temporary_directory=

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

# Retrieves a fresh managed identity token for each retry to avoid retaining expired credentials.
get_token() {
    local deadline=$((SECONDS + RETRY_DEADLINE_SECONDS))
    local delay=1
    local response code body

    while ((SECONDS < deadline)); do
        set +e
        response="$(curl -sS --connect-timeout 5 --max-time 30 \
            -H 'Metadata: true' \
            -w '\n%{http_code}' \
            "$IMDS_TOKEN_URL" 2>&1)"
        code=$?
        set -e

        if ((code == 0)); then
            body="${response%$'\n'*}"
            local http_code="${response##*$'\n'}"
            if [[ "$http_code" =~ ^2[0-9][0-9]$ ]]; then
                jq -er '.access_token // empty' <<<"$body"
                return
            fi
            if [[ ! "$http_code" =~ ^(401|403|408|429|5[0-9][0-9])$ ]]; then
                fail "IMDS token request failed with HTTP $http_code: $body"
            fi
            printf 'Transient IMDS HTTP %s. Retrying.\n' "$http_code" >&2
        else
            printf 'Transient IMDS network error. Retrying.\n' >&2
        fi

        sleep "$delay"
        ((delay = delay < 30 ? delay * 2 : 30))
    done

    fail "IMDS token acquisition exceeded the ${RETRY_DEADLINE_SECONDS}s retry deadline."
}

# Applies bounded retries only to transport errors and Azure HTTP responses that can recover.
request_blob() {
    local method=$1
    local url=$2
    local output=$3
    shift 3
    local deadline=$((SECONDS + RETRY_DEADLINE_SECONDS))
    local delay=1
    local token response curl_code http_code body request_date

    while ((SECONDS < deadline)); do
        token="$(get_token)"
        # Azure Storage REST requires RFC 1123 GMT rather than numeric +0000 offsets.
        request_date="$(LC_ALL=C date -u '+%a, %d %b %Y %H:%M:%S GMT')"
        set +e
        if [[ -n "$output" ]]; then
            response="$(curl -sS --path-as-is --connect-timeout 5 --max-time 120 \
                -X "$method" \
                -H "Authorization: Bearer $token" \
                -H "x-ms-date: $request_date" \
                -H "x-ms-version: $BLOB_API_VERSION" \
                -o "$output" \
                -w '%{http_code}' \
                "$@" \
                "$url" 2>&1)"
        else
            response="$(curl -sS --path-as-is --connect-timeout 5 --max-time 120 \
                -X "$method" \
                -H "Authorization: Bearer $token" \
                -H "x-ms-date: $request_date" \
                -H "x-ms-version: $BLOB_API_VERSION" \
                -w '\n%{http_code}' \
                "$@" \
                "$url" 2>&1)"
        fi
        curl_code=$?
        set -e

        if ((curl_code != 0)); then
            printf 'Transient curl network error %s. Retrying.\n' "$curl_code" >&2
            sleep "$delay"
            ((delay = delay < 30 ? delay * 2 : 30))
            continue
        fi

        if [[ -n "$output" ]]; then
            http_code="$response"
            body=''
        else
            http_code="${response##*$'\n'}"
            body="${response%$'\n'*}"
        fi

        if [[ "$http_code" =~ ^2[0-9][0-9]$ ]]; then
            return
        fi

        if [[ "$http_code" =~ ^(401|403|408|429|5[0-9][0-9])$ ]]; then
            printf 'Transient Blob REST HTTP %s. Retrying.\n' "$http_code" >&2
            sleep "$delay"
            ((delay = delay < 30 ? delay * 2 : 30))
            continue
        fi

        if [[ "$http_code" =~ ^(400|404|409)$ ]]; then
            fail "Blob REST request failed with HTTP $http_code: $body"
        fi
        fail "Blob REST request failed with HTTP $http_code: $body"
    done

    fail "Blob REST request exceeded the ${RETRY_DEADLINE_SECONDS}s retry deadline."
}

# Encodes each path segment while preserving `/` virtual-directory separators.
blob_url() {
    local account=$1
    local container=$2
    local blob=$3
    local encoded_blob
    encoded_blob="$(jq -rn --arg value "$blob" '$value | split("/") | map(@uri) | join("/")')"
    printf 'https://%s.blob.core.windows.net/%s/%s' "$account" "$container" "$encoded_blob"
}

# Downloads one blob into its required local path.
download_blob() {
    local account=$1
    local container=$2
    local blob=$3
    local destination=$4
    install -d -m 0755 "$(dirname "$destination")"
    request_blob GET "$(blob_url "$account" "$container" "$blob")" "$destination"
}

# Uploads small files with one Azure BlockBlob request.
upload_block_blob() {
    local account=$1
    local container=$2
    local blob=$3
    local source=$4
    request_blob PUT "$(blob_url "$account" "$container" "$blob")" '' \
        -H 'x-ms-blob-type: BlockBlob' \
        --data-binary "@$source"
}

# Uploads large files as bounded blocks followed by one commit request.
upload_large_blob() {
    local account=$1
    local container=$2
    local blob=$3
    local source=$4
    local block_index=0
    local block_file
    local block_list
    local block_id
    local encoded_block_id
    local chunk
    local chunk_size
    local source_size
    local uploaded_bytes=0
    local -a chunks=()
    source_size="$(stat -c '%s' "$source")"
    upload_temporary_directory="$(mktemp -d /var/tmp/ox-upload-blocks.XXXXXX)"
    block_file="$upload_temporary_directory/chunk"
    block_list="$upload_temporary_directory/block-list.xml"
    : >"$block_list"
    printf '%s\n' '<?xml version="1.0" encoding="utf-8"?>' '<BlockList>' >>"$block_list"

    split --bytes="$BLOCK_SIZE" --numeric-suffixes=0 --suffix-length=6 \
        --additional-suffix=.part "$source" "$block_file."
    mapfile -d '' chunks < <(
        find "$upload_temporary_directory" -maxdepth 1 -type f \
            -name 'chunk.*.part' -print0 | sort -z
    )
    ((${#chunks[@]} > 0)) || fail "Split produced no chunks for: $source"

    while IFS= read -r -d '' chunk; do
        block_id="$(printf '%010d' "$block_index" | base64 -w 0)"
        encoded_block_id="$(jq -rn --arg value "$block_id" '$value | @uri')"
        request_blob PUT "$(blob_url "$account" "$container" "$blob")?comp=block&blockid=$encoded_block_id" '' \
            --data-binary "@$chunk"
        chunk_size="$(stat -c '%s' "$chunk")"
        uploaded_bytes=$((uploaded_bytes + chunk_size))
        printf '  <Latest>%s</Latest>\n' "$block_id" >>"$block_list"
        ((block_index += 1))
    done < <(printf '%s\0' "${chunks[@]}")

    if ((uploaded_bytes != source_size)); then
        fail "Uploaded $uploaded_bytes bytes, but the source contains $source_size bytes."
    fi

    printf '%s\n' '</BlockList>' >>"$block_list"
    request_blob PUT "$(blob_url "$account" "$container" "$blob")?comp=blocklist" '' \
        -H 'Content-Type: application/xml' \
        --data-binary "@$block_list"
    rm -rf -- "$upload_temporary_directory"
    upload_temporary_directory=
}

# Chooses the upload protocol from the file size.
upload_blob() {
    local account=$1
    local container=$2
    local blob=$3
    local source=$4
    local size
    [[ -f "$source" ]] || fail "Upload source does not exist: $source"
    size="$(stat -c '%s' "$source")"

    if ((size <= LARGE_BLOB_THRESHOLD)); then
        upload_block_blob "$account" "$container" "$blob" "$source"
    else
        upload_large_blob "$account" "$container" "$blob" "$source"
    fi
}

# Dispatches the download and upload commands accepted by the guest scripts.
main() {
    local operation=${1:-}
    case "$operation" in
        download)
            [[ $# -eq 5 ]] || fail 'Usage: blob-helper.sh download <account> <container> <blob> <dest>'
            download_blob "$2" "$3" "$4" "$5"
            ;;
        upload)
            [[ $# -eq 5 ]] || fail 'Usage: blob-helper.sh upload <account> <container> <blob> <src>'
            upload_blob "$2" "$3" "$4" "$5"
            ;;
        *)
            fail 'Usage: blob-helper.sh <download|upload> <account> <container> <blob> <path>'
            ;;
    esac
}

main "$@"
