[English](./README.md) | 简体中文

# fast-relay

零入站、端到端加密的盲中继，Rust 实现：高可用控制面（多个 Director 共用 PostgreSQL）
加只转发密文的数据面（Cell）。

`fast-relay` 让私有服务（**Host**）在不开放任何监听端口的前提下暴露本地 TCP 目标。
Host 主动连到中继 **Cell**；客户端（**Dialer**）向 **Director** 询问 Host 在哪里并拿到
短时 lease；Cell 把两条 WebSocket 连接拼接起来，转发它读不懂的帧。每条 splice 的密钥由
Host 与 Dialer 直接协商。

- **Host 零入站**：Host 只发起出站 WebSocket 连接。
- **盲中继**：Cell 转发 Noise XX（`Noise_XX_25519_ChaChaPoly_SHA256`）密文记录，
  从不持有数据面密钥，也看不到明文。
- **固定 Host 身份**：Host 在 Noise 握手中证明一把持久的 X25519 密钥，Dialer 用
  `--host-pubkey` 固定它，中继无法冒充 Host。Host 在 Cell 上入座前也要向 Cell 证明同一把密钥。
- **多路复用（`mux_v1`）**：一条 splice 承载多条逻辑 TCP 流，各自有流控、半关闭与 reset。
  Cell 看到的只是一条密文流。
- **无状态、双活的 Director**：所有 Director 读写同一个 PostgreSQL。放置、epoch、lease、
  吊销与 drain 都是事务，任何一个 Director 都能回答任何请求。单机使用 SQLite。
- **类型化的能力凭证**：ES256 JWT，scope 是和类型（`client_connect`、`host_base`、
  `host_assigned`、`dialer_lease`、`admin`），支持多密钥轮换、按 `jti` 吊销 Host 凭证、
  一次性 splice 加入票据，以及已入座 Host 的带内续期。
- **处处有界**：每个等待都有截止时间，每个队列都有字节预算，每个槽位都有负责释放它的所有者。
  即使别的 Cell 挂起，吊销也能到达存活的 Cell；推送丢失时由心跳对账补上。
- **一套配置**：TOML 文件、`FAST_RELAY_*` 环境变量与命令行参数共用一份经过校验的 schema
  （`fast-relay config example`、`fast-relay config validate`）。
- **运维控制台**：独立的 React SPA（`console-web/`）与 Electron 外壳（`console-desktop/`）。
  Rust 二进制不内嵌任何前端资源。

设计细节见 [docs/architecture.zh-CN.md](./docs/architecture.zh-CN.md)。

## 工作区布局

| 路径 | 内容 |
|---|---|
| `crates/relay-proto` | 线上类型、能力声明、握手帧、mux 帧、Host 证明 transcript、TypeScript 导出。无 I/O。 |
| `crates/relay-store` | 权威状态：事务执行器、同一引擎之上的 PostgreSQL 与 SQLite 后端、迁移。 |
| `crates/relay-core` | Director 与 Cell 服务、签发与密钥跟随、配置、TLS 监听、限流、指标。 |
| `crates/relay-sdk` | Host agent、Dialer、端到端加密、多路复用、TCP 隧道。 |
| `crates/relay-cli` | `fast-relay` 二进制。 |
| `console-web/`、`console-desktop/` | 运维控制台及其桌面外壳。 |
| `config.example.toml` | 全部配置项及默认值，由 `fast-relay config example` 生成。 |

## 快速开始（单机）

