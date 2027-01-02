# Kubernetes（Kustomize）部署

用于将 `fast-relay` 以高可用方式运行在 Kubernetes 上的生产向清单：单个 PostgreSQL 16 主库、
位于同一个 Service 之后的两个无状态 Director、三个可在关闭前优雅 drain 的 Cell，以及提供
`/ui/` 并反向代理 Director API 的 Console Web。

英文文档：[README.md](./README.md)。

## 拓扑

| 工作负载 | 类型 | 副本数 | 说明 |
| --- | --- | --- | --- |
| `postgres` | StatefulSet + headless Service | 1 | PostgreSQL 16，通过 `volumeClaimTemplates` 创建 PVC，使用 `pg_isready` 探测。生产环境请替换为托管或高可用数据库。 |
| `director` | Deployment + Service + PDB | 2 | 无状态，共用 PostgreSQL、签名密钥与 internal secret。Service 为 `fast-relay-director:8080`，PDB `minAvailable: 1`。 |
| `cell` | StatefulSet + headless Service + PDB | 3 | `cell-0`..`cell-2`；PDB `minAvailable: 2`；`/readyz` 与 `/healthz` 探测；SIGTERM 前通过 `preStop` 向 Director 发起 drain。 |
| `console-web` | Deployment + Service | 1 | nginx 在 `/ui/` 提供 Vite 构建产物，并把 `/v1/`、`/healthz`、`/readyz`、`/metrics` 代理到 `DIRECTOR_UPSTREAM`（默认 `http://fast-relay-director:8080`）。 |

所有组件均以非 root 运行；在可行处启用只读根文件系统、丢弃全部 Linux capability，并使用
`RuntimeDefault` seccomp。

## 目录结构

```text
Dockerfile                 多阶段 Rust 构建 -> 最小非 root 运行时（fast-relay + curl）
.dockerignore
console-web/Dockerfile     Vite 构建 -> nginx 运行时
console-web/nginx.conf     /ui/ SPA 与 Director 反向代理（${DIRECTOR_UPSTREAM}）
console-web/docker-entrypoint.sh
deploy/k8s/base/           namespace、ConfigMap、Secret 模板、PG、Director、Cell、Console Web
deploy/k8s/overlays/dev/   base + NodePort 暴露（30080 控制台、30800 Director、30201-30203 Cells）
deploy/k8s/overlays/demo/  dev + echo、6 个 HostAgent、mux/raw 流量与配对种子 Job
deploy/k8s/scripts/        create-secrets.sh 辅助脚本
```

## 前置条件

- Kubernetes 1.27+ 与 `kubectl`（内置的 `kubectl kustomize` 即可）。
- PostgreSQL PVC 需要一个默认 `StorageClass`；若集群没有，请在 `base/postgres.yaml`
  或 overlay 中 patch `volumeClaimTemplates[0].spec.storageClassName`。
- 能加载下面两个镜像的容器运行时。

## 构建镜像

```sh
docker build -t fast-relay:dev .
docker build -t console-web:dev console-web/
```

若集群在别处，请推送到镜像仓库，并用 Kustomize overlay 的 `images:` 覆盖镜像名/tag，
不要直接修改 `base/`。

## Secret（切勿提交真实密钥）

`fast-relay-secrets` 需要包含四个键：

| 键 | 用途 |
| --- | --- |
| `signing-key.pem` | 所有 Director 共用的 ES256（P-256）PKCS#8 私钥，使用 PostgreSQL 时必填。 |
| `admin-secret` | 运维密钥，接受 `x-fast-relay-admin-secret`（Cell 的 `preStop` drain 也会使用）。 |
| `internal-secret` | Director <-> Cell 内部调用认证共用的密钥。 |
| `postgres-password` | PostgreSQL `relay` 用户密码；Director 用它拼出 `DATABASE_URL`。 |

`base/secret.example.yaml` 和 `overlays/dev/secret.env.example` 是
**仅示例 / 仅开发** 模板，值明显为占位符，且不在 kustomization 中；直接套用无法启动可用的
Director。

