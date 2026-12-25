#!/usr/bin/env bash
set -euo pipefail

# Upload release archives in dist/ to the GitLab Generic Package Registry
# and publish (or update) the GitLab Release for $CI_COMMIT_TAG.

: "${CI_API_V4_URL:?CI_API_V4_URL is required}"
: "${CI_PROJECT_ID:?CI_PROJECT_ID is required}"
: "${CI_COMMIT_TAG:?CI_COMMIT_TAG is required}"
: "${CI_JOB_TOKEN:?CI_JOB_TOKEN is required}"

pkg_name="${RELEASE_PACKAGE_NAME:-magpie-gateway}"
pkg_version="${CI_COMMIT_TAG#v}"
pkg_base="${CI_API_V4_URL}/projects/${CI_PROJECT_ID}/packages/generic/${pkg_name}/${pkg_version}"
release_api="${CI_API_V4_URL}/projects/${CI_PROJECT_ID}/releases"

shopt -s nullglob
files=(dist/*.tar.gz dist/*.sha256)
if [[ ${#files[@]} -eq 0 ]]; then
    echo "no release archives found in dist/" >&2
    exit 1
fi

links_json=""
checksums_md=""

for path in "${files[@]}"; do
    file="$(basename "$path")"
    url="${pkg_base}/${file}"
    echo "uploading ${file} -> ${url}"
    curl --fail-with-body -sS \
        --header "JOB-TOKEN: ${CI_JOB_TOKEN}" \
        --upload-file "$path" \
        "$url" >/dev/null

    if [[ -n "$links_json" ]]; then
        links_json+=","
    fi
    link_type="other"
    if [[ "$file" == *.tar.gz ]]; then
        link_type="package"
    fi
    links_json+="{\"name\":\"${file}\",\"url\":\"${url}\",\"filepath\":\"/${file}\",\"link_type\":\"${link_type}\"}"

    if [[ "$file" == *.sha256 ]]; then
        line="$(tr -d '\r\n' < "$path")"
        checksums_md+="- \`${line}\`\\n"
    fi
done

description="Magpie Gateway \`${CI_COMMIT_TAG}\` release archives (includes \`bin/\` and \`web/\` console).\\n\\n"
description+="### Platforms\\n"
description+="- **Linux amd64**: \`magpie-lite-linux-amd64.tar.gz\` / \`magpie-external-linux-amd64.tar.gz\`\\n"
description+="- **Linux arm64 (static musl, compatible with Kylin V10 / glibc 2.28)**: \`magpie-lite-linux-arm64-musl.tar.gz\` / \`magpie-external-linux-arm64-musl.tar.gz\`\\n\\n"
description+="### SHA256 Checksums\\n${checksums_md}"

payload="$(printf '{"name":"%s","tag_name":"%s","description":"%s","assets":{"links":[%s]}}' \
    "$CI_COMMIT_TAG" "$CI_COMMIT_TAG" "$description" "$links_json")"

resp_file="$(mktemp)"
trap 'rm -f "$resp_file"' EXIT

http_code="$(curl -sS -o "$resp_file" -w "%{http_code}" \
    --request POST \
    --header "JOB-TOKEN: ${CI_JOB_TOKEN}" \
    --header "Content-Type: application/json" \
    --data "$payload" \
    "$release_api")"

if [[ "$http_code" == "200" || "$http_code" == "201" ]]; then
    echo "published GitLab release ${CI_COMMIT_TAG}"
    exit 0
fi

if [[ "$http_code" == "409" ]]; then
    echo "release ${CI_COMMIT_TAG} already exists; updating description and asset links"
    update_payload="$(printf '{"name":"%s","description":"%s"}' "$CI_COMMIT_TAG" "$description")"
    curl --fail-with-body -sS \
        --request PUT \
        --header "JOB-TOKEN: ${CI_JOB_TOKEN}" \
        --header "Content-Type: application/json" \
        --data "$update_payload" \
        "${release_api}/${CI_COMMIT_TAG}" >/dev/null

    for path in "${files[@]}"; do
        file="$(basename "$path")"
        url="${pkg_base}/${file}"
        link_type="other"
        if [[ "$file" == *.tar.gz ]]; then
            link_type="package"
        fi
        link_payload="$(printf '{"name":"%s","url":"%s","filepath":"/%s","link_type":"%s"}' \
            "$file" "$url" "$file" "$link_type")"
        link_code="$(curl -sS -o "$resp_file" -w "%{http_code}" \
            --request POST \
            --header "JOB-TOKEN: ${CI_JOB_TOKEN}" \
            --header "Content-Type: application/json" \
            --data "$link_payload" \
            "${release_api}/${CI_COMMIT_TAG}/assets/links")"
        if [[ "$link_code" != "200" && "$link_code" != "201" && "$link_code" != "409" ]]; then
            echo "failed to attach release link ${file} (HTTP ${link_code}):" >&2
            cat "$resp_file" >&2
            exit 1
        fi
    done
    echo "updated GitLab release ${CI_COMMIT_TAG}"
    exit 0
fi

echo "failed to publish GitLab release ${CI_COMMIT_TAG} (HTTP ${http_code}):" >&2
cat "$resp_file" >&2
exit 1
