[English](./architecture.md) | 简体中文

# fast-relay 架构

本文档描述 V1 MVP 设计：组件、线协议流程、数据模型、状态机与安全边界。代码是唯一
事实来源；文件引用均指向具体实现。

## 1. 角色与拓扑

`fast-relay` 有两个逻辑角色：

- **Director**（控制面）：HA 部署下是位于单一负载均衡 URL 之后的无状态 active-active
  服务；使用共享 ES256 密钥签发能力/lease 令牌，通过心跳跟踪 Cell，计算粘性的
  endpoint -> Cell 路由，动态分配 Host（`POST /v1/assign`），暴露管理 API（`status`、
  `revoke`、`drain`、`undrain`）与 JWKS，并向 Cell 推送 revoke/drain/undrain 通知。
  所有权威状态都保存在存储中。
- **Cell**（数据面）：终止 host Control WebSocket，接收 dialer WebSocket splice，
  向 Director 校验 lease，执行配额，并在 dialer 与 host 之间盲转发加密帧。它还实时
  应用 revoke/drain 取消信号。

单个进程可以同时运行两个角色（`--role combined`），也可以分开部署（`--role director`、
`--role cell`）。分离模式下，Cell 使用共享 `internal_secret` 向 Director 认证，并使用
Director 的 JWKS 校验能力令牌。`--data-dir` 中的 SQLite 仅用于单机/开发；多 Director
高可用通过 `--database-url` / `FAST_RELAY_DATABASE_URL`（`postgres://` /
`postgresql://`）共享 PostgreSQL。

### combined 模式

```mermaid
flowchart LR
    subgraph Host network (zero inbound)
        Host[HostAgent] -->|出站 TCP 目标| Target[(本地 TCP 服务)]
    end
    Client[Clients / ClientDialer] -->|HTTP resolve| Director
    Client -->|WS splice + E2EE 记录| Cell
    Host -->|出站 WS Control| Cell
    subgraph fast-relay combined process
        Director[Director API<br/>jwks, resolve, admin]
        Cell[Cell<br/>control, splice relay, quota]
        Store[(SQLite<br/>cells, routes, leases, revocations)]
        Director <--> Store
        Director -->|内部 HTTP 推送<br/>revoke / drain| Cell
        Cell -->|内部 lease 校验| Director
    end
```

### 分离模式

```mermaid
flowchart LR
    Host[HostAgent] -->|WS Control + host splice| C1[Cell 1]
    Host -.->|同时注册在| C2[Cell 2]
    Client[ClientDialer] -->|POST /v1/resolve| D[Director]
    Client -->|WS splice| C2
    D -->|内部 HTTP revoke/drain| C1
    D -->|内部 HTTP revoke/drain| C2
    C1 -->|HTTP 心跳| D
    C2 -->|HTTP 心跳| D
    C1 -->|POST /v1/internal/leases/verify| D
    C2 -->|POST /v1/internal/leases/verify| D
    D --- Store[(SQLite)]
```
### Active-active 高可用拓扑（无状态 Director + PostgreSQL）

```mermaid
flowchart LR
    Host[HostAgent HA] -->|POST /v1/assign| LB[负载均衡 URL]
    Host -->|WS Control 分配到的 Cell| C1[Cell 1]
    Host -.->|自动迁移| C2[Cell 2]
    Client[ClientDialer] -->|resolve / admin / JWKS| LB
    Client -->|WS splice| C1
    Client -.->|新 resolve| C2
    LB --> D1[Director 1<br/>无状态]
    LB --> D2[Director 2<br/>无状态]
    D1 <--> PG[(PostgreSQL<br/>权威存储)]
    D2 <--> PG
    C1 -->|心跳 / JWKS / lease 校验| LB
    C2 -->|心跳 / JWKS / lease 校验| LB
```

不存在 leader 选举或 Director 间同步。Cell、Host 和客户端只配置单一负载均衡 Director
URL；任意健康 Director 都能处理任意请求，因为 Cell、心跳健康/负载、endpoint、路由、
单调递增的 `route_epochs`、lease 与吊销记录全部保存在 PostgreSQL。所有 Director 使用
同一个共享签名密钥（`--signing-key-path` / `FAST_RELAY_SIGNING_KEY_PATH` 或
`FAST_RELAY_SIGNING_KEY_PEM`），因此无论哪个 Director 响应，`/v1/jwks.json` 都完全
一致。密钥分两步轮换：在所有 Director 部署新 active 密钥，同时通过可重复的
`--verify-key-path` / `FAST_RELAY_VERIFY_KEYS_PEM` 保留旧密钥在验证集合中；待 Cell
刷新 JWKS 且旧密钥签发的令牌/lease 全部过期后，再移除旧验证密钥。PostgreSQL/HA
角色必须显式提供共享签名密钥，缺少时在连接存储前拒绝启动。

HA 关键行为：

- **PostgreSQL store**：二进制/TOML/CLI 对 `postgres://`/`postgresql://` 选择
  `PostgresStore`，否则选择 `SqliteStore`（`sqlite://` 或 `--data-dir` 本地文件）。
  PostgreSQL 迁移嵌入自 `crates/relay-store/migrations_postgres/`，启动时在
  `pg_advisory_lock` 下执行，从而串行化并发的 Director 启动迁移。连接池大小与获取
  超时可通过 `--database-max-connections` / `database_max_connections`（默认 32，
  范围 4..=256）与 `--database-acquire-timeout-ms` / `database_acquire_timeout_ms`
  （默认 10000 ms）配置，并有对应环境变量。命中的粘性 resolve/assign 读取走无锁只读
  `routes JOIN cells` 快路径；缺失或过期路由才进入确定性加锁顺序事务（Cell 行、
  endpoint advisory lock、route 行，使用 `FOR UPDATE`/`FOR UPDATE SKIP LOCKED`）。
  lease 创建使用单条条件 `INSERT ... SELECT FROM routes JOIN cells` 校验
  route/cell/epoch 与 healthy/ready/非 draining；`rows_affected == 0` 返回
  `StaleRoute`，Director resolve/assign 重试一次后返回 `409 epoch_stale`。候选选择
  排除已满 Cell，并按 `active_splices / capacity`、再按 `active_splices` 与 `cell_id`
  排序。
- **Host 动态分配**：`POST /v1/assign`（host 认证）选择健康、ready、非 draining 且
  未满的负载比（`active_splices / capacity`）最低 Cell，事务性写入粘性路由，在 Cell
  变化时递增 `route_epoch`，返回 `{cell_id, cell_ws_url, route_epoch,
  expires_at_unix_ms, token}`，其中 token 是绑定 `cell_id`、`endpoint_id` 与
  `route_epoch` 的短期 `host_control` 票据。以 `--director-url`（或全局
  `--director`）启动的 `HostAgent` 在启动/重连时调用 `/v1/assign`，并在所在 Cell
  drain 或故障时自动迁移；`expose --cell <ws-url>` 保留旧的直连 Cell 兼容模式。
- **Epoch 隔离**：`host_control` assignment 票据、`lease_splice` 令牌与
  `POST /v1/internal/leases/verify` 都携带 `route_epoch`。Director 校验要求它与当前
  路由 epoch 及 lease epoch 完全相等；落后或超前的 epoch 返回 HTTP `409` 与
  `error: "epoch_stale"`，并递增
  `fast_relay_epoch_fencing_rejections_total{role=...}`。Cell 在接受分配与 lease 前
  也会校验 epoch。
- **先持久化控制面**：drain/undrain/revoke 先持久化到 PostgreSQL 权威状态，再带重试
  推送 Cell。心跳上报 `cell_incarnation`、`ready`、负载与 `active_lease_ids`，ack 返回
  持久化 `draining` 与绝对 `drain_deadline_ms` 供 Cell 幂等同步（管理员状态与 drain
  响应暴露活跃 splice/lease 增强统计），因此推送失败或 Director 故障都不会丢失
  drain/revoke 状态。Drain 计时器带
  generation/取消状态，使 undrain 能取消待执行计时器，重复 drain 只触发最新 deadline；
  持久化 deadline 在 Cell 重启后自愈。
- **就绪探针**：`GET /readyz` 在 Director/Combined 的 `store.ping()` 失败时返回
  `503 dependency_unavailable`；Cell draining 时返回 `503 cell_draining`，JWKS 缓存
  不可用时返回 `503 jwks_unavailable`。`store.ping()` 位于短 TTL 共享缓存（约
  500 ms）与 singleflight 之后，正/负结果均共享，且探针失败日志已节流，因此 LB 或
  恶意探针风暴不会放大数据库连接池消耗。
- **限流豁免与可信代理**：`/healthz`、`/readyz`、`/metrics`、`/v1/cells/heartbeat`、
  `/v1/internal/*`、`/v1/jwks.json`、`/ui`、`/ui/*` 与 `/` 豁免全局/按 IP 限流。按 IP
  桶使用真实 TCP 对端，并忽略非可信对端的 `X-Forwarded-For`；配置可信
  `--trusted-proxy`/`trusted_proxies` 跳点后，XFF 从右向左跳过可信跳点，取第一个有效
  非可信地址（畸形 XFF 回退到对端地址）。

## 2. Crate 映射

