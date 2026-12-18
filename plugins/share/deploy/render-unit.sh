#!/usr/bin/env bash
# Render on the target Linux host. Do not change the host sysctl or install anything.
set -euo pipefail
cd "$(dirname "$0")"
read -r ceiling < "${1:-/proc/sys/fs/nr_open}"
[[ "$ceiling" =~ ^[1-9][0-9]{0,9}$ ]] && ((ceiling >= 2048 && ceiling <= 2147483647)) ||
  { echo "Invalid or insufficient nr_open" >&2; exit 1; }
sed "s/^LimitNOFILE=.*/LimitNOFILE=$ceiling:$ceiling/" i-share-web.service
