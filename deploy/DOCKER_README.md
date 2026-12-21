# PasteSpan Relay @VERSION@ — Docker 部署包

本包包含预构建中继镜像使用的 Compose 文件、Caddyfile、自部署脚本和说明。镜像以独立压缩包提供，
请按服务器 CPU 架构选择其中一个并用 Docker 加载：

```sh
# x86_64 / amd64（常见云服务器）
docker load -i pastespan-relay-@VERSION@-docker-linux-amd64.tar.gz

# ARM64 / aarch64（Apple Silicon、ARM 云主机）
docker load -i pastespan-relay-@VERSION@-docker-linux-arm64.tar.gz
```

加载后镜像标签为 `pastespan-relay:@VERSION@`。确认：

```sh
docker image inspect pastespan-relay:@VERSION@ --format '{{.Architecture}} {{.Os}}'
```

也可以直接从 GHCR 拉取多架构镜像（Linux amd64/arm64）：

```sh
docker pull ghcr.io/zs1621/pastespan-relay:@VERSION@
docker tag ghcr.io/zs1621/pastespan-relay:@VERSION@ pastespan-relay:@VERSION@
```

## 启动

解压本部署包并进入目录，执行（域名需已解析到本机并放行 TCP 80/443、UDP 443）：

```sh
./scripts/selfhost-up.sh relay.example.com
```

脚本会生成权限 `600` 的 `.env`（含随机 `PASTESPAN_ADMIN_TOKEN`）、启动 `relay` 与 `caddy`、
等待健康检查，并输出：

- 管理台地址：`https://relay.example.com/admin`
- 管理令牌（只显示一次，也保存在 `.env` 中）

管理台使用步骤：

1. 打开 `/admin` 并输入管理令牌；
2. 创建 v2 房间（例如 `mac,windows,android`）；
3. 下载 `device-<name>.toml` 或让 Android 扫描二维码/打开配对链接；
4. 在两台设备核对相同核对码后分别点击确认。

三步配对流程和更新不影响配对的说明见 `docs/PAIRING.md`。

## 说明

- 明文设备令牌只在创建/轮换时返回一次；服务器 `relay_config` 命名卷中只保存令牌哈希。
- 添加/移除设备或重新生成配对会轮换该房间全部设备的令牌，旧配对立即失效。
- 中继不保存剪贴板内容或离线消息，日志不包含房间、令牌或载荷；Caddy 关闭访问日志。
- 可查看 `docker compose ps`、`docker compose logs --tail=100 relay caddy` 和
  `curl -fsS https://relay.example.com/healthz`。
- 详细备份、故障排查和限制见 `docs/SELFHOST.md`。
