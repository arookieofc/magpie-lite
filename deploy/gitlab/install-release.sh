#!/usr/bin/env bash
set -euo pipefail

root="${1:?pass the deployment directory}"
revision="${2:?pass the commit SHA}"
staging="${3:?pass the incoming directory}"
[[ "$root" =~ ^/opt/magpie-external(-[a-z0-9-]+)?$ ]]
[[ "$revision" =~ ^[a-f0-9]{40}$ ]]
[[ "$staging" == "$root/incoming.${staging##*.}" && "${staging##*.}" =~ ^[[:alnum:]]{8}$ ]]

instance="${root##*/}"
unit="magpie-external@${instance}.service"
port="$(systemctl show --property=Environment --value "$unit" | tr ' ' '\n' | sed -n 's/^MAGPIE_PORT=\([1-9][0-9]*\)$/\1/p' | tail -n 1)"
if [[ -z "$port" ]]; then
    printf 'Set MAGPIE_PORT in %s before deploying.\n' "$unit" >&2
    exit 1
fi

cd "$root"
exec 9>.deploy.lock
flock -x 9
mkdir -p releases
release="releases/$revision"
previous="$(readlink current || true)"
if [[ ! -d "$release" ]]; then
    mkdir "$staging/tree"
    trap 'rm -rf -- "$staging/tree"' EXIT
    tar -xzf "$staging/release.tar.gz" -C "$staging/tree" --no-same-owner --no-same-permissions
    test -x "$staging/tree/bin/magpie-external"
    test -r "$staging/tree/web/index.html"
    chmod -R a+rX "$staging/tree"
    mv -T -- "$staging/tree" "$release"
    trap - EXIT
fi

activate() {
    ln -sfnT -- "$1" .current-next
    mv -Tf -- .current-next current
}

check_health() {
    for ((attempt = 0; attempt < 30; attempt++)); do
        if systemctl is-active --quiet "$unit" &&
            curl -fsS --noproxy '*' --max-time 2 "http://127.0.0.1:$port/health" | grep -Fq '"edition":"external"'; then
            return 0
        fi
        sleep 1
    done
    return 1
}

activate "$release"
if sudo -n systemctl restart "$unit" && check_health; then
    printf 'Deployed %s to %s\n' "$revision" "$unit"
    exit 0
fi

printf 'Health check or restart failed for %s\n' "$revision" >&2
if [[ -n "$previous" && "$previous" != "$release" ]]; then
    activate "$previous"
    if sudo -n systemctl restart "$unit" && check_health; then
        printf 'Restored %s\n' "$previous" >&2
    else
        printf 'Previous release failed to recover: %s\n' "$previous" >&2
    fi
elif [[ -z "$previous" ]]; then
    sudo -n systemctl stop "$unit" || true
    rm -f -- current
fi
exit 1
