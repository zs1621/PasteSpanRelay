# PasteSpan Relay

[English](README.md) | **简体中文**

PasteSpan 的一个小型、单实例、零存储 Rust 中继。它接受经过认证的 WebSocket 连接，强制每个房间最多两台在线设备，并在两台设备之间透明转发**二进制**帧。它不包含客户端代码，不记录载荷日志，也不包含任何私有路径。

采用 MIT 许可证，见 [`LICENSE`](LICENSE)。

## 安全与隐私特性

- **仅内存存储：** 房间最多保存两个活动连接句柄；没有数据库、没有离线队列，也没有消息重放。重启会清空所有状态。
- **高熵房间 ID：** 房间 ID 必须是 32–128 个 `[A-Za-z0-9_-]` 字符；`gen-pair` 生成的 256 位随机值编码为 43 个字符的 base64url。
- **按设备可撤销的令牌：** 每台设备都有自己随机的 256 位令牌。`relay.toml` 只保存 SHA-256 十六进制摘要。删除或轮换摘要并发送 `SIGHUP`（或重启）即可撤销该设备建立新连接的权限。比较时采用恒定时间比较。
- **仅限二进制：** 文本 WebSocket 帧会关闭连接（`1003`）。超过 `max_frame_bytes` 的帧（`1009`）、触发限流的洪泛（`1008`）、慢消费者（`1013`）、重复的设备槽位（`4009`）、房间已满（`4003`）以及过期心跳（`1001`）都会被拒绝或关闭。
- **不记录载荷/令牌日志：** 运行日志从不包含令牌、认证头、房间 ID、载荷或连接 URL。随附的 Caddy 配置会丢弃访问日志。
- **端到端加密由客户端负责：** 中继将每个二进制帧视为不透明数据。随附的协议只要求客户端通过中继建立 Noise XX；客户端禁止回退到明文。

中继不会加密、解密、检查或存储载荷；它只在房间内两台已连接设备之间转发不透明的二进制帧。公网部署请使用 HTTPS/WSS（见下文 Caddy）；回环 `ws://` 仅允许用于本地开发/测试。

## 快速开始：生成配对和 relay 配置

要求：Rust 1.99.1（或 Docker 镜像）。在 `relay/` 目录执行：

```sh
cargo build --release
./target/release/pastespan-relay gen-pair \
  --ws-url wss://relay.example.com/v1/ws \
  --out-dir ./pairing
```

这会写出：

- `pairing/relay.toml` —— 中继配置，仅包含**令牌哈希**；
- `pairing/device-a.toml` —— 设备 A 的配对配置（`protocol_version = 1`、令牌、`role = "initiator"`）；
- `pairing/device-b.toml` —— 设备 B 的配对配置（`protocol_version = 1`、令牌、`role = "responder"`）。

请妥善保管这两个设备文件；将它们分别复制到对应设备。除非传入 `--force`，该命令不会覆盖已有文件。

### 多设备房间（v2 路由）

要在一个房间中放入超过两台设备，请使用 2–32 个唯一设备名传入 `--devices`，并使用 `/v2/ws` 端点：

```sh
./target/release/pastespan-relay gen-pair \
  --ws-url wss://relay.example.com/v2/ws \
  --devices mac,windows,android \
  --out-dir ./pairing
```

这会写出 `relay.toml` 以及 `device-mac.toml`、`device-windows.toml` 和 `device-android.toml`。每个配对文件都包含 `protocol_version = 2`、各自的令牌以及完整的 `devices` 列表。每台设备通过比较设备名确定与每个对端的 Noise XX 角色（名称较小的一方发起），与每个对端分别运行独立的 Noise XX 会话/pin，并要求用户分别确认每个对端的指纹。中继只将每个加密帧路由给指定对端，并发送小型在线/离线 presence 帧；它仍然不存储任何数据，也从不读取载荷。旧版 v1 两设备房间和 `/v1/ws` 保持不变，继续可用。

本地校验并运行：

```sh
./target/release/pastespan-relay check-config --config config/relay.example.toml
./target/release/pastespan-relay serve --config pairing/relay.toml
curl -fsS http://127.0.0.1:8080/healthz
```

## 自部署 Beta（Docker Compose + Caddy 一条命令）

推荐的自部署 Beta 方式包含位于 `/admin` 的浏览器管理台：

```sh
cd relay
./scripts/selfhost-up.sh relay.example.com
```

