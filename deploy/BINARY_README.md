# PasteSpan Relay @VERSION@ — 二进制部署包

本包包含适用于当前平台的 `pastespan-relay` 可执行文件、MIT LICENSE、示例配置、自部署文档和
Caddy/systemd 模板。中继只转发端到端加密后的 WebSocket 二进制帧，不保存载荷，不记录令牌。

## Linux：systemd 一键安装（需要 root）

```sh
sudo ./install.sh
```

脚本会：

- 安装二进制到 `/opt/pastespan-relay/pastespan-relay`；
- 创建系统用户 `pastespan`（如不存在）；
- 初始化 `/etc/pastespan-relay/relay.toml`（首次为空房间配置）和权限 `600` 的
  `/etc/pastespan-relay/pastespan-relay.env`，随机生成并输出一次
  `PASTESPAN_ADMIN_TOKEN`；
- 安装并启动 `pastespan-relay.service`；
- 检查 `http://127.0.0.1:8080/healthz`。

配置 TLS 反向代理（以 Caddy 为例）：

```sh
sudo cp deploy/Caddyfile /etc/caddy/Caddyfile
sudo PASTESPAN_DOMAIN=relay.example.com caddy run --config /etc/caddy/Caddyfile
```

然后打开 `https://relay.example.com/admin`，输入管理令牌创建房间并下载/扫描设备配对配置。

> 管理台和 `/api/admin/*` 依赖 `PASTESPAN_ADMIN_TOKEN`（至少 16 字符）；`relay.toml` 只保存
> 设备令牌的 SHA-256 哈希。添加/移除设备或重新生成配对会轮换房间全部令牌并返回新的配对文件。

## 手动运行

```sh
cp config/selfhost.toml relay.toml
PASTESPAN_ADMIN_TOKEN="$(openssl rand -hex 32)" \
  ./pastespan-relay serve --config relay.toml
# 另一个终端检查健康状态（不依赖 curl）：
./pastespan-relay health --addr 127.0.0.1:8080
```

正式部署请放在 TLS/WSS 反向代理之后，并只开放 80/443。校验配置：

```sh
./pastespan-relay check-config --config config/relay.example.toml
./pastespan-relay --version
```

三步配对流程和更新不影响配对的说明见 `docs/PAIRING.md`。

## 目录说明

- `pastespan-relay`：当前平台 release 二进制；
- `config/selfhost.toml`：空房间初始配置，管理台会自动写入房间；
- `config/relay.example.toml`：传统 CLI 配对/配置示例；
- `deploy/pastespan-relay.service`：systemd 单元（Linux）；
- `deploy/Caddyfile`：反代到 `127.0.0.1:8080` 的 HTTPS 配置示例；
- `docs/SELFHOST.md`、`docs/PROTOCOL.md`：自部署与协议文档；
- `LICENSE`：MIT。

完整部署、设备撤销、配对轮换、备份和排障说明见 `docs/SELFHOST.md`。配对文件、令牌和管理令牌
不要上传到 Issue 或提交到仓库。