请以带外方式创建真实 Secret；`deploy/k8s/scripts/create-secrets.sh` 会生成新的签名密钥
和随机密钥：

```sh
# 使用 fast-relay keygen（或 openssl）与 kubectl；不会覆盖已存在的 Secret。
deploy/k8s/scripts/create-secrets.sh
```

或手动执行：

```sh
fast-relay keygen signing-key --out signing-key.pem
kubectl create namespace fast-relay
kubectl -n fast-relay create secret generic fast-relay-secrets \
  --from-file=signing-key.pem=signing-key.pem \
  --from-literal=admin-secret="$(openssl rand -hex 24)" \
  --from-literal=internal-secret="$(openssl rand -hex 32)" \
  --from-literal=postgres-password="$(openssl rand -hex 24)"
```

之后读取 admin secret：

```sh
kubectl -n fast-relay get secret fast-relay-secrets -o jsonpath='{.data.admin-secret}' | base64 -d
```

**生产注意。** 离线生成并备份签名密钥；丢失后所有 Host/Client token 都会失效。轮换密钥时，
在旧 token 仍有效期间把旧密钥文件列到每个 Director 的 `FAST_RELAY_VERIFY_KEY_PATHS`，
先滚动 Director 和 Cell，再移除旧密钥。生产环境优先使用外部密钥管理（Sealed Secrets、
External Secrets、Vault）而不是手工 `kubectl create secret`。仓库里的示例模板只是占位符。

## 部署 base + dev overlay

```sh
kubectl apply -k deploy/k8s/overlays/dev
kubectl -n fast-relay rollout status statefulset/postgres
kubectl -n fast-relay rollout status deployment/director
kubectl -n fast-relay rollout status statefulset/cell
kubectl -n fast-relay rollout status deployment/console-web
```

`dev` overlay 暴露：

- Console Web（同时代理 `/v1/`、`/healthz`、`/readyz`、`/metrics`）：
  `http://<node>:30080/ui/`
- Director API：`http://<node>:30800`
- 每个 Cell 的 WebSocket 入口：`http://<node>:30201`、`30202`、`30203`
  （每个 StatefulSet Pod 一个 NodePort Service，通过
  `statefulset.kubernetes.io/pod-name` 选择）。

Cell 默认通告 headless DNS 地址
（`ws://cell-N.fast-relay-cell-headless.<namespace>.svc.cluster.local:8080`），供集群内
Host 与 Dialer 使用。若要服务集群外 Host/Dialer，请在**仓库之外的集群专用 overlay** 中给
Cell StatefulSet 设置 `CELL_ADVERTISE_HOST`（可选调整 `CELL_ADVERTISE_PORT_BASE`，默认
`30201`）：

```yaml
# 本地 overlay patch 示例（把 <NODE_HOST> 换成外部可达的主机名/IP）：
patches:
  - target:
      kind: StatefulSet
      name: cell
    patch: |-
      - op: add
        path: /spec/template/spec/containers/0/env/-
        value: { name: CELL_ADVERTISE_HOST, value: "<NODE_HOST>" }
```

`CELL_ADVERTISE_HOST` 会与 `CELL_ADVERTISE_PORT_BASE`（默认 `30201`）加上 StatefulSet
序号组合，因此 `cell-0/1/2` 分别通告 `ws://<NODE_HOST>:30201`、`:30202`、`:30203`。
NodePort、集群地址等环境相关内容不要提交到公共仓库。

## 可选 demo overlay

`overlays/demo` 基于 `overlays/dev`，在不污染 `base/` 的前提下增加一套自包含 demo：

- `demo-echo`：给 demo Host 使用的 TCP echo 目标。
- `demo-host`：6 个 HostAgent 的 StatefulSet，把 6 个 demo endpoint 暴露给由 Director
  放置的 Cell（每个 Cell 两个）。
- `demo-traffic`：用共享签名密钥签发 client token，启动 6 个 mux 与 6 个 raw dialer，
  并持续发送 echo 流量，使 splice 保持活跃。