前置条件：一台装有 Docker Compose v2 的主机、该主机名的 DNS 记录，并放行入站 TCP 80/443 和 UDP 443。脚本会把随机管理令牌写入 `.env`（权限 600），构建并启动 relay + Caddy，等待健康检查通过，然后输出管理台 URL 和令牌。Caddy 会自动获取并续期 TLS 证书；只有 Caddy 暴露端口。relay 以 UID 10001 运行，使用只读根文件系统和已丢弃的能力。

打开 `https://relay.example.com/admin`，输入管理令牌，用设备名（例如 `mac,windows,android`）创建房间，然后下载各设备的 `device-<name>.toml`，或扫描/复制其 `pastespan://pair?data=...` 二维码/链接。明文设备令牌只返回一次，只有 SHA-256 摘要会写入挂载卷 `relay_config`；0.3.0 中管理台的添加/移除设备以及重新生成配对行为未变，仍会轮换该房间的令牌，并立即使旧配对文件失效。Android 直接扫描二维码链接；Windows/macOS 将 TOML 下载到自己的数据目录。

### 扫码添加设备（`POST /v2/invite`，协议 v3）

新版桌面客户端（macOS/Windows）的 **添加设备** 按钮使用本机设备令牌调用 `POST /v2/invite`（请求体 `{"device_name":"phone-ab12","relay_url":"wss://relay.example.com/v2/ws"}`）。relay 只为新设备生成新令牌，**不轮换现有设备令牌**、不关闭现有连接，并原子持久化配置（`0600`，`/admin` 未启用时也可用）；响应一次返回 `room_id`、`relay_url`、`device_name`、`devices`、`token`、`toml`、`expires_at`（10 分钟有效），带 `Cache-Control: no-store`。同房间最多 8 个 pending 邀请（超出 `429`），非法名字/重名/房间满/非法 `relay_url` 返回 `400`，令牌缺失或未知返回 `401`；所有错误为 `{"error":"..."}` 且不回显令牌。新设备凭新令牌完成 `/v2/ws` 注册后成为正式成员；过期未认领的邀请会在认证/注册时被拒绝（`401`），后台约每 10 秒清理并从配置移除（不会让房间少于 2 台设备）。旧客户端连接不传 `caps=3`，不会收到新 presence 事件 `0x04 CAPS`，仍按旧流程工作，但看不到被邀请的新设备，需升级到支持 v3 的客户端。详见 [`docs/PAIRING.md`](docs/PAIRING.md) 与 [`docs/PROTOCOL.md`](docs/PROTOCOL.md)。

分步指南、备份/故障排查与限制：[`docs/SELFHOST.md`](docs/SELFHOST.md)。
三步客户端配对指南与更新兼容性保证：[`docs/PAIRING.md`](docs/PAIRING.md)。

### 云主机与 Kubernetes 一条命令部署

- **AWS EC2（CloudFormation）**：[`deploy/aws/README.md`](deploy/aws/README.md) 和 `deploy/aws/cloudformation-ec2.yaml` 会创建一台 EC2 实例、安全组、SSM 角色，并在 User Data 中运行 `deploy/cloud-bootstrap.sh`。
- **阿里云 ECS（ROS / SSH）**：[`deploy/aliyun/README.md`](deploy/aliyun/README.md) 和 `deploy/aliyun/ros-ecs.yaml` 使用相同的 bootstrap 流程创建一台 ECS 实例；已有 ECS 主机可通过 SSH 运行 `deploy/cloud-bootstrap.sh`。
- **Kubernetes（Helm）**：[`deploy/k8s/README.md`](deploy/k8s/README.md) 和 `deploy/k8s/install.sh` 会使用 PVC 持久化、Secret 管理令牌以及 Ingress/TLS 来部署单副本中继镜像 `ghcr.io/zs1621/pastespan-relay`。
- **任意 Linux VM**：`deploy/cloud-bootstrap.sh` 支持 Ubuntu/Debian/Amazon Linux/Alibaba Cloud Linux，并下载经校验和验证的 release 镜像与 Compose 包。

### CLI 替代方式与手动撤销

不使用管理台时，可通过 `gen-pair` 生成 `relay.toml` 和配对文件，以只读方式挂载配置，并在编辑或删除设备令牌哈希后发送 `SIGHUP` 重载：

```sh
docker compose exec relay kill -HUP 1
```