```sh
cargo build --release
alias fast-relay=target/release/fast-relay

# 终端 1：在 127.0.0.1:9000 启动 combined Director + Cell。
# 签名密钥与 SQLite 数据库创建在 .fast-relay/ 下。
fast-relay serve --admin-secret "$ADMIN_SECRET"

# 终端 2：用 .fast-relay/ 里的密钥签发凭证。
HOST_TOKEN=$(fast-relay token issue --scope host-base --endpoint echo@dev)   # 默认 30 天
CLIENT_TOKEN=$(fast-relay token issue --scope client --endpoint echo@dev)    # 默认 1 小时

# 暴露本地 TCP 服务。该进程只发起出站连接。
# 它会在 stdout 打印 Host 公钥，供 Dialer 固定。
fast-relay expose --cell ws://127.0.0.1:9000 --endpoint echo@dev --token "$HOST_TOKEN" \
  --target 127.0.0.1:7777

# 终端 3：本地监听，把每条连接送到该 endpoint。
fast-relay --director-url http://127.0.0.1:9000 dial --endpoint echo@dev --token "$CLIENT_TOKEN" \
  --listen 127.0.0.1:7000 --host-pubkey "$HOST_PUBKEY" --mux
```

不带 `--host-pubkey` 时，`dial` 接受任意 Host 公钥，并打印一条告警：此时中继可以冒充 Host。
不带 `--mux` 时，每条本地连接各用一条 splice。raw splice 就是一条 WebSocket，没有半关闭：
任何一方结束时，它已发出的数据会被送达，然后整条 splice 结束。写完之后还要继续读的协议
需要 `--mux`。

`--cell` 必须与该 Cell 对外通告的 WebSocket 地址（`advertise_url`）完全一致：Host 把密钥证明
绑定在自己拨打的 origin 上，Cell 若以另一个 origin 应答会被拒绝。

### TLS

```sh
fast-relay serve --tls-cert-path cert.pem --tls-key-path key.pem
fast-relay --ca-cert ca.pem expose --cell wss://relay.example:9000 ...
fast-relay --ca-cert ca.pem --director-url https://relay.example:9000 dial ...
```

握手并发进行，每个握手受 `tls_handshake_timeout_ms` 限制，同时最多 `max_tls_handshakes` 个。
不发 ClientHello 的连接会被丢弃，不会拖慢其他人。

### 运维

```sh
export FAST_RELAY_DIRECTOR=http://127.0.0.1:9000 FAST_RELAY_ADMIN_SECRET="$ADMIN_SECRET"

fast-relay status                                   # Cell、路由、seat、lease、准入
fast-relay revoke --endpoint echo@dev               # 结束它的 splice（关闭码 4001）与 lease
fast-relay revoke --lease lease_...                 # 单个 lease 及其 splice
fast-relay cell drain cell-1 --grace-ms 300000      # 不再接新 Host 与 Dialer；5 分钟后关闭剩余 splice
fast-relay cell undrain cell-1
fast-relay token revoke --token "$HOST_TOKEN"       # 按 jti 吊销一个 Host 凭证
```

管理 token（`fast-relay token issue --scope admin`，`--admin-token`）可以代替管理密钥。
`revoke` 会列出没有及时确认的 Cell（`unconfirmed_cells`）；它们会在下一次心跳时执行该吊销。

## Director 控制台 UI（`console-web/` + `console-desktop/`）

控制台是独立 SPA，可连接任意 Director Base URL。登录页与顶部连接栏都可以填写
Director Base URL（由 Director 托管时默认同源，独立运行/开发/Electron 时默认
`http://127.0.0.1:19480`），并可保存多个命名环境配置、切换集群。可使用管理密钥
（`x-fast-relay-admin-secret`）或管理 JWT 登录；凭据仅保存在当前标签页/会话的
浏览器 `sessionStorage` 中。

支持三种运行方式：