- `demo-pairing-seed`：一次性 Job，创建已配对 Host、活跃 Client、1 个已吊销 Client、
  已使用 invite，以及 2 个 24 小时待接受 invite（新库幂等；已有设备时跳过）。

```sh
kubectl apply -k deploy/k8s/overlays/demo
kubectl -n fast-relay wait --for=condition=complete job/demo-pairing-seed --timeout=180s
```

不要在生产环境部署 demo overlay。

## 健康检查、就绪与滚动升级

- **Director**：`readinessProbe: GET /readyz`（PostgreSQL 可达），
  `livenessProbe: GET /healthz`，PDB `minAvailable: 1`，RollingUpdate
  `maxUnavailable: 0`。
- **Cell**：`readinessProbe: GET /readyz`（JWKS 验证器就绪且未 draining），
  `livenessProbe: GET /healthz`，PDB `minAvailable: 2`，
  `terminationGracePeriodSeconds: 60`。
- **Cell preStop drain**：在 Kubernetes 发送 SIGTERM 之前，Cell 会带
  `x-fast-relay-admin-secret` 调用
  `POST http://fast-relay-director:8080/v1/admin/cells/${CELL_ID}/drain`，请求体为
  `{"grace_ms": <CELL_DRAIN_GRACE_MS>}`，然后等待 `CELL_DRAIN_WAIT_SECONDS`
  （ConfigMap 默认 15s / 12s）。等待期间 `/readyz` 返回未就绪，新迁移的 Host 重连到其他
  Cell，已有 splice 要么自行结束，要么在 drain 截止时间以 4002 关闭。请成对调整这两个值，
  并让 `terminationGracePeriodSeconds` 明显大于等待时间。

## 验证

```sh
kubectl -n fast-relay get pods,svc,endpoints,pdb
kubectl -n fast-relay logs -l app.kubernetes.io/component=cell --tail=50

ADMIN_SECRET="$(kubectl -n fast-relay get secret fast-relay-secrets -o jsonpath='{.data.admin-secret}' | base64 -d)"
curl -fsS http://<node>:30080/ui/ | head
curl -fsS -H "x-fast-relay-admin-secret: ${ADMIN_SECRET}" http://<node>:30080/v1/admin/status
curl -fsS -H "x-fast-relay-admin-secret: ${ADMIN_SECRET}" http://<node>:30080/v1/admin/devices
curl -fsS -H "x-fast-relay-admin-secret: ${ADMIN_SECRET}" http://<node>:30080/v1/admin/pair/invites
```

预期：`postgres-0` Running，两个 Director Ready 且 Service 有 2 个 Endpoint，
`cell-0`/`cell-1`/`cell-2` Ready，`console-web` Ready；Host 与 Dialer 连上后，
`/v1/admin/status` 中 3 个 Cell healthy，active splices/leases > 0。

## 生产检查清单

- 用真实生成的密钥替换示例 Secret，并在 git 之外管理（External Secrets / Sealed Secrets /
  Vault）。
- 用 digest 固定镜像；私有仓库需配置 `imagePullSecrets`。
- PostgreSQL 使用托管或主从高可用并开启备份；单副本 StatefulSet 仅用于开发/demo。
- 配置 TLS（cert-manager 或 ingress/终止代理），并只在 `FAST_RELAY_CORS_ORIGINS` 中列出真实
  控制台源。
- 确保集群时钟经 NTP 同步，偏差远小于 `cell_timeout_ms`。
- 将 Director/Cell 副本分散到不同节点/可用区，并添加 NetworkPolicy。
- 不要在集群外暴露 PostgreSQL 或 Cell 内部端口。
- 不要在生产环境部署 `overlays/demo`。

## 故障排查

```sh
kubectl -n fast-relay describe pod -l app.kubernetes.io/component=director
kubectl -n fast-relay logs -l app.kubernetes.io/component=director --tail=100
kubectl -n fast-relay get events --sort-by=.lastTimestamp | tail -30
kubectl -n fast-relay port-forward svc/fast-relay-director 8080:8080
```