使用已撤销令牌的新连接会收到 HTTP 401，使用已移除或已轮换摘要的活动连接会以 WebSocket 关闭码 `4001` 断开。对端保持在线。真实的 `relay.toml` 配置和配对文件已被 gitignore 忽略；切勿提交令牌。注意默认 Compose 文件现在使用名为 `relay_config` 的命名卷，并要求设置 `PASTESPAN_ADMIN_TOKEN`；如果你更希望使用只读宿主机绑定挂载，请自行修改 `compose.yaml`。

## 配置参考

CLI 生成的配置见 [`config/relay.example.toml`](config/relay.example.toml)，自部署卷初始的空房间配置见 [`config/selfhost.toml`](config/selfhost.toml)。

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `listen` | `0.0.0.0:8080` | 容器/宿主机内的绑定地址 |
| `heartbeat_interval_secs` | `15` | 服务端 Ping 间隔 |
| `heartbeat_timeout_secs` | `45` | 空闲超时；必须大于 Ping 间隔 |
| `max_frame_bytes` | `65536` | 可接受的最大二进制帧 |
| `max_messages_per_second` | `40` | 每连接持续速率 |
| `rate_burst` | `80` | 令牌桶突发容量 |
| `max_outbound_queue` | `64` | 每连接排队帧数 |
| `rooms[].id` | 必填 | 高熵房间 ID |
| `rooms[].devices` | 2–32 | 设备名 + `token_sha256` |

## CI/CD

配置好仓库部署密钥后，`.github/workflows/deploy.yml` 会构建并测试中继，并通过 SSH 部署静态 Linux 二进制。生产主机名、网络细节、部署路径和本地操作手册有意不放入仓库，而是保存在本地被 gitignore 忽略的 `CICD.md` 中；仓库不会提交任何密钥或配对文件。

## 协议与健康检查

v1 旧版与 v2 路由多设备帧格式、配对文件、在线状态与关闭码见 [`docs/PROTOCOL.md`](docs/PROTOCOL.md)（英文）。

- `GET /healthz` → `200` JSON `{"status":"ok","service":"pastespan-relay","version":"0.3.0"}`。
- Docker 镜像和 Compose 服务内置 `curl` 健康检查。

## 测试

```sh
cargo test --all-targets
```

集成测试使用真实进程内 axum 服务器和 `tokio-tungstenite` 客户端，覆盖：健康检查、错误凭证、双向二进制转发、文本拒绝、重复设备、自部署管理台的认证/创建房间/签发配对/令牌轮换/移除设备/删除房间、`POST /v2/invite` 鉴权/校验/pending 上限/无管理令牌时的原子持久化、pending 认领与过期 GC、`caps=3` presence（`0x04 CAPS` 先于 `ONLINE`，旧连接永不收到 `0x04`），以及槽位清理、无离线存储、超大帧、限流、心跳清理、配置生成和重载后的令牌撤销。

如果本地没有 `cargo`，可运行 `./scripts/validate.sh`；它会报告缺少 Rust 工具链并以非零状态退出，而不会声称验证通过。随附的 CI 工作流会运行测试和带 `--locked` 的 release 构建。

## 升级、回滚与故障排查

升级（单实例；替换 relay 容器期间会短暂重连）：

```sh
git pull  # or deploy the new release directory
docker compose build relay
docker compose up -d
curl -fsS https://relay.example.com/healthz
```

回滚到上一个发布目录/镜像标签，然后执行：

```sh
docker compose up -d
curl -fsS https://relay.example.com/healthz
```

配置变更（包括撤销令牌）不需要重新构建镜像：

```sh
docker compose exec relay kill -HUP 1
docker compose logs --tail=50 relay
```

故障排查清单：

- `docker compose ps` 应显示 `relay` 处于 healthy 且 `caddy` 正在运行；查看 `docker compose logs caddy` 排查证书/DNS 错误（80/443 端口必须可从公网访问）。
- `curl -v https://relay.example.com/healthz` 应返回 200 JSON 和有效证书。
- `/v1/ws` 返回 HTTP 401 表示房间 ID 或每设备 bearer 令牌错误/已撤销；请确认配对文件与当前 `relay.toml` 中的哈希一致。
- WebSocket 关闭码 `4003` 表示第三台设备尝试加入两设备房间；`4009` 表示同一设备凭证重复连接；`4001` 表示其令牌已被撤销。
- 对于非回环主机，客户端会拒绝 `ws://` URL；在 Caddy 后面请始终使用 `wss://`。日志有意省略房间 ID、令牌和载荷，因此请按时间和错误码而不是 URL 进行关联。
