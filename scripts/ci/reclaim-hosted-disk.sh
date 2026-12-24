#!/usr/bin/env bash
# Delete SDKs this repository never uses from a hosted runner image, but only
# when less than MIN_GB is free: the deletion takes 100-140 s (24.12).
set -euo pipefail
min_gb=${1:?usage: reclaim-hosted-disk.sh MIN_GB}
free_gb=$(($(df --output=avail -k "${GITHUB_WORKSPACE:-.}" | tail -n 1) / 1024 / 1024))
echo "free=${free_gb}GB required=${min_gb}GB"
if ((free_gb >= min_gb)); then exit 0; fi
sudo rm -rf -- /usr/local/lib/android /usr/share/dotnet /opt/hostedtoolcache/CodeQL
df -h "${GITHUB_WORKSPACE:-.}"