| Crate | 关键模块 | 说明 |
| --- | --- | --- |
| `relay-proto` | `protocol.rs`、`claims.rs`、`e2ee.rs`、`mux.rs`、`ids.rs`、`hex.rs`、`ts_export.rs` | 纯数据类型、校验、常量、握手模式与二进制 mux 帧编解码；使用 `ts-rs` v11 导出带生成文件头与 `index.ts` 的 TypeScript 类型；不依赖异步运行时或存储。 |
| `relay-store` | `lib.rs`（`RelayStore` trait）、`sqlite.rs`、`postgres.rs`、`models.rs`、`migrations/`、`migrations_postgres/` | 使用 boxed future 的 object-safe 异步 trait；`SqliteStore` 与 `PostgresStore` 均通过 `sqlx` 实现并使用嵌入的版本化迁移（`sqlx::migrate!`，含 drain deadline/活跃 lease 迁移）。PostgreSQL 增加 advisory lock 迁移、可配置连接池/获取超时、无锁粘性路由快路径、返回 `StaleRoute` 的条件 lease `INSERT ... SELECT`、行锁、`FOR UPDATE SKIP LOCKED` 与 try-lock reaper；包含 `get_route`、`assign_route`、`ping` 与单调 `route_epochs`。 |
| `relay-core` | `config.rs`、`auth.rs`、`director.rs`、`cell.rs`、`server.rs`、`metrics.rs`、`rate_limit.rs`、`tls.rs`、`error.rs`、`ui.rs` | `start_combined`/`start_director`/`start_cell` 返回 `RunningServer`，包含绑定地址、状态句柄、流量快照以及基于取消令牌/任务追踪的优雅关闭；限流及豁免/可信代理 XFF、HTTP 限制与追踪分类、指标、原生 TLS、内嵌 Director 控制台路由（`ui.rs`）、`/v1/assign`、带缓存/singleflight 的 `/readyz`、带持久化 deadline 与可取消 Cell 计时器的先持久化后推送 drain/undrain、多密钥 JWKS 预热/轮换/stale-if-error 缓存、epoch 隔离与管理员跨 Cell 指标代理均在此实现。 |
| `relay-sdk` | `e2ee.rs`、`transport.rs`、`mux.rs`、`mux_tunnel.rs`、`host.rs`、`client.rs` | Host 代理（含 HA `/v1/assign` 分配/迁移与直连 `cell_ws_url` 兼容）、客户端拨号器、mux 会话/流/隧道、Noise XX（`snow`）E2EE 会话/记录层与持久 host 身份/公钥固定、`backon` 重连/重试、WebSocket TLS/自定义 CA 配置。不依赖 `relay-core`。 |
| `relay-cli` | `src/main.rs` | `clap` CLI、TOML 配置加载、管理 HTTP 辅助函数、HA `--director-url`/密钥/数据库连接池/可信代理/drain deadline/JWKS 参数、`cell undrain`、`expose`/`dial` 进程以及 `generate-ts` TypeScript 导出。 |

依赖方向：`relay-proto` <- `relay-store` <- `relay-core` <- `relay-cli`；
`relay-sdk` 仅依赖 `relay-proto`，`relay-core` 在测试中使用 `relay-sdk`
（dev-dependency），从而保持核心服务端与 SDK 客户端解耦。

## 3. 能力与权限模型

令牌是由 Director authority 签名的 ES256 JWT（`iss = "fast-relay"`）。claims 包含
`sub`、`iat`、`exp`（秒）、`jti`、`scope`、可选的 `endpoint`、可选的 `cell_id`，以及
可选的 `route_epoch`（存在于 `host_control` assignment 票据与 `lease_splice` 令牌）。

| Scope | 签发对象 | 接受方 | 约束 |
| --- | --- | --- | --- |
| `client_connect` | 客户端 / dialer | `POST /v1/resolve` | 必须绑定所请求的 endpoint。 |
| `host_control` | Host 代理 / Director `/v1/assign` 票据 | Control WS、`/v1/assign`、`/v1/splice/host` | 必须绑定 Control/splice 对应的 endpoint。HA assignment 票据为短期，并额外绑定 `cell_id` + `route_epoch`；兼容旧直连 host 令牌。 |
| `lease_splice` | 仅由 Director `/v1/resolve` 签发 | Cell `/v1/splice` | 短期 TTL（默认 30 秒），`jti = lease_id`，绑定 endpoint、cell 与路由 epoch。不被 resolve/control/admin 接受。 |
| `admin` | 运维人员 | `/v1/admin/status`、`/v1/admin/revoke`、`/v1/admin/cells/{id}/drain`、`/v1/admin/cells/{id}/undrain` | 配置后也可使用 `x-fast-relay-admin-secret` 请求头。 |

每个令牌都会校验算法（ES256）、issuer、过期时间与签名。combined 模式下的 Cell 使用
进程内 authority 本地校验；独立 Cell 从 Director 拉取并缓存 `/v1/jwks.json`
（`JwksVerifier`）。校验器缓存完整的多密钥 map（`HashMap<kid, DecodingKey>`），并在
`fetch_lock` 下以 singleflight 刷新；Cell 心跳无论当前是否 ready 都会调用
`warm_up()`，刷新阈值为 `min(jwks_refresh_interval_ms, jwks_max_stale_ms / 2)`。成功
的 JWKS 刷新若缺少请求的 `kid` 会立即 fail closed（未知 `kid` 刷新风暴受
`jwks_fetch_retry_after_ms` 节流）；空或非法 JWKS 负载按刷新失败处理，绝不视为成功
的空密钥集。仅抓取失败（网络/5xx/非法负载）才允许在有界 `jwks_max_stale_ms` 窗口
（默认 30 分钟）内回退到缓存公钥，并受 `jwks_fetch_retry_after_ms` 冷却（默认 30
秒）约束。超过 `max_stale` 后校验器进入 not-ready 并拒绝令牌直到刷新恢复。刷新失败
每个 `jwks_fetch_retry_after_ms` 窗口最多记录一条 WARN（其余为 DEBUG），并递增
`fast_relay_jwks_refresh_failures`（stale 回退也计数）。密钥分两步轮换：部署新
active 密钥时通过 `--verify-key-path` / `FAST_RELAY_VERIFY_KEYS_PEM` 保留旧 active
密钥，待 Cell 刷新且旧令牌/lease 过期后再移除旧验证密钥。scope 错误返回 `403`，
过期/签名无效返回 `401`，endpoint/cell 不匹配返回 `403`；过期或错误
assignment/lease epoch 按 epoch 校验语义返回 `409 epoch_stale`。

Lease 持久化在 `leases` 表（`lease_id`、endpoint、cell、subject、路由 epoch、签发/
过期时间戳、可选吊销时间戳）。Cell 创建 splice 前会向 Director 调用
`POST /v1/internal/leases/verify`，拒绝已吊销、已过期、endpoint 不匹配、cell 不匹配或
epoch 不匹配的 lease。verify 请求携带 `route_epoch`；Director 要求它同时等于 lease
epoch 与当前路由 epoch，落后/超前返回 HTTP `409` `{"error":"epoch_stale"}`，并记录
`fast_relay_epoch_fencing_rejections_total{role=...}`。这样即使 Cell 或 Director 重启，
吊销与路由隔离仍然持久有效；同步推送负责实时踢出在途 splice。

## 4. 控制面流程

### 4.1 Host 注册（Control WebSocket）

```mermaid
sequenceDiagram
    participant H as HostAgent
    participant C as Cell
    H->>C: GET /v1/control?endpoint=echo@dev (Bearer host_control token)
    C->>C: 校验令牌、scope、endpoint；draining 时拒绝
    H->>C: Text JSON ControlMessage::Hello{protocol_version, endpoint_id}
    C->>C: 注册 endpoint（新连接取代旧连接）
    C-->>H: Text JSON ControlMessage::HelloAck{cell_id, endpoint_id, heartbeat_interval_ms}
    loop 保活
        H->>C: WebSocket Ping / Pong
        C->>C: 空闲超时关闭静默 Control 会话（1000 control_idle_timeout）
    end
    C-->>H: Text JSON ControlMessage::OpenSplice{splice_id, endpoint_id, lease_id, expires_at_unix_ms}
    C-->>H: Text JSON ControlMessage::Revoke{...} (管理端 revoke 时)
```

Cell 强制执行 `control_idle_timeout_ms`（默认 75 秒）：每隔一半时间发送 Ping，若静默
Control WebSocket 无响应则以关闭码 `1000`、原因 `control_idle_timeout` 关闭。关闭会
注销 endpoint、同步路由，并以 `HostGone`（`4404`）取消匹配的活跃 splice。Control
帧使用 `MAX_CONTROL_FRAME_BYTES`（64 KiB）作为 WebSocket 消息/帧上限。`HostAgent`
会发送保活 Ping，并在意外断开后使用 `backon` 指数退避与抖动（默认 100 ms 到 2 秒）
自动重连，重新执行 `Hello`/`HelloAck` 注册后再服务新 splice；取消或永久性认证失败
（HTTP `401`/`403`、关闭码 `4401`/`4403`）不会继续重连。

在 combined 模式下，endpoint 注册会通过 `sync_routes_if_shared` 立即同步路由；一个
`tokio::sync::Mutex`（`CellState::route_sync`）将 endpoint 快照与路由同步串行化，
确保陈旧心跳永远不会移除刚注册的路由。在分离模式下，Cell 在周期性 HTTP 心跳中上报
当前 endpoint 列表，Director 的 `upsert_cell_heartbeat` 在事务中更新 `cell_endpoints`
与路由。

### 4.2 心跳与不健康 Cell

- combined 模式：进程内循环调用 `store.upsert_cell_heartbeat`，上报本地 Cell 的
  endpoint、活跃 splice 数量、`cell_incarnation`、`ready`、draining 标志与
  `active_lease_ids`。
