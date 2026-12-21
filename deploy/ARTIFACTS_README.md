# PasteSpan Relay `@VERSION@` 部署制品

本目录包含可直接部署的 PasteSpan Relay 服务端制品（版本 `@VERSION@`）。所有文件均为源码流水线构建产物，
未包含任何真实配对文件、设备令牌或管理令牌。校验值见附件 `SHA256SUMS.txt`。

> 下表路径是按 `images/`、`bin/`、`bundles/` 分类时的目录结构；GitHub Release 附件是同一组
> 文件的扁平文件名，`SHA256SUMS.txt` 以附件文件名直接校验。

## 制品一览

| 路径 | 说明 |
| --- | --- |
| `images/pastespan-relay-@VERSION@-docker-linux-amd64.tar.gz` | Docker 镜像归档，Linux x86_64（`docker load -i` 导入，标签 `pastespan-relay:@VERSION@`） |
| `images/pastespan-relay-@VERSION@-docker-linux-arm64.tar.gz` | Docker 镜像归档，Linux ARM64 |
| `bundles/pastespan-relay-@VERSION@-docker-deploy.tar.gz` | 预构建镜像版 Docker Compose + Caddy + 自部署脚本包 |
| `bin/pastespan-relay-@VERSION@-linux-x86_64-musl` | Linux x86_64 静态 musl 单文件二进制 |
| `bin/pastespan-relay-@VERSION@-linux-aarch64-musl` | Linux ARM64 静态 musl 单文件二进制 |
| `bin/pastespan-relay-@VERSION@-macos-arm64` | macOS Apple Silicon 单文件二进制 |
| `bin/pastespan-relay-@VERSION@-macos-x86_64` | macOS Intel 单文件二进制 |
| `bundles/pastespan-relay-@VERSION@-linux-*.tar.gz` | Linux 二进制 + systemd 安装脚本 + 配置/Caddy/文档的免安装包 |
| `bundles/pastespan-relay-@VERSION@-macos-*.tar.gz` | macOS 二进制 + 配置/Caddy/文档的免安装包 |

所有平台均为 `@VERSION@`，中继只做内存中的二进制 WebSocket 透明转发，不保存剪贴板原文和离线队列，
不记录令牌或载荷。管理台配对明文令牌只在创建/轮换时返回一次，磁盘只保存 SHA-256 哈希。

## 方式一：Docker 镜像部署（推荐）

按服务器 CPU 架构选择镜像：

```sh
# x86_64 / amd64 云服务器
docker load -i images/pastespan-relay-@VERSION@-docker-linux-amd64.tar.gz

# ARM64 / aarch64
docker load -i images/pastespan-relay-@VERSION@-docker-linux-arm64.tar.gz

docker image inspect pastespan-relay:@VERSION@ --format '{{.Os}}/{{.Architecture}}'
```

解压并启动部署包（域名需已解析到服务器，放行 TCP 80/443、UDP 443；Compose 运行时会拉取官方
`caddy:2-alpine` 镜像）：

```sh
tar -xzf bundles/pastespan-relay-@VERSION@-docker-deploy.tar.gz
cd pastespan-relay-@VERSION@-docker-deploy
./scripts/selfhost-up.sh relay.example.com
```

脚本会生成 `.env`（权限 600，包含随机 `PASTESPAN_ADMIN_TOKEN`）、启动 `relay` 和 `caddy`、等待
健康检查，并输出：

- 管理台：`https://relay.example.com/admin`
- 管理令牌（显示一次，同时保存在 `.env`）

在管理台输入令牌后创建 v2 房间（例如 `mac,windows,android`），下载每台设备的
`device-<name>.toml` 或展示二维码/`pastespan://pair?...` 链接。Android 可扫码打开链接自动导入；
Windows/macOS 将对应 TOML 放入各客户端的数据目录后重启。首次配对需在两端核对 16 位核对码并确认。

镜像特点：基于 `scratch` 的单层镜像，内含静态 musl 二进制，以非 root UID `10001` 运行，暴露
`8080`，健康检查使用内置 `pastespan-relay health --addr 127.0.0.1:8080`，无需容器内 shell/curl。
镜像也会发布到 `ghcr.io/zs1621/pastespan-relay:@VERSION@`，Kubernetes Helm Chart 可直接引用。

云平台模板位于源码仓库 `deploy/`：`deploy/aws`（AWS EC2 CloudFormation）、`deploy/aliyun`
（阿里云 ECS ROS / SSH 一键脚本）、`deploy/k8s`（Kubernetes Helm + 一键安装脚本）；
`deploy/cloud-bootstrap.sh` 适用于任意 Ubuntu/Debian/Amazon Linux/Alibaba Cloud Linux 云主机。

## 方式二：Linux 二进制 + systemd

Linux 二进制是静态 musl 单文件，可直接在常见 x86_64/ARM64 VPS、Alpine、Debian、Ubuntu 等
发行版运行：

```sh
uname -m   # x86_64 选 linux-x86_64-musl，aarch64 选 linux-aarch64-musl
tar -xzf bundles/pastespan-relay-@VERSION@-linux-x86_64-musl.tar.gz
cd pastespan-relay-@VERSION@-linux-x86_64-musl
sudo ./install.sh
```

安装脚本会创建 `pastespan` 用户、安装到 `/opt/pastespan-relay/pastespan-relay`、初始化
`/etc/pastespan-relay/relay.toml` 和权限 600 的 `pastespan-relay.env`（随机生成并显示一次管理
令牌），安装并启动 `pastespan-relay.service`，并用内置 health 命令检查
`http://127.0.0.1:8080/healthz`。

也可不经 systemd 直接运行：

```sh
cp config/selfhost.toml relay.toml
PASTESPAN_ADMIN_TOKEN="$(openssl rand -hex 32)" \
  ./pastespan-relay serve --config relay.toml
# 另一个终端：
./pastespan-relay health --addr 127.0.0.1:8080
```

TLS 反代示例：`deploy/Caddyfile` 使用 `127.0.0.1:8080`，替换域名并配置 Caddy 或 Nginx/Nginx
Proxy Manager 后访问 `https://<域名>/admin`。不要把 8080 明文暴露到公网。

## 方式三：macOS 二进制

```sh
uname -m   # arm64 选 macos-arm64，x86_64 选 macos-x86_64
tar -xzf bundles/pastespan-relay-@VERSION@-macos-arm64.tar.gz
cd pastespan-relay-@VERSION@-macos-arm64
cp config/selfhost.toml relay.toml
PASTESPAN_ADMIN_TOKEN="$(openssl rand -hex 32)" \
  ./pastespan-relay serve --config relay.toml
```

macOS 二进制未做 Developer ID 公证；若通过浏览器下载后系统阻止运行，可在“系统设置 → 隐私与
安全性”放行，或仅在受信任环境使用。生产部署建议使用 Docker/Linux，并用 Caddy 等提供 HTTPS。

## 校验与机器兼容性

```sh
shasum -a 256 -c SHA256SUMS.txt
```

- 镜像导入后可用 `docker image inspect pastespan-relay:@VERSION@` 确认架构；
- Linux 二进制可通过 `file` 检查静态链接；不支持 32 位 ARM 或 Windows 原生二进制；
- `pastespan-relay --version` 应输出 `pastespan-relay @VERSION@`；
- `pastespan-relay check-config --config config/relay.example.toml` 可校验示例配置；
- 完整自部署说明（管理台操作、设备撤销/令牌轮换、备份、故障排查、限制）见部署包内
  `docs/SELFHOST.md`；协议说明见 `docs/PROTOCOL.md`。
