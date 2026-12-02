#!/usr/bin/env bash
set -euo pipefail

binary="${1:?pass the gateway binary}"
edition="${2:?pass the expected edition}"
work="$(mktemp -d)"
pid=""
cleanup() {
    if [[ -n "$pid" ]]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    rm -f -- "$work/log" "$work/config.toml" "$work/config.toml.pre-secrets.bak" \
        "$work/secrets.enc" "$work/magpie.db" "$work/magpie.db-wal" "$work/magpie.db-shm"
    rmdir -- "$work"
}
trap cleanup EXIT

printf '%s\n' 'port = 0' > "$work/config.toml"
if [[ "$edition" == external ]]; then
    cat >> "$work/config.toml" <<'EOF'
token = "ci-only-gateway-key-for-release-smoke"
admin_token = "ci-only-admin-key-for-release-smoke"
EOF
fi

"$binary" --config "$work/config.toml" serve > "$work/log" 2>&1 &
pid="$!"
for ((attempt = 0; attempt < 50; attempt++)); do
    url="$(tr -d '\r' < "$work/log" | sed -n 's/^[a-z-]* gateway listening on \(http:\/\/127\.0\.0\.1:[0-9]*\)$/\1/p' | head -n 1)"
    if [[ -n "$url" ]] && curl -fsS --noproxy '*' --max-time 2 "$url/health" | grep -Fq "\"edition\":\"$edition\""; then
        printf '%s\n' "$edition release health check passed"
        exit 0
    fi
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.2
done
cat "$work/log" >&2
exit 1
