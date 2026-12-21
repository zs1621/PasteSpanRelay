# Kubernetes / Helm 一键部署

Helm chart 位于 `deploy/k8s/helm/pastespan-relay`，默认使用
`ghcr.io/zs1621/pastespan-relay:0.2.0` 镜像、单副本 Deployment、PVC 持久化配置和 `/admin`
管理台。

> **单副本约束**：relay 的房间和设备在线状态保存在内存中，必须保持 `replicaCount: 1`，不能
> 水平扩容多个副本共享同一个 Service。升级时 chart 使用 `Recreate` 策略。

## 前置条件

- Kubernetes 1.25+ 与 Helm 3；
- 可用的 Ingress Controller（默认按集群默认 ingressClass；可用 `INGRESS_CLASS` 指定）；
- 默认 StorageClass（或用 `STORAGE_CLASS` 指定）；
- 域名解析到 Ingress 入口；
- TLS 可以由 cert-manager 自动签发（设置 `CERT_MANAGER_ISSUER`，默认按 `ClusterIssuer`），也可
  预先创建包含该域名的 TLS Secret 后把 `ingress.certManager.enabled=false`、设置
  `ingress.tls.secretName`（通过 Helm `--set`）。

## 一条命令部署

```sh
cd deploy/k8s
./install.sh relay.example.com
```

脚本自动生成管理令牌、安装/升级 Release、创建 PVC/Secret/Ingress 并输出管理台地址和令牌：

```text
Admin URL: https://relay.example.com/admin
```

等 Pod 就绪且 DNS/TLS 生效后，打开 `/admin` 输入令牌，再按 [配对流程](../docs/PAIRING.md) 完成
客户端配对。

## 常用配置（Helm）

```sh
helm upgrade --install pastespan-relay ./helm/pastespan-relay \
  --namespace pastespan-relay --create-namespace \
  --set domain=relay.example.com \
  --set existingSecret=pastespan-relay-admin \
  --set image.tag=0.2.0 \
  --set persistence.storageClass=local-path \
  --set ingress.className=nginx
```

- 已有 Secret 时不要传 `adminToken`，创建包含 `PASTESPAN_ADMIN_TOKEN` 的 Secret 并设置
  `existingSecret`；
- 修改配置后执行 `helm upgrade`；PVC 保留，已配对设备和管理台创建的房间不受 Pod 重启影响；
- 管理台/配对信息写入 `/etc/pastespan/relay.toml`，由 PVC 持久化；设备令牌只保存哈希；
- 查看状态与日志：

  ```sh
  kubectl -n pastespan-relay rollout status deployment/pastespan-relay
  kubectl -n pastespan-relay logs deployment/pastespan-relay
  ```

- 卸载：`helm uninstall pastespan-relay -n pastespan-relay`（PVC 需手动删除，避免误删配对配置）。

## 私有镜像仓库或离线集群

如果集群不能拉取 GHCR，先将 Release 附件中的镜像归档导入节点/私有仓库：

```sh
docker load -i pastespan-relay-0.2.0-docker-linux-amd64.tar.gz
docker tag pastespan-relay:0.2.0 registry.example.com/pastespan-relay:0.2.0
docker push registry.example.com/pastespan-relay:0.2.0
```

部署时传 `--set image.repository=registry.example.com/pastespan-relay --set image.tag=0.2.0`；
私有仓库认证可通过集群 `imagePullSecrets` 配置。

## 安全默认值

- 容器以 UID/GID `10001` 非 root 运行，禁止提权，只读根文件系统，丢弃全部 capabilities；
- `PASTESPAN_ADMIN_TOKEN` 只放在 Kubernetes Secret 中；
- 健康检查直接执行容器内 `pastespan-relay health`，不依赖 shell/curl；
- 仅 Ingress 暴露 HTTP，不创建 NodePort/LoadBalancer 直连 8080。