- 分离模式：每个 Cell 携带内部密钥调用 `POST /v1/cells/heartbeat`，上报
  `cell_incarnation`、endpoint 列表、活跃 splice、容量、`ready` 状态与
  `active_lease_ids`；Director 保存健康/负载/活跃 lease ids 并返回携持久化权威
  `draining` 与 `drain_deadline_ms` 的 `HeartbeatResponse`，因此 drain/undrain/
  deadline 状态在推送失败或任意 Director 故障后仍然一致。Cell incarnation 变化会重置
  陈旧健康状态；路由同步使用心跳中真实的 `healthy_after` 新鲜度截止时间，避免旧 Cell
  覆盖更新的路由。
- Director 的 reaper 循环会定期调用 `reap_unhealthy_cells`；当
  `last_heartbeat_ms < now - cell_timeout_ms` 时，Cell 被标记为不健康并移除其路由。
  `resolve` 也会检查 `last_heartbeat_ms >= now - timeout`。PostgreSQL 上后台 reaper
  与 lease 清理使用 `pg_try_advisory_xact_lock` 自我保护，同一时刻只有一个 Director
  执行清理且不阻塞请求路径。
- 路由是粘性的：只要现有主 Cell 健康、ready 且未 draining，`sync_cell_routes` 就保持
  该主 Cell；当主 Cell 不再合格时切换。路由 epoch 来自单调的 `route_epochs` 表，每次
  切换 Cell 都会递增，即使之后 route 行被删除也不会复用。命中的现有合格路由通过无锁
  只读 `routes JOIN cells` 快路径返回，不开启事务或行锁；只有缺失/过期路由才进入加锁
  回退路径。回退选择排除已满 Cell，并在声明了该 endpoint 的健康、ready、非 draining
  Cell 中按 `active_splices / capacity` 升序、再按 `active_splices` 与 `cell_id`
  排序；`assign_route` 对动态 Host 分配应用同样的资格条件与排序。lease 插入条件校验
  当前 route/cell/epoch 与 Cell 状态；`StaleRoute` 触发一次重试，仍失败返回
  `409 epoch_stale`。

### 4.3 Resolve 与 lease 签发

```mermaid
sequenceDiagram
    participant D as ClientDialer
    participant Dir as Director
    participant C as Cell
    participant H as HostAgent
    D->>Dir: POST /v1/resolve {endpoint_id} (Bearer client_connect)
    Dir->>Dir: 校验令牌/scope/endpoint；选择路由/Cell；读取 route_epoch；插入 lease
    Dir-->>D: ResolveResponse{cell_id, cell_url, lease_id, lease_token, expires_at, epoch}
    D->>C: WS /v1/splice?splice_id=<client-chosen> (Bearer lease_token)
    C->>Dir: POST /v1/internal/leases/verify {lease_id, endpoint_id, cell_id, route_epoch}
    Dir-->>C: {valid: true} 或 409 epoch_stale
    C->>C: 校验 epoch、draining、endpoint 在线、配额与容量；创建 pending splice
    C-->>H: Control OpenSplice{splice_id, endpoint_id, lease_id, expires_at}
    H->>C: WS /v1/splice/host?splice_id=...&endpoint=... (Bearer host_control)
    C->>C: 加入 pending splice -> active；代理帧
```

拨号方选择 `splice_id`（`splice_<random>`）并作为查询参数传递，从而双方都能将 E2EE
握手绑定到同一个 splice，而无需 Cell 向加密流中注入任何内容。如果自定义客户端省略了
`splice_id`，Cell 会生成一个；SDK 始终会携带它。重复的活跃 splice id 会以
`409 splice_exists` 拒绝。

当当前没有任何健康且非 draining 的 Cell 声明该 endpoint 时，`/v1/resolve` 返回
`404 endpoint_offline`。返回的 lease 令牌与 `ResolveResponse` 携带当前
`route_epoch`；Cell 在接受时校验，Director verify 对与 lease epoch 或当前路由 epoch
不同的请求返回 `409 epoch_stale`，并递增
`fast_relay_epoch_fencing_rejections_total{role=...}`。配额/容量限制在 Cell 创建 splice 时执行：每 endpoint 的
`max_splices_per_endpoint` 与 Cell 级 `capacity` 都会在向 host 发出任何 `OpenSplice`
之前返回 `429`（`quota_exceeded` / `capacity_exceeded`）。Pending 状态的 splice 也计入
这两项配额。

### 4.4 Host 动态分配与 HA 故障迁移

```mermaid
sequenceDiagram
    participant H as HostAgent（HA 模式）
    participant Dir as Director（任意实例）
    participant PG as PostgreSQL
    participant C1 as Cell 1
    participant C2 as Cell 2
    H->>Dir: POST /v1/assign {endpoint_id} (Bearer host_control token)
    Dir->>PG: 事务：选择健康/ready/非 draining/最低负载 Cell，upsert 路由，Cell 变化时递增 route_epoch，插入票据 lease
    Dir-->>H: AssignResponse{cell_id, cell_ws_url, route_epoch, expires_at_unix_ms, token}
    H->>C1: WS /v1/control（绑定 cell_id + route_epoch 的 assignment 票据）
    C1->>Dir: 向 Director 校验 assignment epoch/票据
    C1-->>H: HelloAck
    Note over C1: drain 或故障 -> Control 关闭 / 路由变为不合格
    H->>Dir: POST /v1/assign {endpoint_id}
    Dir->>PG: 路由迁移到 Cell 2；route_epoch 递增到 N+1
    Dir-->>H: AssignResponse{cell_id: cell-2, route_epoch: N+1, token}
    H->>C2: WS /v1/control（epoch N+1）
    Note over C1: 携带旧 epoch N 的 splice/lease 到达 Cell 1
    C1->>Dir: POST /v1/internal/leases/verify {route_epoch: N}
    Dir-->>C1: 409 {"error":"epoch_stale"}
```

- `POST /v1/assign` 使用 host 认证（绑定该 endpoint 的 `host_control` 令牌），对
  Director 来说完全无状态：事务只读写 PostgreSQL。它排除不健康、未 ready、draining
  与容量已满的 Cell，并选择负载比（`active_splices / capacity`，相同时确定性打破）
  最低者。返回的 `HostControl` 票据是短期 JWT，携带 `cell_id`、`endpoint_id` 与
  `route_epoch`。
- HA 模式的 `HostAgent`（`director_url`，包括 CLI `expose --director-url` 或全局
  `--director`）在启动与每次重连时调用 `/v1/assign`。当分配的 Cell drain（Control
  以 `4002` 关闭）或故障时，生命周期请求新的分配并连接到新 Cell；原始 host 令牌
  始终作为基础凭据。`HostHandle::current_cell_id()` 反映当前分配的 Cell，而
  `cell_id()` 保留启动注册身份。直连 `cell_ws_url` 模式仍受支持，并以退避方式重连
  同一个 Cell。
- 严格隔离：Cell 在接受 assignment 与校验 lease 时都会校验 `route_epoch`。当路由
  以 epoch 2 迁移到 Cell-2 后，旧 epoch 1 lease 发往 Cell-1 会在 Director verify 收到
  `409 epoch_stale`，Cell 记录隔离拒绝指标；epoch 2 的新 lease 在 Cell-2 成功。Cell
  心跳还上报 `cell_incarnation`、`ready` 与负载，避免重启后的 Cell 继承陈旧的
  draining/健康状态。
- 由于 Director 不保存本地控制状态，LB 可以把任意请求路由到任意存活 Director；杀死
  一个 Director 只会中断在途连接（由 LB/客户端重试），心跳、`/v1/assign`、
  `resolve`、`revoke` 与 `drain` 会在存活实例上使用同一 PostgreSQL 行与签名密钥继续
  工作。

## 5. 数据面与 E2EE

### 5.1 Splice 生命周期

Cell 上的状态：

1. **Pending（待加入）**：通过 lease 校验、配额检查并已向 host Control 通道下发
   `OpenSplice` 后，被插入 `pending` 与 `active` 映射。
2. **Active（活跃）**：host 加入 `/v1/splice/host`；Cell 将两条 WebSocket 配对并启动
   两个转发方向。Cell 将每个转发的二进制帧记录到 `TrafficObserver`，并递增字节/
   splice 指标。
3. **Closed（已关闭）**：任一侧关闭、转发出错、host 加入超时（`4408 host_timeout`）、
   host 始终未加入/endpoint 离线（`4404`），或应用了取消信号。

取消信号使用每个 splice 的 `Arc<SpliceSignal>`（包装来自 `tokio-util` 的
`CancellationToken` 以及选定的 `SpliceCancel` 原因）；活跃转发任务注册在 `TaskTracker`
中：

| 取消类型 | 触发条件 | 发送给双方的关闭码 |
| --- | --- | --- |
| `Revoked` | 管理端 revoke 经 `/v1/internal/revoke` 推送到 Cell，或由 `cancel_matching` 匹配 | `4001` |
| `Drained` | Cell 上 drain deadline 到期，或心跳响应中的 draining 按需取消 splice | `4002` |
| `HostGone` | host Control 连接注销 endpoint | `4404` |

两个转发方向都会同时监听取消令牌、对端停止令牌与入站帧。退出时，每个方向都会发送
携带选定关闭码的 WebSocket Close 帧并关闭其 sink；另一半通过 `stop.cancel()` 收到
信号，从而让双向连接都能及时终止。清理阶段会从 `active` 与 `pending` 中移除该 splice，
释放配额。

只有二进制帧会被转发。splice WebSocket 上的文本帧属于协议错误（`4400`）。Cell 从不
解析或解密 splice 二进制帧。

### 5.2 E2EE 握手与记录层

