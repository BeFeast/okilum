#!/usr/bin/env bash
set -euo pipefail
[[ ${GITHUB_REF:-} == refs/tags/okilum-pdf-v* ]]
export OKILUM_RELEASE_VERSION
OKILUM_RELEASE_VERSION="$(python3 scripts/pdf-app/pdf-release.py version --tag "$GITHUB_REF_NAME")"
payload="${1:?unsigned payload required}"
output="${2:?signed output directory required}"
tools="$RUNNER_TEMP/okilum-pdf-velopack"
cat /etc/ssl/certs/ca-certificates.crt scripts/windows/certs/certum-code-signing-2021-ca.pem > "$RUNNER_TEMP/okilum-pdf-ca.pem"
export OKILUM_WINDOWS_SIGN_CA_FILE="$RUNNER_TEMP/okilum-pdf-ca.pem"
export XDG_RUNTIME_DIR=/run/okilum-ssign
bash scripts/windows/install-vpk.sh "$tools"
export OKILUM_WINDOWS_SIGN_TEMPLATE="$PWD/scripts/windows/sign.sh {{file...}}"
bash scripts/windows/pack.sh "$tools" "$payload" "$output" okilum-pdf
python3 scripts/windows/verify-signatures.py "$output"
