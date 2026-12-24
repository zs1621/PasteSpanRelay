# PasteSpan Relay — 自部署 Beta（约 10 分钟）

本指南面向愿意自己管理一台公网服务器或家庭服务器的个人、开发者和小团队。部署完成后你会得到一个 HTTPS 加密中继和网页管理台，可以在网页中创建房间、生成二维码/配对链接、下载客户端配置，并撤销或轮换设备令牌。

中继只转发端到端加密后的二进制帧，不保存剪贴板内容，不提供离线消息队列，也不记录载荷或访问令牌；`relay.toml` 只保存设备令牌的 SHA-256 哈希。

## 前置条件

- 一台能运行 Docker 和 Docker Compose v2 的 Linux / macOS 主机（Windows 可配合 WSL2，但本指南未实测）。
- 一个 DNS 域名（示例 `relay.example.com`）解析到这台主机。
- 公网入站 TCP 80、TCP 443、UDP 443 已放行。
- 客户端可以直接访问 `https://relay.example.com`。

## 一条命令启动

在 `relay/` 目录执行：

```sh
./scripts/selfhost-up.sh relay.example.com
```

脚本会：

1. 检查 Docker Compose；
2. 生成随机管理令牌并写入权限为 `600` 的 `.env`；
3. 构建并启动 `relay` 与 `caddy`；
4. 等待 `relay` 健康检查；
5. 输出管理台地址和本次生成的管理令牌。

已有 `.env` 时会复用其中的域名和令牌；也可以用环境变量覆盖：

```sh
PASTESPAN_ADMIN_TOKEN="$(openssl rand -hex 32)" \
  ./scripts/selfhost-up.sh relay.example.com
```

Caddy 会自动申请和续期 TLS 证书。配置文件、房间和令牌哈希保存在 Docker 命名卷 `relay_config` 中，不需要手工编辑宿主机上的 `relay.toml`。

查看服务状态：

```sh
docker compose ps
curl -fsS https://relay.example.com/healthz
```

## 创建第一个房间

1. 打开 `https://relay.example.com/admin`。
2. 输入脚本输出的管理令牌并进入管理台。令牌只保存在当前浏览器标签页的 `sessionStorage`。
3. 在“创建房间”填写设备名，用逗号分隔，例如：

   ```text
   mac,windows,android
   ```

   设备名只允许 1–64 位 `A-Z a-z 0-9 _ . -`，保留名 `relay` 不可用；一个房间支持 2–32 台设备。

4. Relay URL 默认是 `wss://<你的域名>/v2/ws`，通常无需修改。点击“创建房间并生成配对”。
5. **立即保存生成的配对配置。** 配对包含明文设备令牌，服务端只返回这一次，不会保存明文令牌；离开或刷新页面后只能重新生成全部配对。

### 导入客户端

- **Android**：用系统相机或任意二维码扫描器扫描该设备的二维码。系统会打开 `pastespan://pair?data=...` 链接，PasteSpan 自动导入配对。也可以复制“配对链接”（或“复制配对链接”）后在应用“导入配对”对话框粘贴，或直接粘贴配对 TOML。
- **Windows**：下载 `device-<设备名>.toml`，放到应用数据目录（显示在窗口底部，默认是 `PasteSpanData\pairing.toml` 或 `%LOCALAPPDATA%\PasteSpan\pairing.toml`）后重启；或在历史窗口点 **导入配对**，粘贴“复制配对链接”的链接或 TOML 文本；也可命令行运行 `pastespan.exe --pair-link "<配对链接>"`（可选的手动 HKCU 协议注册见 Windows README）。导入后自动重连，在两端核对 16 位核对码后点击确认。
- **macOS**：下载 `device-<设备名>.toml` 放到 `~/Library/Application Support/PasteSpan/pairing.toml` 后重启；或在历史窗口点 **导入配对** 粘贴链接/TOML；App 包已声明 `pastespan` URL scheme，也可直接用系统打开 `pastespan://pair?data=...` 链接（或命令行 `--pair-link "<配对链接>"`）。导入后自动重连，在两端核对核对码后确认对端。