实现位于 `crates/relay-proto/src/e2ee.rs`、`crates/relay-sdk/src/e2ee.rs` 与
`transport.rs`，使用 `snow` Noise XX（`Noise_XX_25519_ChaChaPoly_SHA256`）。

1. 双方基于 splice 元数据构造相同的 Noise prologue：
   `handshake_prologue(splice_id, mode)` 为
   `"fast-relay-noise-xx-v" || version(1 字节) || mode_tag(1 字节) ||
   u16_be(len(splice_id)) || splice_id`，其中 `raw` 的 `mode_tag` 为 `0x00`，
   `mux_v1` 为 `0x01`；每条握手消息还认证相同的元数据负载
   （`"fast-relay-handshake-v" || version || mode_tag || len+splice_id`）。
2. dialer 使用临时 X25519 密钥对启动 Noise XX initiator，并在二进制 WS 帧
   `HandshakeFrame::ClientHello{version: 1, splice_id, public_key: hex(noise_msg1), mode}`
   中发送消息 1。host 校验帧版本、`splice_id` 与 `mode`，使用持久化的 host 静态身份
   （`HostIdentity`；CLI 默认 `<data_dir>/host-identity.key`，Unix 上仅属主可读，可用
   `--identity-key` 覆盖）运行 Noise XX responder，并以 `HandshakeFrame::ServerHello`
   回复消息 2。dialer 校验 `ServerHello`，提取 Noise XX 学到的 host 静态公钥，检查
   `HostIdentityPin`（`Pinned([u8; 32])` 或 `Unpinned`；`Pinned` 不匹配返回
   `SdkError::HostKeyMismatch`），再发送 `HandshakeFrame::ClientFinish` 消息 3。host
   校验 `ClientFinish`，双方进入 `snow::TransportState`。
3. `HandshakeFrame` JSON 在传输记录开始前通过二进制 WebSocket 帧传输。缺少 `mode`
   字段时按旧版 `raw` 解码；`mode` 或 `splice_id` 不匹配会直接失败而不会静默降级。
   版本、模式与 splice id 同时出现在 prologue 与经过认证的 Noise 负载中，中继 Cell
   无法替换。
4. `RecordSender::seal`/`RecordReceiver::open` 包装共享的 `snow::TransportState`
   （由互斥锁保护），并保证每个 splice 二进制帧对应一条 Noise 消息。
   `SecureStream::send` 将明文切分为不超过 `MAX_PLAINTEXT_CHUNK_BYTES`（32 KiB）的
   分块，每块发送一条记录；`recv` 持续返回解密后的分块，直到正常关闭（`Ok(None)`）
   或异常关闭（`Err(Closed{code, reason})`）。splice 帧上限为
   `MAX_SPLICE_FRAME_BYTES`（32768 + 16 字节）。`SecureStream::mode()` 向 SDK 暴露
   协商得到的帧模式。
5. `HostIdentity` 在 drop 时清零静态私钥（`zeroize`）；`RecordSender`、
   `RecordReceiver` 与 `E2eeSession` 不实现 `Clone`。会话拆分为独立的发送/接收两半，
   使 host 桥接和 CLI dial 桥接都能并发运行两个任务。Cell 只看到不透明握手元数据与
   密文记录，从不持有 Noise 密钥或明文。

### 5.3 Host 与 dialer 桥接

- `HostAgent::start` 连接 `/v1/control`，发送 `Hello`，等待 `HelloAck`（使调用方
  知道 endpoint 已注册），随后在任务追踪的 Control 生命周期中发送 ping 并处理
  `OpenSplice` 消息。Control 连接意外断开时，生命周期使用 `backon`
  `ExponentialBuilder` 指数退避与抖动（`HostConfig` 重连间隔，默认 100 ms 到 2 秒）
  重试 `Hello`/`HelloAck` 重新注册，除非 agent 正在关闭或遇到永久性认证失败
  （HTTP 401/403、关闭码 4401/4403）。对每个 `OpenSplice`，它启动一个受追踪任务：
  连接 `/v1/splice/host`，使用 host 身份执行服务端 Noise XX 握手，然后按协商模式
  分发：
  - `raw`：连接本地 TCP 目标并运行 `bridge_secure_tcp`。
  - `mux_v1`：创建 host 侧 `MuxSession`（`max_concurrent_streams` 默认 128），
    持续 accept 客户端打开的每条逻辑流，为每条流独立连接本地 TCP 目标并运行
    `bridge_mux_stream_tcp`。一条物理 Cell splice 承载全部逻辑流。
- `HostHandle::shutdown` 先取消 Control 生命周期并有时限地等待 Control socket 关闭，
  使 Cell 能注销 endpoint 并以 `4404` 取消活跃 splice；随后取消 splice 任务、关闭
  `TaskTracker`，并最多等待 5 秒完成清理。
- `ClientDialer` 先 POST `/v1/resolve`，再携带 lease 令牌连接
  `/v1/splice?splice_id=...`，执行客户端 Noise XX 握手（如配置则校验 host 公钥固定），
  并返回 `SecureStream`。`ClientDialer::connect`/`connect_resolved` 保持旧版 `raw`
  行为；`connect_mux`、`connect_mux_with_config` 与 `connect_mux_resolved` 协商
  `mux_v1` 并返回 `MuxSession`。HTTPS resolve 与 WSS splice 均通过 rustls 支持可选的
  自定义根 CA（`ca_cert_pem` / CLI `--ca-cert`）。
- `bridge_secure_tcp` 将流与 TCP socket 都拆分为各自拥有的两半，并发运行两个泵
  （`tcp -> encrypt -> WS`、`WS -> decrypt -> tcp`）；任一方向结束时，另一个方向
  future 被取消（`select!` 丢弃）并 shutdown TCP 写半边。`bridge_mux_stream_tcp`
  对单条 `MuxStream` 做同样桥接，但保留半关闭语义：一侧干净 EOF 会发送 `Fin`，另一
  侧仍继续读取直至其自身 EOF。

### 5.4 单 Splice 多路复用（`mux_v1`）

多路复用层完全运行在 `ClientDialer` 与 `HostAgent` 之间的 E2EE `SecureStream` 内部；
Cell 仍然只转发不透明密文记录，永远看不到流数量、stream id、控制帧或明文。

- **帧格式**（`relay-proto/src/mux.rs`）：固定 13 字节头部
  （`kind: u8`、`stream_id: u32`、`arg: u32`、`payload_len: u32`）后跟可选负载。
  类型包括 `Open`、`Data`、`Fin`、`Reset`、`WindowUpdate` 与 `GoAway`。每个编码帧
  不超过 `MAX_MUX_FRAME_BYTES`（32 KiB，等于 `MAX_PLAINTEXT_CHUNK_BYTES`），
  `MuxStream` 写操作会自动切分到 `MAX_MUX_DATA_PAYLOAD_BYTES`（32755），保证一帧
  总是放入一条 E2EE 记录。截断、超长、长度不匹配、stream id 为 0、窗口增量为 0、
  未知类型/reset code 或多余负载等畸形帧都会被拒绝。
- **流**（`relay-sdk/src/mux.rs`）：客户端发起的 stream id 为奇数且每次递增 2；host
  只接受来自客户端、严格递增的奇数 id。`max_concurrent_streams` 默认 128，可通过
  `MuxConfig`/`HostConfig` 配置。超出限制时 host 以 `Reset(StreamLimitExceeded)`
  拒绝新流；client 在发送 `Open` 前返回 `SdkError::StreamLimitExceeded`。拒绝单个流
  不会关闭会话，也不会影响已有流。
- **生命周期**：`Open` 注册流；`Data` 承载负载；`Fin` 半关闭发送方写方向（对端仍可
  读到 EOF）；`Reset` 以 `ResetCode`（`Cancelled`、`ProtocolError`、
  `FlowControlError`、`StreamLimitExceeded`、`SessionClosed`、`InternalError`）
  中止单条流，并向本地读写两半传播明确 IO 错误；`WindowUpdate` 增加流控额度；
  `GoAway` 表示会话正在 drain，并阻止客户端再开新流。
- **流控**：每条流初始拥有独立的 256 KiB 发送与接收窗口。发送窗口耗尽时写端阻塞；
  接收端将缓冲限制在窗口内，并在消费至少一半（128 KiB）后发送 `WindowUpdate`。
  因此慢消费者只会阻塞自身流，内存有界且不会造成其他流的队头阻塞。窗口溢出的流
  会收到 `FlowControlError` 并被 Reset。
- **会话级级联**：底层 splice 关闭时（例如吊销 `4001`、drain `4002`、host 离线
  `4404` 或网络断开），mux 读写任务退出，会话记录关闭码、清空流注册表，并向所有
  活跃流广播明确错误，使流迅速失败且后台任务无泄漏退出。
- **SDK 易用性**：`MuxSession::client`/`host`、`open_stream`、`accept_stream`、
  `is_alive`、`closed_code` 与 `close`（发送 `GoAway` 并关闭 splice）；`MuxStream`
  实现 `tokio::io::AsyncRead + AsyncWrite`，支持 `shutdown()` -> `Fin`、
  `reset(ResetCode)` 与 `into_split()`（`MuxStreamReader`/`MuxStreamWriter`）；
  `MuxTunnel` 懒解析并让本地 TCP 连接共享一条 mux splice，缓存的会话失效时在下次
  `open_stream` 使用 `backon` 有界重试重建（最多 2 次，25-200 ms 退避加抖动），并对
  已吊销、未认证/禁止、host 公钥不匹配与流数量超限错误快速失败而不重试。
