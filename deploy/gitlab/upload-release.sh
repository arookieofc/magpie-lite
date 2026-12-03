#!/usr/bin/env bash
set -euo pipefail

revision="${1:?pass the commit SHA}"
host="${DEPLOY_HOST:?set DEPLOY_HOST for this environment}"
user="${DEPLOY_USER:?set DEPLOY_USER for this environment}"
root="${DEPLOY_DIR:-/opt/magpie-external}"
key="${DEPLOY_SSH_PRIVATE_KEY:?set the file variable DEPLOY_SSH_PRIVATE_KEY}"
hosts="${DEPLOY_SSH_KNOWN_HOSTS:?set the file variable DEPLOY_SSH_KNOWN_HOSTS}"
archive="dist/magpie-external-linux-amd64.tar.gz"
sha_archive="${archive}.sha256"

[[ "$revision" =~ ^[a-f0-9]{40}$ ]]
[[ "$host" =~ ^[a-zA-Z0-9][a-zA-Z0-9.-]*$ ]]
[[ "$user" =~ ^[a-z_][a-z0-9_-]*$ ]]
[[ "$root" =~ ^/opt/magpie-external(-[a-z0-9-]+)?$ ]]
[[ -f "$key" && -s "$hosts" && -s "$archive" && -s "$sha_archive" ]]
chmod 600 "$key"

destination="$user@$host"
options=(-i "$key" -o IdentitiesOnly=yes -o BatchMode=yes
    -o StrictHostKeyChecking=yes -o "UserKnownHostsFile=$hosts" -o ConnectTimeout=10)
staging="$(ssh "${options[@]}" "$destination" "mktemp -d '$root/incoming.XXXXXXXX'")"
[[ "$staging" == "$root/incoming.${staging##*.}" && "${staging##*.}" =~ ^[[:alnum:]]{8}$ ]]
cleanup() {
    ssh "${options[@]}" "$destination" "rm -rf -- '$staging'" || true
}
trap cleanup EXIT
scp "${options[@]}" "$archive" "$destination:$staging/release.tar.gz"
scp "${options[@]}" "$sha_archive" "$destination:$staging/release.tar.gz.sha256"
ssh "${options[@]}" "$destination" \
    "bash -s -- '$root' '$revision' '$staging'" < deploy/gitlab/install-release.sh