```sh
# 1. 独立控制台（Vite dev 或静态 dist）连接独立 Director。
npm --prefix console-web ci
npm --prefix console-web run dev                 # http://127.0.0.1:5173，默认 Director http://127.0.0.1:19480

# 跨域时必须把控制台 origin 显式加入 Director 的 CORS 允许列表：
fast-relay serve --role director --listen-addr 127.0.0.1:19480 \
  --internal-secret "$INTERNAL_SECRET" \
  --cors-origins http://127.0.0.1:5173

# 静态构建产物可交给任意 Web 服务器（nginx、python -m http.server 等）：
npm --prefix console-web run build
npx --prefix console-web vite preview --base /ui/ --port 4173

# 2. 可选单机模式：由 Director 二进制挂载 console-web/dist。
fast-relay serve --listen-addr 127.0.0.1:19480 \
  --ui-dir console-web/dist                     # 提供 /ui（并将 / 重定向到 /ui）

# 3. Electron 桌面壳，复用同一份 console-web 构建产物。
npm --prefix console-web run build
npm --prefix console-desktop ci
npm --prefix console-desktop run start           # 原生窗口加载 ../console-web/dist
npm --prefix console-desktop run dev             # Vite dev server + Electron
npm --prefix console-desktop run dist            # electron-builder 打包 macOS .app/.dmg
```

控制台延续深色 obsidian NOC 交互，布局按 IDE 的方式组织。顶部是 KPI 指标条，其下的
拓扑画布是中央主舞台：周围面板让出多少空间，它就占多少。

两个拓扑视图（集群拓扑、客户端连接图）都支持拖拽平移，以及用滚轮或触控板捏合以
光标为锚点缩放，范围 25%–350%。画布内的浮动工具条提供缩小、放大、适应画布和 1:1；
双击空白处同样会适应画布。视图在用户手动移动之前保持自适应；一旦手动移动，任何
轮询刷新都不会再改变它。客户端连接图的发起方一侧只列出 `splice` Lease：宿主机
持有的 `host_assign` 控制票据不是客户端。

底部停靠面板有七个标签。**Cell 节点**、**Endpoint 路由**、**Lease 租约**是资源
表格，各自支持 `/` 过滤与行内 `DRAIN` / `REVOKE`。另外四个是：

1. **设备与配对**：已配对设备与配对邀请；一键生成一次性配对码（Host/Client
   角色、已有或自定义 Endpoint、可选标签与有效期），可复制配对码及带当前
   Director URL 的 `fast-relay pair redeem` 命令；查看设备详情并在二次确认后吊销设备。
2. **事件流**：对比每次 `/v1/admin/status` 快照，流式展示毫秒时间戳的变化
   （`CELL ONLINE`、`HEARTBEAT`、`ROUTE ADD`、`LEASE ISSUED`、`LEASE REVOKED`、
   `API DRAIN`、`API REVOKE`、`API PAIR INVITE`、`API REVOKE DEVICE` 等），支持过滤与清空。
3. **指标**：6 张滑动趋势图、解析后的指标明细表与原始 `/metrics` 文本视图。
4. **API 调试**：记录最近发出的真实管理请求及 JSON 请求/响应体，便于排查与复制。

面板可拖拽上边缘调整高度，可最大化覆盖主舞台，也可向下收起为一条 32 px 的标签栏
（`⌘J` / `Ctrl+J`）；点击标签栏里的任意标签会直接展开到该标签。点击表格行或拓扑
节点会在两处同步选中，并打开停靠在右边缘、与主舞台并排的 Node Inspector，可拖拽其
左边缘调整宽度。Drain / Revoke 采用两步确认并展示实时 API 结果卡片。面板的高度、
状态、当前标签以及 Inspector 的宽度保存在 `localStorage`。

`⌘K` / `Ctrl+K` 打开 `cmdk` 模糊命令面板，可搜索 Cell、Endpoint、Lease、Device
以及操作（`drain <cell>`、`revoke <lease|endpoint|device>`、`pair invite`、`refresh`、
`toggle pause`、`switch director environment`）；`j`/`k` 移动选择，`d` 执行
drain，`r` 执行 revoke，`/` 聚焦过滤，`Esc` 关闭 Inspector。Drain/Revoke 与错误提示使用 `sonner`
toast，轮询/缓存/暂停以及操作后的缓存失效使用 `@tanstack/react-query`。分离模式下，控制台通过仅限管理员的代理
`GET /v1/admin/cells/{cell_id}/metrics` 将 Director `/metrics` 与各 Cell 指标聚合
展示。在 macOS Electron 中，preload 桥仅暴露最小桌面元数据，顶部栏会自动预留
信号灯间距并设置 `-webkit-app-region: drag` / `no-drag` 区域。