- **CLI 与配额**：`fast-relay expose` 同时服务 `raw` 与 `mux_v1` 客户端并支持
  `--max-streams`；`fast-relay dial` 默认 `--mode mux`（共享懒连接 splice，
  `--max-streams`），同时保留 `--mode raw`。使用单条 mux splice 时，
  `max_splices_per_endpoint = 1` 即可承载最多 `max_concurrent_streams` 条并发 TCP
  连接，而 Cell 的 splice 指标仍为 1。

## 6. 吊销、drain 与管理 API

### 6.1 吊销（Revoke）

`POST /v1/admin/revoke` 接受 `{endpoint_id?, lease_id?, reason}`（endpoint/lease 至少
提供一个；需管理 JWT 或管理密钥）。Director 会：

1. 在 store 中将匹配的未吊销 lease 标记为已吊销（`revoke_lease` 或
   `revoke_endpoint_leases`），并记录带原因的吊销条目。
2. 选择目标 Cell：按 lease 吊销时选择该 lease 所属的 Cell（如果 lease 未知则选择所有
   已知 Cell）；按 endpoint 吊销时选择所有已知 Cell。
3. 先持久化：数据库事务提交后，再带重试尽力向每个目标 Cell 的
   `/v1/internal/revoke` 推送 `CellRevokeRequest`。每个 Cell 取消匹配的活跃 splice
   （`4001`），向受影响的 endpoint Control 连接发送 `ControlMessage::Revoke`，递增
   吊销/踢出指标，并返回 `kicked_splices`。
4. 汇总返回 `RevokeResponse{revoked, revoked_leases, notified_cells,
   kicked_splices}`。推送失败会被记录日志并反映在 `notified_cells` 中；权威吊销
   已先行提交，因此不会丢失，未来 splice 会在任意 Director 的 lease 校验中被拒绝。

### 6.2 Drain

`POST /v1/admin/cells/{cell_id}/drain`，可选请求体 `{deadline_ms}`：

1. 解析生效 deadline（提供 `deadline_ms` 则用之，否则使用
   `drain_default_deadline_ms`，默认 30000 ms；上限由 `drain_max_deadline_ms`
   配置，默认 24 小时、最大 7 天；`0` 表示立即强制踢出），先把 Cell 持久化为 draining 并写入绝对 `drain_deadline_ms`
   （`set_cell_drain_state`），使路由解析与 `/v1/assign` 立即排除它，并让任意
   Director 在心跳 ack 中返回权威 `draining` 与 `drain_deadline_ms`。
2. 带重试尽力向该 Cell 的 `/v1/internal/drain` 推送 `CellDrainRequest`。Cell 设置
   内存中的 `draining` 标志（以 `503 cell_draining` 拒绝新的 Control 注册与新
   splice）并安排绝对 deadline 计时器。每次 drain 会取消旧计时器并递增 generation；
   计时器到期前重新检查 `is_draining()` 与 generation 是否匹配，再以 `Drained`
   （`4002`）取消仍活跃 splice，因此旧计时器不会踢出新 splice。相同 deadline 的重复
   推送/ack 不会重复调度计时器；持久化 deadline 变化则替换计时器。ack 携带权威
   deadline，使漏推或 Cell 重启能够自愈。关闭码 `4002` 让 HA `HostAgent` 请求重新
   分配。
3. 返回 `DrainResponse{cell_id, draining, notified_cell, active_splices,
   active_leases, stale_leases}`，根据 Cell 上报的 `active_lease_ids` 增强活跃
   splice/lease 统计；`/v1/admin/status` 暴露 `CellView.drain_deadline_ms`、
   `CellView.active_lease_ids` 与 `LeaseView.active_splices`。

`POST /v1/admin/cells/{cell_id}/undrain`（`fast-relay cell undrain <cell-id>`）先清除
持久化 draining 标志与 deadline，再带重试尽力向 Cell 推送
`POST /v1/internal/undrain`。Undrain 会立即递增 generation 并取消待执行计时器，
因此 undrain 后新建的 splice 在旧 deadline 之后仍存活。Cell 在心跳处理中幂等应用
Director 返回的权威 `drain:true`/`drain_deadline_ms` 与 `undrain:false`，因此漏掉的
推送会在下一次心跳自愈。新的 resolve 会路由到另一个健康、非 draining 且声明该
endpoint 的 Cell；已有 splice 会继续运行，直到其中一侧关闭或生效 deadline 到期。

### 6.3 可观测性

`GET /healthz` 返回 `{status, role, version}` 作为存活探针；`GET /readyz` 提供供
负载均衡器使用的就绪探针：Director/Combined 通过 `readyz_cache_ttl_ms`（默认 500 ms）共享缓存与
singleflight（正/负结果均共享）调用 `store.ping()`，存储失败返回
`503 {"error":"dependency_unavailable"}`；Cell draining 时返回
`503 {"error":"cell_draining"}`，JWKS 校验器没有可用缓存时返回
`503 {"error":"jwks_unavailable"}`。探针失败告警已节流；追踪层将预期的就绪/健康
`503` 记为 DEBUG，意外 5xx 记为 ERROR。两个探针与 `/healthz` 一样公开且豁免限流。
`GET /metrics` 使用官方 `prometheus-client` `Registry` 渲染文本暴露格式：

- Gauge：`fast_relay_controls`、`fast_relay_splices`。
- Counter（存放在 `Family` 中，渲染时带 `_total` 与 `role` 标签，例如
  `role="combined"`、`role="director"` 或 `role="cell"`）：
  `fast_relay_control_registrations_total`、`fast_relay_splices_created_total`、
  `fast_relay_revocations_total`、`fast_relay_kicked_splices_total`、
  `fast_relay_resolve_total`、`fast_relay_heartbeats_total`、
  `fast_relay_drains_total`、`fast_relay_host_timeouts_total` 与
  `fast_relay_epoch_fencing_rejections_total{role=...}`；
  `fast_relay_splice_bytes_relayed_total` 为无标签 counter，
  `fast_relay_jwks_refresh_failures` 统计 Cell JWKS 刷新失败次数（含被节流的 WARN）。
- 直方图：`fast_relay_resolve_duration_seconds`，包含指数 bucket、`_sum` 与
  `_count`，在每次成功 resolve 时观测延迟。
- 限流 counter：`fast_relay_rate_limited_total{scope="ip"|"global"}`。

combined 模式下共享同一 `Metrics` 实例的 Director/Cell 避免重复计数：Director 以
`role="combined"` 记录 revoke/kicked splices 与 drain，Cell 在该 role 下跳过重复递增；
独立角色各自记录对应标签的指标。

`fast_relay_splices` 统计的是物理 WebSocket splice 数量而非逻辑 mux 流数量，因此
一条承载多条流的 mux splice 仍然报告 `1`。

`TrafficObserver` 保留最近 64 个被转发的密文帧以及总字节计数，通过
`RunningServer::traffic_snapshot()` 暴露给测试，用于证明盲中继性质。它不会暴露明文
或密钥。

分离模式下，Director 还提供 `GET /v1/admin/cells/{cell_id}/metrics`（管理 JWT 或
管理密钥）。该接口查找已注册的 Cell，携带 `internal_secret` 向 `cell.internal_url`
的 `/metrics` 转发请求并返回文本暴露格式（未认证 `401`、未知 Cell `404`、上游抓取
失败 `503 cell_metrics_unavailable`）。Director 控制台通过该管理员代理与 Director
`/metrics` 聚合跨 Cell 的 Prometheus 指标。

### 6.4 Director 控制台 UI

`crates/relay-core/src/ui.rs` 通过 `include_bytes!` 在编译期内嵌
`web/dist/index.html`、`web/dist/assets/app.js` 与 `web/dist/assets/app.css`。
combined 与 Director 路由提供 `GET /`（`302` 重定向到 `/ui`），以及 `GET /ui`、
`GET /ui/assets/app.js`、`GET /ui/assets/app.css`，响应带
`Cache-Control: no-cache` 与 `X-Content-Type-Options: nosniff`。`web/` 是
React 18 + Vite 5 + TypeScript 单页控制台；构建产物签入 `web/dist/`，因此纯 Rust
构建和测试无需 Node.js。

控制台使用管理密钥（`x-fast-relay-admin-secret`）或管理 JWT 认证，凭据只保存在当前
标签页的 `sessionStorage` 中。页面每 2 秒（可切换 5 秒或暂停）轮询
`/v1/admin/status`、`/metrics`、`/healthz`，分离模式下还轮询各 Cell 指标代理。UI
展示的数据均为真实运行时状态，不含 fixture：

- KPI 指标条、可交互 SVG 拓扑（`Director → Cells → Endpoints → Active Splices`）、
  三列高密度 Cells / Routes / Active Leases 表格以及 Node Inspector 均来自最新
  `AdminStatusResponse`（`cells`、`routes`、`leases`、计数与服务端时间）。表格行选择
  与拓扑节点共享同一选中状态，Inspector 在两步确认卡片后发出真实
  `POST /v1/admin/cells/{id}/drain` 与 `POST /v1/admin/revoke` 请求。
- Live Event Feed 由浏览器对比相邻 `/v1/admin/status` 快照计算，生成带毫秒时间戳的
  事件流（`CELL ONLINE`、`HEARTBEAT`、`ROUTE ADD`、`LEASE ISSUED`、
  `LEASE REVOKED`、`API DRAIN`、`API REVOKE` 等），支持前端过滤与清空。
- Prometheus Trends 将 Director 与各 Cell 抓取结果合并为 6 张滑动趋势图、解析指标表
  与原始 `/metrics` 文本。
- Admin API Playground 记录控制台实际发出的管理请求/响应（方法、路径、状态、耗时、
  JSON 请求/响应体或文本），用于排查与复制。
