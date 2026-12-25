# GitLab CI/CD

Branch, merge request, and tag pipelines build the console, run the SQLite,
retrieval, and external gateway tests, and publish Linux x86-64 archives for
each edition. Each Cargo release job builds its own edition and checks the
running binary's `/health` response. Download an archive from the
`linux-release-internal` or `linux-release-external` job's artifacts. It
contains `bin/` and `web/`.

The pipeline expects a Linux x86-64 Docker executor that can reach GitLab and
pull its job images. A protected default branch offers `deploy-staging`.
A protected tag such as `v0.1.0` offers `deploy-production`. Both jobs are
manual and use the external archive built by the same pipeline.

## Provision one deployment instance

Install `magpie-external@.service` in `/etc/systemd/system/`. Create a dedicated
unprivileged runtime account named after the instance (`<instance>`, e.g.
`magpie-external-staging` for staging and `magpie-external` for production)
and a separate SSH deploy account. On a shared host, assign each instance a
unique loopback port with a systemd drop-in containing `[Service]` and
`Environment=MAGPIE_PORT=3428` or another free port. Reload systemd after
installing the unit and its drop-ins.

- Make `/opt/<instance>` writable by the deploy account and readable by the
  runtime and reverse proxy accounts.
- Create `/var/lib/<instance>` with owner `<instance>:<instance>` and mode `0700`.
  Copy `config.external.example.toml` to `config.toml` in that directory and
  configure the upstream providers. Leave the gateway token fields empty for
  an account-based installation.
- Give the deploy account passwordless sudo for `/usr/bin/systemctl restart
  magpie-external@<instance>.service` and `/usr/bin/systemctl stop
  magpie-external@<instance>.service` for that instance.
- Configure HTTPS using `Caddyfile.external.example`. Set the domain, use
  `/opt/<instance>/current/web` as the document root, and use the instance's
  loopback port as the upstream. Configure the corresponding trusted proxy
  address in the gateway TOML.

After the first release is installed, run the following on the host with
`instance` set to the deployment's instance name. Enter the initial password
at the hidden prompts. Rerunning the command preserves the current password.

## ARM64 static musl binary and container builds (Kylin V10 / glibc 2.28)

CI automatically builds both Linux x86-64 (`linux-release-*`) and statically
linked Linux ARM64 musl (`linux-release-*-arm64`) archives (zero glibc runtime
dependency, compatible with Kylin V10 glibc 2.28). On `vX.Y.Z` tags, the
`publish-release` job uploads all four archives and their `.sha256` checksums
to the GitLab Generic Package Registry and publishes a GitLab Release.

You can also build ARM64 artifacts locally:

```sh
# 1. Build an ARM64 container image (runs on any host with Docker Buildx):
docker buildx build --platform linux/arm64 \
  --build-arg BINARY=magpie-lite \
  -t magpie-lite:arm64 --load .

# 2. Or export standalone bin/ + web/ static artifacts for systemd deployment:
docker buildx build --platform linux/arm64 \
  --build-arg BINARY=magpie-lite \
  --target export --output type=local,dest=./dist/arm64 .

# 3. Or build directly on an ARM64 Linux host / x86-64 host with aarch64-linux-musl-gcc:
bash deploy/gitlab/build-arm64-musl.sh magpie-lite internal
```

For containerized deployments where `/etc/machine-id` is absent or changes on
container recreation, set `MAGPIE_SECRET_KEY` (or reference secrets with
`env:VAR_NAME` in `config.toml` / `MAGPIE_TOKEN`) so `secrets.enc` stays
portable across container rebuilds.

### Initialize the external edition administrator

```sh
sudo -u "$instance" "/opt/$instance/current/bin/magpie-external" \
  --config "/var/lib/$instance/config.toml" account init-admin
```

Sign in as `BaiZhi` with the password you set. To change the password, use
**Groups → Password accounts → BaiZhi → Reset password**, then sign in again.

## Configure GitLab variables

Add protected variables scoped to `staging` or `production`. Give each
environment its own SSH credential.

| Variable | Value |
| --- | --- |
| `DEPLOY_HOST` | Server address reachable by the Runner |
| `DEPLOY_USER` | SSH deploy account |
| `DEPLOY_DIR` | `/opt/magpie-external` or `/opt/magpie-external-<name>` |
| `DEPLOY_SSH_PRIVATE_KEY` | File variable containing the dedicated deploy key |
| `DEPLOY_SSH_KNOWN_HOSTS` | File variable containing the server's verified SSH host key |

Protect the default branch and `v*` tags in GitLab to enable the corresponding
deployment jobs. Deploy an archive by running the appropriate manual job.
The job installs the archive under `releases/<commit>`, switches `current`,
restarts the instance and checks `/health`. It restores the previous release
link if startup or health checks fail. Configuration and SQLite state live
under `/var/lib/<instance>`. Back up that directory before a schema upgrade.
Rolling back binaries across an incompatible schema change also requires
restoring the pre-upgrade data. Keep the active release and at least one
known-good release when pruning older archives.