桌面端没有摄像头，不能直接扫二维码：用手机扫码后把该桌面设备的配对链接发到电脑粘贴，或直接点管理台的“复制配对链接”。管理台二维码与“复制配对链接”对 Android 扫码和桌面端粘贴都使用同一个 `pastespan://pair?data=...` 格式；链接/TOML 包含敏感配对令牌且只在生成时显示一次，不要发到群聊、Issue、截图或公共网盘，也不要把含令牌的配对内容写给其他设备。桌面端同房间重新导入会保留已固定对端公钥，切换房间才清除；配对成功后设备会固定对端公钥，重连时若公钥变化会显示 `KeyMismatch` 并阻止同步。


详细的三步配对流程（含 Android 扫码、Windows/macOS TOML 导入、核对码确认和更新不影响配对的保证）见 [PAIRING.md](PAIRING.md)。

## 管理房间和设备

管理台显示每个房间的设备及在线状态，并提供以下操作：

- **重新生成全部配对**：轮换该房间所有设备的令牌并返回新的配对 TOML、链接和二维码；旧配置立即失效，每台设备都要重新导入。
- **添加设备**：把新设备加入房间，并同样轮换整个房间的令牌，返回所有设备的新配对配置。
- **移除设备**：从房间撤下指定设备；剩余设备（至少保留 2 台）会重新生成令牌和配置。被移除设备的在线连接会收到 WebSocket `4001` 并断开，旧配对文件立即失效。
- **删除房间**：删除整个房间并断开该房间全部设备。

管理台每 5 秒刷新在线状态。密码、令牌和配对文件不要提交到仓库或上传到 Issue。

## 手动部署与配置覆盖

如果不想使用管理台，也可以继续使用命令行生成配对文件，并把 `config/relay.toml` 以只读方式挂载给 `relay`。但 Compose 默认需要 `PASTESPAN_ADMIN_TOKEN`；没有管理台需求时请在 `.env` 中设置一个随机值，或自行改写 `compose.yaml` 移除管理台环境变量并用传统方式管理配置。

> 注意：当前 Compose 默认使用命名卷 `relay_config`，不是旧的 `./config/relay.toml` 只读挂载。若要继续挂载宿主机文件，请相应修改 `compose.yaml` 的 `volumes`。

中继配置字段与限流说明见 [README](../README.md#configuration-reference)，协议和配对文件格式见 [PROTOCOL.md](PROTOCOL.md)。

## 备份、恢复与故障排查

- 备份仅包含令牌哈希和限流配置的管理文件：

  ```sh
  docker compose exec relay cat /etc/pastespan/relay.toml > relay.backup.toml
  ```

  备份不包含明文设备令牌；恢复后如果配对文件丢失，请在管理台轮换设备配对。
- 查看日志（日志不包含房间、令牌或剪贴板内容）：

  ```sh
  docker compose logs --tail=100 relay caddy
  ```

- 健康检查失败时，先确认 DNS、80/443 端口和 Caddy 证书；再确认 `.env` 中域名正确并重跑：

  ```sh
  docker compose up -d
  curl -fsS https://relay.example.com/healthz
  ```

- 管理台令牌只存在服务器 `.env` 中；遗失了可更新 `.env` 的 `PASTESPAN_ADMIN_TOKEN`（至少 16 位随机字符），然后重新执行 `docker compose up -d`。

## 已知 Beta 限制

- 管理台只管理 v2 多设备房间；v1 两设备配对仍可通过命令行 `gen-pair` 使用。
- 不提供账号系统、多管理员、计费或自定义限流；公开 SaaS 控制面是后续阶段。
- 不保存离线消息；接收端离线时发送的文本不会排队。
- Android 后台监听仍为实验功能，需要电脑启动 ADB 辅助进程。
- Docker / Caddy 部署在本机自动化测试中未实际拉起容器，Rust 单元与 HTTP 集成测试覆盖了 API 行为；真实域名和证书流程需要按本指南在主机上验收。
