# AGENTS.md：从源码部署 Magpie 网关

本文适用于拿到源码后，在一台新的 Linux 服务器上手动部署。不使用现有环境的地址、账号、证书或数据。

## 1. 选版本并构建


| 版本                                | Cargo 包和二进制       | 配置模板                           | 建议回环端口 |
| --------------------------------- | ----------------- | ------------------------------ | ------ |
| 内版：内部路由、基础用量、Embedding/Rerank/OCR | `magpie-lite`     | `config.example.toml`          | `3426` |
| 对外版：账号、API Key、定价和审计              | `magpie-external` | `config.external.example.toml` | `3427` |


- 在目标 Linux 或与其架构及系统库兼容的 Linux 环境中构建。准备 Rust/Cargo（可用 `1.99.1`）、Node.js 24/npm、C 编译器及链接工具（Debian/Ubuntu 的 `build-essential`）、CA 证书。网关使用内置 SQLite，无需单独部署数据库。
- 一次 Cargo 调用只构建一个版本；同时构建两个包会合并 feature，导致内版无法启动。控制台是独立的静态站点，不随网关二进制提供。
- 以下命令从源码根目录执行，默认部署对外版。部署内版时，把首行改成 `binary=magpie-lite`，其余变量会自动选择。

```bash
binary=magpie-external
case "$binary" in
    magpie-lite) example=config.example.toml; port=3426 ;;
    magpie-external) example=config.external.example.toml; port=3427 ;;
    *) exit 1 ;;
esac
app="/opt/$binary"
state="/var/lib/$binary"

cargo build --locked --release -p "$binary"
(cd crates/app && npm ci && npm run build)
```

## 2. 安装并配置

首次安装用以下命令。确认端口未占用；如需换端口，`port`、配置文件和反向代理应使用同一个值。两版可共存，但不要共用服务账号、配置或数据库。

```bash
if ! id "$binary" >/dev/null 2>&1; then
    sudo useradd --system --user-group --home-dir "$state" --shell /usr/sbin/nologin "$binary"
fi
sudo install -d -m 0755 "$app/bin" "$app/web"
sudo install -m 0755 "target/release/$binary" "$app/bin/$binary"
sudo cp -R crates/app/ui/dist/. "$app/web/"
sudo install -d -o "$binary" -g "$binary" -m 0700 "$state"
if ! sudo test -e "$state/config.toml"; then
    sudo install -o "$binary" -g "$binary" -m 0600 "$example" "$state/config.toml"
fi
sudoedit "$state/config.toml"
```

- 替换模板中的示例供应商、模型和 Key，删除不使用的条目。至少配一个可用上游，并让 `default_provider` 和分组路由引用实际存在的供应商和模型。
- 对外版使用账号密码登录控制台，模型客户端使用签发的 API Key。新部署将示例里的 `token` 和 `admin_token` 留空。内版使用网关令牌，建议分别配置 `token` 和 `admin_token`。不要把密钥写进 Git、部署日志或聊天。
- 对外版使用同机反代时，在已有 `[ingress]` 表中设 `trusted_proxy = "127.0.0.1"`，不要重复添加表。网关会将凭证迁入机器绑定的 `secrets.enc`，并在状态目录中维护 `magpie.db`。跨机器部署须在新主机重新配置凭证；不要直接复制旧主机的 `secrets.enc`。

对外版首次部署时，以服务账号初始化控制台管理员 `BaiZhi`。按提示输入并确认初始密码，输入过程不会回显。重复执行时会保留 `BaiZhi` 当前的密码。

```bash
sudo -u "$binary" "$app/bin/magpie-external" --config "$state/config.toml" account init-admin
```

控制台可用后，用 `BaiZhi` 和密码登录。进入「分组 → 密码账号」，在 `BaiZhi` 那一行点击「重置密码」，保存后用新密码重新登录。

## 3. 用 systemd 启动

沿用前面的变量。首次部署写入独立的服务文件；如果同名服务已存在，先查看现有配置，不要直接覆盖。

```bash
sudo tee "/etc/systemd/system/$binary.service" >/dev/null <<EOF
[Unit]
Description=Magpie gateway ($binary)
After=network-online.target
Wants=network-online.target

[Service]
Type=exec
User=$binary
Group=$binary
StateDirectory=$binary
StateDirectoryMode=0700
WorkingDirectory=$state
ExecStart=$app/bin/$binary --config $state/config.toml serve --host 127.0.0.1 --port $port
Restart=on-failure
RestartSec=3
UMask=0077
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectClock=yes
ProtectHostname=yes
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
LockPersonality=yes
CapabilityBoundingSet=
AmbientCapabilities=
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX AF_NETLINK
SystemCallArchitectures=native
SystemCallFilter=@system-service

[Install]
WantedBy=multi-user.target
EOF
sudo systemctl daemon-reload
sudo systemctl enable --now "$binary.service"
curl -fsS "http://127.0.0.1:$port/health"
```

## 4. 配置控制台和 HTTPS

- 用 Caddy 同源提供控制台和网关 API。以仓库里的 `Caddyfile.external.example` 为站点模板：改站点名、把静态根目录设为 `/opt/<binary>/web`，把 `reverse_proxy` 指向 `127.0.0.1:<port>`。模板也适用于内版，改二进制对应的目录和端口即可。
- 保留模板中的 API 路由和 `X-Real-IP` 覆写，让 API 走反代、其余路径由静态站点处理。不要开放网关裸端口。公网域名需配好 DNS 和证书；纯内网可用受信任的企业证书，或给 Caddy 站点添加 `tls internal` 并在客户端信任签发它的本地 CA。内网版的可达范围应由防火墙或反代限制。
- 把站点加入 Caddy 配置（已有站点时不要覆盖整个文件）。标准 systemd 安装可先执行 `sudo caddy validate --config /etc/caddy/Caddyfile`，验证通过后用 `sudo systemctl enable --now caddy` 启动，或用 `sudo systemctl reload caddy` 应用已有服务的改动。

## 5. 验收与升级

- 先检查 `systemctl is-active <binary>.service` 和 `/health`（`edition` 应为 `internal` 或 `external`）。排障用 `journalctl -u <binary>.service -n 50 --no-pager`，转发日志前先脱敏。
- 从客户端验证 HTTPS 证书、控制台首页、`/health`，并确认未认证访问 `/v1/models` 返回 `401`。用有权限的凭证登录后，至少实际调用一次已配置模型；健康检查不验证上游可用性。
- 升级前保存旧二进制及控制台，并备份同一主机上的状态目录。先停机或使用 SQLite 一致性备份，不要在运行中只复制单个 `magpie.db`。升级后重复验收；遇到不兼容的数据库迁移时，回滚程序还要恢复对应的升级前数据。