前端源码、生成绑定与 CI 命令：

```sh
# 重新生成 ts-rs v11 TypeScript 绑定（签入在 console-web/src/generated/）。
fast-relay generate-ts --out console-web/src/generated   # 或：just generate-ts

# 构建/运行独立控制台（不签入 dist/）。
npm --prefix console-web ci --registry=https://registry.npmjs.org/
npm --prefix console-web run build                        # 或：just console-web-build

# 编译 Electron main/preload TypeScript（CI 跳过 Electron 二进制下载）。
ELECTRON_SKIP_BINARY_DOWNLOAD=1 npm --prefix console-desktop ci --registry=https://registry.npmjs.org/
npm --prefix console-desktop run build                    # 或：just console-desktop-build
```

## 高可用部署

```mermaid
%%{init: {"flowchart": {"curve": "step"}}}%%
flowchart LR
    H[Host] -->|"/v1/assign"| LB[负载均衡]
    D[Dialer] -->|"/v1/resolve"| LB
    LB --> DA[Director A]
    LB --> DB[Director B]
    DA --> PG[(PostgreSQL)]
    DB --> PG
    C1[Cell 1] -->|心跳| LB
    C2[Cell 2] -->|心跳| LB
    H -.->|control + splice| C1
    D -.->|splice| C1
    classDef node fill:#D8DEE9,stroke:#7B8794,color:#2E3440
    classDef store fill:#E5D9C9,stroke:#A3917B,color:#2E3440
    class H,D,LB,DA,DB,C1,C2 node
    class PG store
```

Director 自身不保存状态。可以在负载均衡后面运行任意多个；它们必须共用数据库、签名密钥与
内部密钥。

Kubernetes 清单（PostgreSQL 16 + 2 个无状态 Director + 3 个带优雅 drain 的 Cell +
Console Web，含 Kustomize base/dev/demo overlay 与生产检查清单）见
[deploy/k8s/README.zh-CN.md](./deploy/k8s/README.zh-CN.md)。

```sh
fast-relay keygen signing-key --out /etc/fast-relay/signing-key.pem

# 每个 Director（所有 Director 使用同一份文件）：
fast-relay serve --config /etc/fast-relay/director.toml
#   role = "director"
#   listen_addr = "0.0.0.0:9000"
#   database_url = "postgres://relay:...@db.internal/fast_relay"
#   signing_key_path = "/etc/fast-relay/signing-key.pem"
#   internal_secret = "..."

# 每个 Cell：
fast-relay serve --config /etc/fast-relay/cell.toml
#   role = "cell"
#   cell_id = "cell-1"
#   director_url = "https://directors.internal"
#   advertise_url = "wss://cell-1.relay.example"
#   internal_url = "https://cell-1.internal:9000"
#   internal_secret = "..."

# 由 Director 决定放置的 Host：
fast-relay --director-url https://directors.example expose --endpoint echo@dev --token "$HOST_TOKEN" \
  --target 127.0.0.1:7777
```

行为说明：

- **放置。** `/v1/assign` 给 Host 一个 Cell、一个路由 epoch，以及绑定到两者的短时票据。
  空闲 Host 按各 Cell 已有的 Host 数分散。已放置的 Host 留在原地；只有重连才会把它从
  已死或正在 drain 的 Cell 上移走，每次移动 epoch 加一。
- **隔离（fencing）。** lease 与票据都带 epoch。移动之前签发的 lease 会被判为过期，
  Host 留在旧 Cell 上的 seat 会被旧 Cell 关闭。
