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

cloud-init status --wait
