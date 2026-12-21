# 阿里云 ECS 一键部署

## 方式 A：ROS 控制台一键创建（推荐）

1. 打开阿里云资源编排 ROS 控制台：资源编排 → 堆栈 → 创建堆栈 → 使用模板创建。
2. 上传 `ros-ecs.yaml`，选择地域、可用区和镜像（Ubuntu/Debian/Alibaba Cloud Linux），并填写：
   - `DomainName`：例如 `relay.example.com`
   - `AdminToken`：至少 16 位随机字符串（`openssl rand -hex 32`）
   - `RelayVersion`：默认 `0.2.0`
   - `InstanceType`、`ImageId`、`VpcId`、`VSwitchId`：按控制台下拉选择
3. 创建堆栈。实例启动后 User Data 会自动运行 `deploy/cloud-bootstrap.sh`：安装 Docker、下载
   PasteSpan Relay `0.2.0` 的镜像和部署包、启动 relay + Caddy（80/443 TCP 与 443 UDP 已放行）。
4. 把 `DomainName` 的 A 记录指向堆栈输出 `PublicIp`。等待 2–4 分钟，访问
   `https://<DomainName>/admin`，输入 `AdminToken`，再按 [配对流程](../docs/PAIRING.md) 完成客户端配对。

`AdminToken` 也会保存在实例 `/opt/pastespan-relay/admin-token`（权限 600）；部署日志位于
`/var/log/pastespan-bootstrap.log`，应用目录位于 `/opt/pastespan-relay/app`。

## 方式 B：已有 ECS 上 SSH 一条命令

对一台已经运行的 Ubuntu/Debian/Alibaba Cloud Linux ECS，执行：

```sh
ssh root@<ECS公网IP> \
  "PASTESPAN_DOMAIN=relay.example.com PASTESPAN_ADMIN_TOKEN='<至少16位随机令牌>' bash -s" \
  < deploy/cloud-bootstrap.sh
```

脚本会安装 Docker、加载 release 镜像并启动服务。记得在 ECS 安全组中放行 TCP 80/443 和 UDP 443，
并把域名解析到该实例公网 IP。该方式同样适用于 AWS EC2、轻量应用服务器等其他 Linux 云主机。

## 常见问题

- 查看服务：`cd /opt/pastespan-relay/app && docker compose ps`
- 查看日志：`docker compose logs --tail=100 relay caddy`
- 健康检查：`docker exec $(docker ps -qf name=relay) /usr/local/bin/pastespan-relay health --addr 127.0.0.1:8080`
- 管理令牌：`sudo cat /opt/pastespan-relay/admin-token`
- 如果不用 ROS，也可以在已有 Linux ECS 上直接使用仓库的 `deploy/cloud-bootstrap.sh` 或
  `scripts/selfhost-up.sh`。