- **故障转移。** Host 在 `control_silence_timeout` 内收不到 Cell 的任何帧，就向 Director
  重新申请位置。Cell 的一次拒绝不是终局：只有 Director 拒绝 Host 自己的凭证才会让 agent
  停止，此时 `expose` 以非零码退出。
- **Drain。** 正在 drain 的 Cell 不再接新 Host 与 Dialer。它上面的 Host 迁到别的 Cell，
  已有的 splice 继续运行，直到自行结束或被 drain 截止时间关闭（4002）。
- **密钥轮换。** 旧密钥签发的 token 仍有效期间，在每个 Director 的 `verify_key_paths`
  里列出旧密钥。Cell 跟随 `/v1/jwks.json`；连不上 Director 的 Cell 会把最后一份密钥集
  保留 `jwks_max_stale_ms`。
- **时钟。** Director 之间会比较彼此写入的心跳时间。请用 NTP 同步时钟，偏差要远小于
  `cell_timeout_ms`。
- **升级。** 本版本使用控制协议 2 与新的 token 格式，与更早的构建不互通：Director 与 Cell
  一起升级，重新签发 Host 与客户端 token，再升级 Host 与 Dialer。

## 配置

`fast-relay serve` 的每个配置项都可以在三处给出，优先级如下：

```text
命令行 (--lease-ttl-secs 60)  >  环境变量 (FAST_RELAY_LEASE_TTL_SECS=60)
                              >  TOML 文件 (lease_ttl_secs = 60)  >  默认值
```

配置文件由 `--config <file>` 或 `FAST_RELAY_CONFIG` 指定。未知键是错误。合并后的结果在
开始监听之前整体校验：取值范围、某个角色无法满足的组合、共享数据库却没有显式签名密钥、
拼错的数据库 scheme。密码不会出现在报错或日志里。

```sh
fast-relay config example > relay.toml     # 全部配置项、默认值与注释
fast-relay config validate --config relay.toml --role cell --director-url https://directors.internal
```

[`config.example.toml`](./config.example.toml) 就是这份示例，签入仓库并由测试保证与生成结果
一致。它覆盖角色与地址、Cell 容量与配额、存储及连接池、TLS、token 有效期与密钥跟随、
限流与可信代理、吊销扇出、drain 默认值、就绪探测以及 splice 背压。

部署在代理之后时，把代理列入 `trusted_proxies`。`X-Forwarded-For` 从右往左读：跳过每个
可信代理的条目，第一个不属于你的地址就是客户端。客户端写在左侧的内容永远不会被读取。

## CLI 参考

| 命令 | 用途 |
|---|---|
| `serve [--config FILE] [--<配置项> VALUE]...` | 运行 combined 节点、Director 或 Cell。 |
| `config example` / `config validate` | 打印示例文件 / 不启动而校验配置。 |
| `status` | Cell、路由、seat、lease、准入选择器。 |
| `revoke --endpoint ID` \| `--lease ID` | 结束 splice 与 lease。 |
| `cell drain ID [--grace-ms N]` / `cell undrain ID` | drain 一个 Cell 或让它恢复工作。 |
| `token issue --scope client\|host-base\|admin [--endpoint ID] [--ttl-secs N]` | 用 Director 的密钥签发 token，打印到 stdout。 |
| `token revoke --token T` \| `--jti J --expires-at-unix-secs S` | 吊销一个 Host 凭证。 |
| `keygen signing-key --out FILE` / `keygen host-identity --out FILE` | 生成密钥材料；从不覆盖已有文件。 |
| `expose --endpoint ID --token T --target ADDR [--cell URL]` | Host 端。`--cell` 优先于 `FAST_RELAY_DIRECTOR`；`--cell` 与 `--director-url` 同时给出是错误。 |
| `dial --endpoint ID --token T --listen ADDR [--host-pubkey HEX] [--mux]` | Dialer 端。 |
| `generate-ts --out DIR` | 协议类型的 TypeScript 绑定。 |