- `⌘K` / `Ctrl+K` 模糊搜索 Cell、Endpoint、Lease 与操作；`j`/`k`、`d`、`r`、`/`、
  `Esc` 提供键盘导航与操作。

前端 DTO 由 `relay-proto/src/ts_export.rs` 通过 `ts-rs` v11 从 Rust 生成
（`fast-relay generate-ts --out web/src/generated` 或 `just generate-ts`）。签入的
`web/src/generated/` 由 `crates/relay-proto/tests/generated_ts_drift.rs` 强制校验；
`web/dist/` 通过 `npm --prefix web run build`（`just ui-build`）重建，并由 CI 的
`web` job 检查。

### 6.5 就绪生命周期

`GET /readyz` 面向负载均衡器与编排器探针，不替代 `/healthz`，且与 `/healthz` 一样
豁免限流。Director/Combined 就绪状态跟踪位于 `readyz_cache_ttl_ms`（默认 500 ms）共享缓存与
singleflight（正/负结果均共享）之后的 `RelayStore::ping()`，且探针失败告警已节流，
因此 LB 或恶意探针风暴不会放大 PostgreSQL 连接池消耗；无法访问 PostgreSQL 时会从
负载均衡轮转中摘除，由 LB 切换到健康无状态 Director。Cell 就绪状态在 draining（由
持久化 drain 与心跳同步设置）或 `JwksVerifier` 未就绪（无成功缓存且 stale-if-error
窗口已过期）时为 false；`undrain` 或 JWKS 刷新成功后恢复，包括心跳驱动的
`warm_up()` 路径。

## 7. 存储 schema（SQLite 与 PostgreSQL）

SQLite 迁移位于 `crates/relay-store/migrations/`（`0001_init.sql` 加增量迁移
`0002_cell_heartbeat_fields.sql`、`0003_route_epochs.sql` 与
`0004_drain_deadline_active_leases.sql`）；PostgreSQL 使用
`crates/relay-store/migrations_postgres/` 中的等价嵌入 schema
（`0001_init.sql` 与 `0002_drain_deadline_active_leases.sql`）。

| 表 | 用途 |
| --- | --- |
| `cells` | Cell id、advertise URL、internal URL、容量、活跃 splice 数、epoch、`cell_incarnation`、`ready`、draining/healthy 标志、持久化 `drain_deadline_ms`、`active_lease_ids`、最后心跳时间、时间戳。 |
| `cell_endpoints` | 当前哪个 Cell 声明了哪个 endpoint（通过心跳/注册上报）。 |
| `routes` | 粘性主 endpoint -> Cell 映射，包含路由 `epoch` 与更新时间。 |
| `route_epochs` | 每 endpoint 单调递增的 epoch 计数器；路由切换 Cell 时递增，因此即使 route 行被删除也不会复用 epoch。 |
| `leases` | Lease id（主键）、endpoint、cell、subject、路由 epoch、签发/过期/吊销时间戳。 |
| `revocations` | 仅追加的吊销日志：endpoint、lease、reason、timestamp。 |

`RelayStore` 是 object-safe trait（`Box<dyn Future + Send>`），因此可包装在
`Arc<dyn RelayStore>` 中。`SqliteStore::open(path)` 执行
`sqlx::migrate!("./migrations")`，并在适用时启用外键/WAL；SQLite 仅用于单机/开发，
不在多个 Director 间共享。

`PostgresStore::open_configured(url, max_connections, acquire_timeout)`/`open_with_options(...)` 在由
`database_max_connections`（默认 32，`4..=256`）与
`database_acquire_timeout_ms`（默认 10000 ms）配置的连接池上执行
`sqlx::migrate!("./migrations_postgres")`。启动迁移获取 `pg_advisory_lock`，使并发
Director 启动串行执行。命中的粘性路由读取（`resolve_route`/`assign_route` 快路径）
使用单条只读 `routes JOIN cells` 查询，不开启事务或行锁；缺失/过期路由才进入确定性
加锁顺序事务（Cell 行、endpoint advisory lock、route 行），并按需使用 `FOR UPDATE`
/ `FOR UPDATE SKIP LOCKED`。心跳 upsert 保留持久化权威 `draining` 与
`drain_deadline_ms`，保存 `cell_incarnation`、`ready`、负载与 `active_lease_ids`，在
incarnation 变化或不健康状态转换时递增 Cell epoch，并在路由同步时使用真实
`healthy_after` 截止时间。`insert_lease` 是单条条件
`INSERT ... SELECT ... FROM routes JOIN cells`，要求当前 route/cell/epoch 与
healthy/ready/非 draining 状态；未插入行返回 `StaleRoute`。候选选择排除已满 Cell，
并按 `active_splices / capacity`、再按 `active_splices` 与 `cell_id` 排序；
`assign_route` 对动态分配应用同样资格条件。后台 reaper 与 lease 清理使用
`pg_try_advisory_xact_lock`，同一时刻只有一个 Director 执行清理且不阻塞。PostgreSQL
整数转换使用可失败的 `try_from`，失败返回 `StoreError::Decode` 而非饱和截断。

## 8. 配置与运维说明

- `Role` 与 `ServerConfig` 位于 `relay-core::config`；全部运行参数都是
  `ServerConfig` 字段并带内置默认值。解析优先级为 `CLI 参数 > FAST_RELAY_* 环境变量 >
  TOML 文件 > 默认值`：`ServerConfig::from_toml_file/from_toml_str` 拒绝未知键，
  `apply_env` 叠加环境变量，CLI 再应用显式参数，启动在打开密钥、存储或监听端口前
  调用 `validate`。非法或越界值返回 `CoreError::Config`，不会静默 clamp。
  `config.example.toml` 是带默认值与生产 HA 建议的完整注释模板，可通过
  `fast-relay config example` 打印，并用 `fast-relay config validate --config <path>`
  执行与启动一致的校验。测试仍可使用 builder 方法。
- combined 模式在未设置时会生成随机 `internal_secret` 并使用 `cell_id = cell-local`；
  分离的 Director 与 Cell 角色**必须**提供非空 `internal_secret`，Cell 角色还必须
  提供 `director_url` 与 `cell_id`。
- `TokenAuthority::load_or_generate` 在 SQLite/combined 开发模式下创建
  `<data_dir>/signing-key.pem`（PKCS#8 PEM，Unix 上仅属主可访问）并派生
  `kid = fr-<sha256(pubkey)[..8]>`。PostgreSQL/HA 角色必须显式提供签名密钥
  （`--signing-key-path` / `FAST_RELAY_SIGNING_KEY_PATH` 或
  `--signing-key-pem`/`FAST_RELAY_SIGNING_KEY_PEM`），缺少时在打开存储前以配置错误
  拒绝启动（PG-only 模式也不会创建 `data_dir`），不会自动生成节点本地密钥。私钥不会
  离开 Director/combined 进程，除非通过运维工具读取（`token issue` 读取同一文件）。
  HA 部署需在每个 Director 上配置共享密钥，使所有 Director 发布相同的 active `kid`。
  轮换分两步：1）在所有 Director 部署新 active 密钥，同时通过可重复
  `--verify-key-paths`（别名 `--verify-key-path`）或 `FAST_RELAY_VERIFY_KEYS_PEM` 保留旧 active 密钥在验证集合
  中；2）待 Cell 刷新 JWKS 且旧密钥令牌/lease 全部过期后，移除旧验证密钥。
- **存储与 HA 配置**：`--database-url` / `FAST_RELAY_DATABASE_URL` 对 `postgres://`
  或 `postgresql://` 选择 `PostgresStore`，对 `sqlite://` 或 `--data-dir` 默认文件
  选择 `SqliteStore`。PostgreSQL 连接池大小与获取超时通过
  `--database-max-connections` / `database_max_connections` /
  `FAST_RELAY_DATABASE_MAX_CONNECTIONS`（默认 `32`，校验 `4..=256`）与
  `--database-acquire-timeout-ms` / `database_acquire_timeout_ms` /
  `FAST_RELAY_DATABASE_ACQUIRE_TIMEOUT_MS`（默认 `10000` ms）配置。
  `--director-url` 让 Cell 与 HA HostAgent 指向单一 Director LB URL；`--cell` 保留
  HostAgent 直连兼容模式。`--jwks-max-stale-ms`（默认 `1800000`）、
  `--jwks-fetch-retry-after-ms`（默认 `30000`）与 `--jwks-refresh-interval-ms`
  （默认 `60000`）调节 Cell 校验器（实际刷新阈值
  `min(interval, max_stale / 2)`）。Drain 默认宽限期来自
  `--drain-default-deadline-ms` / `drain_default_deadline_ms` /
  `FAST_RELAY_DRAIN_DEFAULT_DEADLINE_MS`（默认 `30000`，上限由 `drain_max_deadline_ms` 配置，默认 24 小时、最大 7 天，`0`
  立即强制关闭）。可信代理跳点使用可重复/逗号分隔的 `--trusted-proxy` / `trusted_proxies`
  （TOML 别名 `trusted_proxy`）/ `FAST_RELAY_TRUSTED_PROXIES`，支持 IP 或 CIDR。
  `fast-relay cell undrain <cell-id>` 清除持久化 drain 状态并取消 Cell 计时器。
  生产 HA 需要共享 PostgreSQL 与共享签名密钥；不得在 Director 间共享 SQLite 文件。
