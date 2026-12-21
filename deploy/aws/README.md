# AWS EC2 一键部署（CloudFormation）

模板 `cloudformation-ec2.yaml` 会创建一台 Amazon Linux 2023 x86_64 EC2、放行 HTTP/HTTPS/QUIC
（80/443 TCP、443 UDP）的安全组、SSM Session Manager 角色，并在 User Data 中运行
`deploy/cloud-bootstrap.sh`，从 PasteSpan Release 下载并启动 `PasteSpan Relay 0.2.0` 的
Docker 镜像和 Compose 部署包。实例无需 SSH 密钥，可用 Session Manager 连接排障。

## 准备

- 一个域名（例如 `relay.example.com`），稍后把 A 记录指向堆栈输出的 `PublicIp`。
- 至少 16 位随机管理令牌：

  ```sh
  ADMIN_TOKEN="$(openssl rand -hex 32)"
  ```

- 本机已配置 AWS CLI 凭证和默认区域。

## 一条命令部署

```sh
aws cloudformation deploy \
  --template-file deploy/aws/cloudformation-ec2.yaml \
  --stack-name pastespan-relay \
  --capabilities CAPABILITY_IAM \
  --parameter-overrides \
    DomainName=relay.example.com \
    AdminToken="$ADMIN_TOKEN" \
    RelayVersion=0.2.0
```

查看输出并配置 DNS：

```sh
aws cloudformation describe-stacks \
  --stack-name pastespan-relay \
  --query 'Stacks[0].Outputs' --output table
```

把域名的 A 记录指向输出中的 `PublicIp`。Cloud-init 可能需要 2–4 分钟安装 Docker、下载镜像并启动
Caddy；DNS 生效且证书签发后访问 `https://relay.example.com/admin`，输入 `AdminToken`，然后按
[配对流程](../docs/PAIRING.md) 创建房间并配对客户端。

也可在 AWS Console 的 CloudFormation → Create stack → Upload a template file 上传
`cloudformation-ec2.yaml`，填写同样的三个参数。

## 检查与清理

通过 Session Manager 连接实例后查看日志：

```sh
sudo tail -n 100 /var/log/pastespan-bootstrap.log
sudo cat /opt/pastespan-relay/README.txt
cd /opt/pastespan-relay/app && sudo docker compose ps
```

删除整个堆栈（会停止实例和公网 IP，EBS 一并删除）：

```sh
aws cloudformation delete-stack --stack-name pastespan-relay
```

> 模板默认只开放 80/443，不开放 SSH；如需 SSH 可自行添加安全组规则。管理令牌通过 CloudFormation
> 参数传入并保存在实例 `/opt/pastespan-relay/admin-token`（权限 600），CloudFormation 堆栈参数带
> `NoEcho`。