全局参数：`--director-url`（或 `FAST_RELAY_DIRECTOR`）、`--admin-token`、`--admin-secret`、
`--ca-cert`、`--log-format text|json`。`FAST_RELAY_LOG` 设置日志过滤器（例如
`info,relay_core=debug`）。

## 测试与质量门禁

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
# 或：just check-everything && just test

# 需要真实 PostgreSQL 的测试默认被 ignore，绝不会悄悄通过：
FAST_RELAY_TEST_POSTGRES_URL=postgres://user:pass@127.0.0.1:5432/postgres \
  cargo test -p relay-store -p relay-core -- --ignored

npm --prefix console-web ci && npm --prefix console-web run build && npm --prefix console-web test
```

CI 运行以上全部内容，PostgreSQL 测试跑在 PostgreSQL 16 service container 上。
每个这类测试都会创建自己的数据库。

测试覆盖（部分）：盲中继不变量（录制代理证明 Cell 从不转发明文）、Control 握手与密钥证明、
splice 以任何方式结束都恰好归还一次槽位、票据过期与带内续期、Cell 静默失联、Cell 拒绝一次
票据、存在挂起 Cell 与推送丢失时的吊销、drain 与 undrain、epoch 隔离、配额与限流、
存在静默连接时的 TLS、对端停止读取时的背压，以及两个 Director 共用一个 PostgreSQL。

## 协议与 API

| 端点 | 调用方 | 凭证 |
|---|---|---|
| `POST /v1/resolve` | Dialer → Director | `client_connect` token |
| `POST /v1/assign` | Host → Director | `host_base` token |
| `GET /v1/control?endpoint=`（WebSocket） | Host → Cell | `host_base` 或 `host_assigned` token，随后是密钥证明 |
| `GET /v1/splice?splice_id=`（WebSocket） | Dialer → Cell | `dialer_lease` token |
| `GET /v1/splice/host?splice_id=`（WebSocket） | Host → Cell | 一次性加入票据（请求头） |
| `GET /v1/admin/status`、`POST /v1/admin/revoke`、`POST /v1/admin/tokens/revoke` | 运维 → Director | `admin` token 或管理密钥 |
| `POST /v1/admin/cells/{id}/drain`、`/undrain`、`GET .../metrics` | 运维 → Director | 同上 |
| `GET`/`POST /v1/admin/admission`、`POST /v1/admin/admission/cells` | 运维 → Director | 同上 |
| `POST /v1/cells/heartbeat`、`/v1/internal/*` | Cell ↔ Director | 内部密钥 |
| `GET /v1/jwks.json`、`/healthz`、`/readyz`、`/metrics` | 任何人 | 无 |

WebSocket 关闭码：`4001` 已吊销、`4002` 正在 drain、`4003` 配额、`4009` 被顶替、`4400` 协议错误、
`4401` 未授权、`4403` 禁止、`4404` endpoint 离线、`4408` 超时、`4409` epoch 过期、
`4429` 超限或链路卡死。带 `Retry-After` 的 `503` 永远表示“稍后再来”，绝不表示“凭证有问题”。

## 安全边界

- 中继负责认证与授权；对固定了 Host 公钥的 Dialer，它无法在不被发现的情况下读取或篡改
  splice 数据。
- 不固定 Host 公钥的 Dialer 等于信任中继不会冒充 Host。
- 持有签名密钥的人可以签发任何 token。只把它放在 Director 上；Cell 不需要密钥，也不需要
  访问数据库。
- 内部密钥用于 Director 与 Cell 之间互相认证。持有它的人可以注册 Cell。
- `--ui-dir` 按原样提供一个目录，包括其中符号链接指向的内容。请把它指向你自己控制的构建产物。
- 指标只使用固定的标签集合；对端发送的任何内容都不会成为标签。

## 许可证

MIT，见 [LICENSE](./LICENSE)。