- **就绪与故障处理**：Director 的 `/readyz` 通过 `readyz_cache_ttl_ms`（默认 500 ms）共享 TTL 缓存与
  singleflight（正/负结果）检查 `store.ping()`，失败日志已节流（失败返回
  `503 dependency_unavailable`）；Cell 报告 draining（`503 cell_draining`）或 JWKS
  不可用（`503 jwks_unavailable`）。预期的就绪/健康 503 由追踪层记为 DEBUG。在负载
  均衡器后运行多个无状态 Director，并用 `/readyz` 作为健康检查；
  drain/undrain/revoke 先提交 PostgreSQL 再尽力推送 Cell，Cell 心跳 ack 幂等校正
  `draining` 与持久化 `drain_deadline_ms`，因此推送失败或 LB 切换能够自愈。
- **PostgreSQL HA 测试**：`crates/relay-core/tests/postgres_ha.rs` 由
  `FAST_RELAY_TEST_POSTGRES_URL` 控制，未设置时优雅跳过；CI 的 `postgres-ha` job
  针对 PostgreSQL 16 服务运行，覆盖同一密钥/数据库后的两个无状态 Director 与本地
  LB、并发迁移、advisory-lock reaper 互斥、非法连接池大小拒绝、并发
  heartbeat/assign/resolve 压测、单热点并发 `resolve_route` + 条件 `insert_lease`
  压测（无锁超时且 route/lease/epoch 一致）、Director-1 杀死与故障切换、HostAgent
  Cell 迁移以及 revoke。
- **原生 TLS（rustls + tokio-rustls，不使用 `axum-server`）**：同时设置
  `--tls-cert-path`（别名 `--tls-cert`，证书链）与 `--tls-key-path`（别名 `--tls-key`，私钥），或 TOML 中的
  `tls_cert_path`/`tls_key_path`，或 `FAST_RELAY_TLS_CERT`/`FAST_RELAY_TLS_KEY` 后，
  `RelayListener` 会对每个接入流执行 `tokio_rustls::TlsAcceptor` 握手，并将对外 URL
  切换为 `https://` 与 `wss://`。两个参数必须同时设置；未设置时保持明文。
  `tls::init_crypto_provider`（以及 SDK 等价实现）在创建 TLS 监听器/客户端前一次性
  安装 `aws_lc_rs` rustls provider。SDK/CLI 客户端支持 webpki roots 以及自定义根 CA
  PEM（`ca_cert_pem` / `--ca-cert`），用于私有 CA 的 HTTPS resolve 与 WSS splice；
  combined 内部 HTTP 客户端也会信任已配置的证书链。
- **认证前 HTTP 加固**：`governor` 中间件在认证与请求体解析之前执行，使用全局与按 IP
  令牌桶（默认全局 10,000/s、突发 20,000；按 IP 500/s、突发 1,000；可通过 TOML/CLI
  配置），超限返回 HTTP `429` JSON `{"error":"rate_limited","message":...}`，并递增
  `fast_relay_rate_limited_total{scope=...}`。`/healthz`、`/readyz`、`/metrics`、
  `/v1/cells/heartbeat`、`/v1/internal/*`、`/v1/jwks.json`、`/ui`、`/ui/*` 与 `/`
  豁免两类令牌桶。按 IP 桶使用真实 TCP 对端并忽略非可信对端的 `X-Forwarded-For`；
  配置 `--trusted-proxy`/`trusted_proxies` 跳点后，XFF 从右向左跳过可信跳点取第一个
  有效非可信 IP，畸形 XFF 回退到对端地址（环境变量 `FAST_RELAY_TRUSTED_PROXIES`）。
  `tower-http` 层提供 `RequestBodyLimitLayer`（默认 1 MiB，超限 `413`）、
  `TimeoutLayer`（默认 30 秒，`408`）与 `TraceLayer`，其响应分类器将预期的就绪/健康
  `503` 记为 DEBUG，只有意外 5xx 记为 ERROR。
- **WebSocket 上限与 Control 空闲超时**：Control WebSocket 强制
  `MAX_CONTROL_FRAME_BYTES`（64 KiB）；splice WebSocket 强制
  `MAX_SPLICE_FRAME_BYTES`（32768 + 16 = 32784 字节）。host Control 会话在
  `control_idle_timeout_ms`（默认 75 秒）后超时，每隔一半时间发送 Ping，以关闭码
  `1000 control_idle_timeout` 关闭，注销 endpoint，并以 `HostGone` 取消活跃 splice，
  从而自动清理失联 host。
- **Host 身份与重连**：`fast-relay expose` 默认将 host Noise 静态身份持久化到
  `<data_dir>/host-identity.key`（可用 `--identity-key` / `FAST_RELAY_IDENTITY_KEY`
  覆盖，Unix 权限 0600），注册成功后向 stdout 打印 64 位 hex 公钥；`dial` 可通过
  `--host-pubkey` / `FAST_RELAY_HOST_PUBKEY` 固定该公钥。`HostAgent` 使用 `backon`
  指数退避与抖动（默认 100 ms 到 2 秒）重连 Control 并重新注册；`MuxTunnel` 在重建
  失效 mux splice 时使用有界退避重试，并对永久性认证/吊销/公钥不匹配错误快速失败。
- **优雅关闭**：`RunningServer::shutdown` 取消其 `CancellationToken`、关闭
  `TaskTracker`，最多等待 5 秒让 axum serve 循环、Director reaper、Cell 心跳、drain
  deadline 计时器、活跃 splice 代理任务以及其他后台任务退出；`HostAgent`、Mux
  session/tunnel 以及 CLI dial 监听器/逐连接任务使用同样的取消与任务追踪模式，关闭时
  不会泄漏任务或挂起。
- Mux 流数量限制默认为 128（`MuxConfig::max_concurrent_streams`、
  `HostConfig::max_concurrent_streams`；CLI 的 `expose` 与 `dial` 均支持
  `--max-streams`）。`max_splices_per_endpoint` 仍限制每 endpoint 的物理 splice
  数量，而 `--max-streams` 限制每条 splice 的逻辑连接数。

## 9. 测试矩阵

| 测试（文件） | 覆盖路径 | 关键断言 |
| --- | --- | --- |
| `combined_e2ee_blind_relay`（`crates/relay-core/tests/combined_blind_relay.rs`） | combined 服务端、真实 TCP echo 目标、HostAgent、ClientDialer resolve/splice、分片、流量观察器 | E2EE 往返、100 KB 负载重组、转发帧不包含明文标记、总转发字节数 > 标记大小。 |
| `in_flight_revoke_kicks_splice_and_rejects_old_lease`（`crates/relay-core/tests/revoke_in_flight.rs`） | 管理端 revoke HTTP、Cell 取消信号、关闭码、lease 校验 | Revoke 响应满足 `revoked_leases >= 1`、`notified_cells >= 1`、`kicked_splices >= 1`；dialer 在 2 秒内收到关闭码 `4001`；旧 lease 重连收到 HTTP `401`；新 lease 仍可用。 |
| `separated_director_cells_drain_reroute`（`crates/relay-core/tests/separated_drain_reroute.rs`） | Director + 2 个 Cell、HTTP 心跳、JWKS 校验、粘性路由、drain deadline、重新路由 | 状态中两个 Cell 均健康、路由初始为 cell-1、drain cell-1 以 `4002` 踢出 splice、下一次 resolve 返回 cell-2 并完成往返、draining Cell 以 `503` 拒绝旧 lease、状态显示 draining。 |
| `unidirectional_permissions_and_quota`（`crates/relay-core/tests/permissions_and_quota.rs`） | 令牌 scope/endpoint/过期、过期 lease 令牌、每 endpoint 配额 | Host 令牌 resolve `403`、client 令牌注册 host `403`、错误 endpoint 令牌 `403`、过期 client `401`、过期 lease `401`、第二个并发 splice `429 quota_exceeded`、第一个 splice 不受影响、关闭后释放槽位。 |
| `mux_quota_blind_relay`（`crates/relay-core/tests/mux_quota_blind_relay.rs`） | `max_splices_per_endpoint = 1`、20 条并发 mux 流、Cell 指标、流量观察器 | 全部流回显各自负载；`fast_relay_splices == 1`；Cell 观察不到明文标记，也观察不到可解码的 `MuxFrame`。 |
| `mux_stream_isolation`（`mux_stream_isolation.rs`） | 半关闭（`shutdown`/`Fin`）、`Reset`、丢弃流、无关流量 | 半关闭流读回完整响应与 EOF；reset 流报 `Cancelled`；其余流继续往返；stream id 保持单调。 |
| `mux_large_transfer`（`mux_large_transfer.rs`） | 4 条并发 768 KiB 传输、3 MiB 慢消费者流、每条流窗口 | 逐字节一致重组，慢写端被背压阻塞而其他流继续推进，随后完整排空且无死锁/截断。 |
| `mux_revoke_cascade`（`mux_revoke_cascade.rs`） | mux 在途吊销、会话级联、lease 拒绝 | 会话以 `4001` 关闭；所有活跃流读写错误在 2 秒内包含 `code=4001` 与 `reason=revoked`；旧 lease 收到 HTTP `401`；新 mux lease 可用。 |
| `mux_stream_limit`（`mux_stream_limit.rs`） | Host 与 client 的 `max_concurrent_streams`、超限拒绝、槽位复用 | host 以 `Reset(StreamLimitExceeded)` 拒绝第 4 条流而会话与 3 条流存活；client 返回 `SdkError::StreamLimitExceeded`；释放流后槽位可复用。 |
| `mux_tunnel_and_raw_compat`（`mux_tunnel_and_raw_compat.rs`） | raw `ClientDialer::connect`、mux 并存、`MuxTunnel` 复用与重建、host 离线级联 | raw 与 mux splice 可并发；隧道懒建立并在多条流间共享一条 splice；host 关闭后流收到 `4404` 错误；下一次 `open_stream` 自动重建；无效令牌正常返回认证错误。 |
| `noise_anti_mitm`（`noise_anti_mitm.rs`） | Noise XX host 身份/公钥固定、错误公钥拒绝、流量观察器、持久化身份重载 | 固定公钥完成握手与往返；错误公钥返回 `SdkError::HostKeyMismatch`；Cell 的 `TrafficObserver` 看不到任何明文；重载身份文件得到相同公钥。 |
| `http_limits`（`http_limits.rs`） | 认证前按 IP 与全局 `governor` 限流、429 JSON、限流指标、请求体上限 | 低阈值返回 `429` `rate_limited` 并更新 `fast_relay_rate_limited_total{scope="ip"}`/`{scope="global"}`；超大请求体返回 `413`；小请求体仍然成功。 |
| `host_reconnect`（`host_reconnect.rs`） | `HostAgent` 使用 `backon` 重连 Control、同地址/数据目录重启服务 | Control 意外断开后自动退避重连并重新注册；重启后的新 dial 成功。 |
| `control_idle_timeout`（`control_idle_timeout.rs`） | 配置较短 `control_idle_timeout_ms` 的静默 Control WS、endpoint 清理、指标 | 空闲 Control 连接被关闭，endpoint/路由被移除，匹配的活跃 splice 被取消，controls gauge 回到 0，注册指标带 `role="combined"` 标签。 |
| `tls_https_wss`（`tls_https_wss.rs`） | 原生 tokio-rustls HTTPS/WSS、临时 rcgen CA/叶证书链、自定义 CA 客户端、combined 内部 TLS | 自定义 CA 下 HTTPS 健康检查成功；ClientDialer 完成 `https://` resolve + `wss://` mux 往返；管理端 HTTPS revoke 通过 combined 内部客户端成功。 |
| `metrics_shutdown`（`metrics_shutdown.rs`） | combined 指标重复计数回归、Prometheus 文本合法性、直方图/标签、`RunningServer::shutdown` | revoke/kicked/drain 在 `role="combined"` 下只计一次；`/metrics` 含合法 `# TYPE` 与直方图 bucket/sum/count 及标签；关闭在宽限期内取消活跃 host/splice 任务且不挂起。 |
| `director_ui`（`crates/relay-core/tests/director_ui.rs`） | 内嵌控制台路由、根重定向、资源 Content-Type、正式融合 UI bundle、管理员 Cell 指标代理 | `/` 重定向到 `/ui`；HTML/JS/CSS 返回预期 Content-Type 且包含正式控制台标题与功能；指标代理拒绝未认证（`401`）、转发 Cell Prometheus 文本（`200`）、未知 Cell 返回 `404`。 |
| `host_assign_failover`（`host_assign_failover.rs`） | HA `HostAgent` 经 `/v1/assign` 分配、drain 切换、Cell 故障切换 | Host 通过 assignment 获取 Cell，在 drain 和 Cell 关闭时迁移；路由 epoch 递增，新 Cell 流量成功。 |
| `epoch_fencing`（`epoch_fencing.rs`） | 路由从 epoch 1 迁到 epoch 2、旧 Cell 旧 lease、新 lease、内部 verify | Cell-1 上旧 epoch-1 lease 得到 `409 epoch_stale` 并记录指标；Cell-2 上 epoch-2 lease 成功；落后/超前 verify epoch 返回 409。 |
| `jwks_rotation_stale`（`jwks_rotation_stale.rs`） | 真实本地 JWKS 服务：多密钥轮换、未知 kid、5xx stale-if-error、过期、恢复、静默 warm-up、有界告警/指标 | 缓存完整多密钥 map；成功刷新缺少 kid 时 fail closed；`max_stale` 内 5xx 使用缓存密钥；超过 `max_stale` 返回 `JwksUnavailable`/`is_ready=false`；恢复后更新密钥；仅 `warm_up()` 的 Cell 超过 `max_stale` 仍 ready；失败窗口只产生有界 WARN 并递增 `fast_relay_jwks_refresh_failures`。 |
| `undrain_readyz`（`undrain_readyz.rs`） | Director 与 Cell `/readyz`、drain 持久化 + 推送、undrain 与流量恢复 | drain 返回 Cell `503 cell_draining` 且 Director 状态持久化；undrain 幂等恢复就绪状态与真实流量。 |
| `postgres_ha`（`postgres_ha.rs`，由 `FAST_RELAY_TEST_POSTGRES_URL` 控制） | 真实 PostgreSQL 16：2 个无状态 Director 共享密钥/DB、LB、2 个 Cell、HA HostAgent、ClientDialer | `pg_advisory_lock` 下并发迁移、`pg_try_advisory_xact_lock` reaper 互斥、相同 JWKS/kid、非法连接池大小拒绝、并发 assign/resolve/heartbeat 无死锁、单热点并发 `resolve_route` + 条件 `insert_lease` 压测（route/lease/epoch 一致且验证 `StaleRoute`）、杀死 Director-1 后 LB failover 期间在途流量/心跳/新 resolve 持续、Cell 丢失后 HostAgent 迁移、经 LB revoke；未设置环境变量时优雅跳过。 |
| `rate_limit_control_plane`（`rate_limit_control_plane.rs`） | 令牌桶耗尽 + 豁免路径、非可信伪造 XFF、可信代理 XFF | 豁免的健康/控制面/JWKS/UI 路径仍可用而 `/v1/resolve` 返回 `429`；非可信 `X-Forwarded-For` 被忽略；可信代理后 XFF 客户端按独立桶限流。 |
| `drain_deadline`（`drain_deadline.rs`） | 持久化 deadline、活跃状态增强、undrain 计时器取消、重复 drain、配置默认 deadline | 1000 ms drain 约 100 ms 后 undrain 使后续 splice 在旧 deadline 后仍存活；重复 drain 只有最后 deadline 生效；省略 deadline 时应用默认值；状态/drain 响应暴露 active/stale lease/splice 统计。 |
| `cli_serve_token_status_revoke_drain`（`crates/relay-cli/tests/cli_admin_smoke.rs`）、`cli_expose_and_dial_roundtrip`（`crates/relay-cli/tests/cli_expose_dial_smoke.rs`）、`cli_expose_dial_mux_carries_many_connections_over_one_splice`（`crates/relay-cli/tests/cli_expose_dial_mux.rs`） | 编译生成的 `fast-relay` 二进制 | 令牌签发、`serve` 健康检查、`status`、`revoke`、`cell drain`、`expose`、`dial` 真实 TCP echo 往返；配额为 1 时 16 条并发约 50 KiB 本地 TCP 连接通过默认 mux 单 splice 成功（`fast_relay_splices 1`）。 |
| 单元测试 | `relay-proto`、`relay-store`、`relay-core`、`relay-sdk` | 帧序列化、标识符校验、SQLite 版本化迁移/粘性路由/route_epochs/reaper/吊销、PostgreSQL 迁移 SQL/schema 约束与可失败转换、认证/多密钥 JWKS 缓存、Prometheus 指标渲染、`/readyz` 缓存/singleflight 与 drain-deadline 辅助函数、可信代理解析/豁免、缺少签名密钥的 PG 启动拒绝、Noise XX 往返/篡改/重放/公钥固定不匹配/超长与握手元数据绑定、mux 帧边界/畸形帧拒绝、窗口流控、半关闭、Reset/会话错误、流数量限制。 |

CI 运行 `cargo fmt --all -- --check`、
`cargo clippy --workspace --all-targets -- -D warnings`、
`cargo test --workspace`、`cargo deny check advisories bans licenses sources`，
一个带 `postgres:16` service 的 `postgres-ha` job（设置
`FAST_RELAY_TEST_POSTGRES_URL` 并运行 `cargo test -p relay-core --test postgres_ha
-- --nocapture`），以及 `web` job：执行 `npm ci --prefix web`、
`npm --prefix web run build` 并校验签入的 `web/dist/` 与源码构建结果一致。

## 10. 已知限制与路线图

- **客户端身份与公钥分发**：Noise XX 认证 host 的持久化 X25519 静态公钥，dialer 可
  通过 `--host-pubkey` 固定（未固定时采用首次信任 TOFU）。目前没有客户端静态身份或
  host 侧客户端公钥固定，host 公钥需要带外分发/固定；密钥轮换与 PKI 集成属于未来
  工作。
- **HA 部署边界**：已实现基于 PostgreSQL 的无状态多 Director active-active 高可用，
  但 SQLite 仍仅用于单机/开发，不得在 Director 间共享。HA 需要共享 PostgreSQL 与
  共享 ES256 签名密钥；密钥轮换需要运维通过 `--verify-key-path`/
  `FAST_RELAY_VERIFY_KEYS_PEM` 分发历史公钥（不包含在线密钥管理服务）。跨地域
  active-active PostgreSQL 延迟与 LB 配置属于部署关注点；就绪状态通过 `/readyz`
  暴露。
- **令牌签发 API**：运维令牌目前基于签名密钥离线签发（`token issue`）；在线
  OIDC/团队集成的签发服务不在 MVP 范围内。
- **高级路由与限流**：健康状态基于心跳超时；主动探测、加权/地域路由、按令牌限流以及
  分布式限流属于未来工作（已存在认证前按 IP/全局的 `governor` 限流）。
- **负载分帧**：`mux_v1` 已提供带 32 KiB 分帧与每流流控的多路复用字节流，但流读取
  仍是字节流语义；需要精确消息边界的协议仍需在应用层自行编码消息帧。
