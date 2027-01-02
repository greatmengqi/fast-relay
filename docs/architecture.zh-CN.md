[English](./architecture.md) | 简体中文

# fast-relay 架构

本文档描述 V1 MVP 设计：组件、线协议流程、数据模型、状态机与安全边界。代码是唯一
事实来源；文件引用均指向具体实现。

## 1. 角色与拓扑

`fast-relay` 有两个逻辑角色：

- **Director**（控制面）：持有 ES256 签名密钥，签发短期 lease 令牌，通过心跳跟踪
  Cell，计算粘性的 endpoint -> Cell 路由，暴露管理 API（`status`、`revoke`、`drain`）
  与 JWKS，并向 Cell 推送 revoke/drain 通知。
- **Cell**（数据面）：终止 host Control WebSocket，接收 dialer WebSocket splice，
  向 Director 校验 lease，执行配额，并在 dialer 与 host 之间盲转发加密帧。它还实时
  应用 revoke/drain 取消信号。

单个进程可以同时运行两个角色（`--role combined`），也可以分开部署（`--role director`、
`--role cell`）。分离模式下，Cell 使用共享 `internal_secret` 向 Director 认证，并使用
Director 的 JWKS 校验能力令牌。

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

## 2. Crate 映射

| Crate | 关键模块 | 说明 |
| --- | --- | --- |
| `relay-proto` | `protocol.rs`、`claims.rs`、`e2ee.rs`、`mux.rs`、`ids.rs`、`hex.rs`、`ts_export.rs` | 纯数据类型、校验、常量、握手模式与二进制 mux 帧编解码；使用 `ts-rs` v11 导出带生成文件头与 `index.ts` 的 TypeScript 类型；不依赖异步运行时或存储。 |
| `relay-store` | `lib.rs`（`RelayStore` trait）、`sqlite.rs`、`models.rs`、`migrations/0001_init.sql` | 使用 boxed future 的 object-safe 异步 trait；SQLite 通过 `sqlx` 实现，并使用嵌入的版本化迁移（`sqlx::migrate!`）。 |
| `relay-core` | `config.rs`、`auth.rs`、`director.rs`、`cell.rs`、`server.rs`、`metrics.rs`、`rate_limit.rs`、`tls.rs`、`cors.rs`、`ui.rs`、`error.rs` | `start_combined`/`start_director`/`start_cell` 返回 `RunningServer`，包含绑定地址、状态句柄、流量快照以及基于取消令牌/任务追踪的优雅关闭；限流、HTTP 限制、指标、原生 TLS、显式 origin 的 CORS（`cors.rs`）、可选的 `--ui-dir` 静态控制台路由（`ui.rs`）与管理员跨 Cell 指标代理均在此实现。编译期不内嵌任何前端资源。 |
| `relay-sdk` | `e2ee.rs`、`transport.rs`、`mux.rs`、`mux_tunnel.rs`、`host.rs`、`client.rs` | Host 代理、客户端拨号器、mux 会话/流/隧道、Noise XX（`snow`）E2EE 会话/记录层与持久 host 身份/公钥固定、`backon` 重连/重试、WebSocket TLS/自定义 CA 配置。不依赖 `relay-core`。 |
| `relay-cli` | `src/main.rs` | `clap` CLI、TOML 配置加载、管理 HTTP 辅助函数、`expose`/`dial` 进程以及 `generate-ts` TypeScript 导出。 |

依赖方向：`relay-proto` <- `relay-store` <- `relay-core` <- `relay-cli`；
`relay-sdk` 仅依赖 `relay-proto`，`relay-core` 在测试中使用 `relay-sdk`
（dev-dependency），从而保持核心服务端与 SDK 客户端解耦。

前端包位于 Rust 工作区之外，`cargo build` / `cargo test` 从不依赖它们：

| 包 | 路径 | 说明 |
| --- | --- | --- |
| `console-web` | `console-web/` | 独立 React 19 + TypeScript + Vite 6 + Tailwind CSS v4 SPA，使用 shadcn/ui 风格 Radix 基础组件、`lucide-react`、`cmdk`、`sonner` 与 `@tanstack/react-query`。DTO 全部来自 `console-web/src/generated/`，不签入 `dist/`。 |
| `console-desktop` | `console-desktop/` | TypeScript Electron 壳（`main`/`preload`），通过带 CSP 的自定义 `fast-relay-console://` 协议加载 `console-web` 产物，启用 `contextIsolation: true`、`nodeIntegration: false`、原生菜单，并提供 `electron-builder` macOS `.app`/`.dmg` 配置。 |

## 3. 能力与权限模型

令牌是由 Director authority 签名的 ES256 JWT（`iss = "fast-relay"`）。claims 包含
`sub`、`iat`、`exp`（秒）、`jti`、`scope`、可选的 `endpoint` 与可选的 `cell_id`。

| Scope | 签发对象 | 接受方 | 约束 |
| --- | --- | --- | --- |
| `client_connect` | 客户端 / dialer | `POST /v1/resolve` | 必须绑定所请求的 endpoint。 |
| `host_control` | Host 代理 | Control WS、`/v1/splice/host` | 必须绑定 Control/splice 对应的 endpoint。 |
| `lease_splice` | 仅由 Director `/v1/resolve` 签发 | Cell `/v1/splice` | 短期 TTL（默认 30 秒），`jti = lease_id`，绑定 endpoint 与 cell。不被 resolve/control/admin 接受。 |
| `admin` | 运维人员 | `/v1/admin/status`、`/v1/admin/revoke`、`/v1/admin/cells/{id}/drain` | 配置后也可使用 `x-fast-relay-admin-secret` 请求头。 |

每个令牌都会校验算法（ES256）、issuer、过期时间与签名。combined 模式下的 Cell 使用
进程内 authority 本地校验；独立 Cell 从 Director 拉取并缓存 `/v1/jwks.json`
（`JwksVerifier`）。scope 错误返回 `403`，过期/签名无效返回 `401`，endpoint/cell
不匹配返回 `403`。

Lease 持久化在 `leases` 表（`lease_id`、endpoint、cell、subject、路由 epoch、签发/
过期时间戳、可选吊销时间戳）。Cell 创建 splice 前会向 Director 调用
`POST /v1/internal/leases/verify`，拒绝已吊销、已过期、endpoint 不匹配或 cell 不匹配的
lease。这样即使 Cell 重启，吊销仍然持久有效；同步推送则负责实时踢出在途 splice。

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
  endpoint、活跃 splice 数量与 draining 标志。
- 分离模式：每个 Cell 携带内部密钥调用 `POST /v1/cells/heartbeat`；Director 保存
  心跳并返回 `HeartbeatResponse{draining}`，使存储在服务端请求的 drain 能被 Cell 循环
  感知并执行。
- Director 的 reaper 循环会定期调用 `reap_unhealthy_cells`；当
  `last_heartbeat_ms < now - cell_timeout_ms` 时，Cell 被标记为不健康并移除其路由。
  `resolve` 也会检查 `last_heartbeat_ms >= now - timeout`。
- 路由是粘性的：只要现有主 Cell 健康且未 draining，`sync_cell_routes` 就保持该主
  Cell；当主 Cell 不再合格时切换（并递增路由 `epoch`）。`resolve_route` 会在所有
  声明了该 endpoint 的健康非 draining Cell 中选择活跃 splice 最少的一个（数量相同
  时按 cell id 排序）。

### 4.3 Resolve 与 lease 签发

```mermaid
sequenceDiagram
    participant D as ClientDialer
    participant Dir as Director
    participant C as Cell
    participant H as HostAgent
    D->>Dir: POST /v1/resolve {endpoint_id} (Bearer client_connect)
    Dir->>Dir: 校验令牌/scope/endpoint；选择路由/Cell；插入 lease
    Dir-->>D: ResolveResponse{cell_id, cell_url, lease_id, lease_token, expires_at, epoch}
    D->>C: WS /v1/splice?splice_id=<client-chosen> (Bearer lease_token)
    C->>Dir: POST /v1/internal/leases/verify {lease_id, endpoint_id, cell_id}
    Dir-->>C: {valid: true}
    C->>C: 检查 draining、endpoint 在线、配额与容量；创建 pending splice
    C-->>H: Control OpenSplice{splice_id, endpoint_id, lease_id, expires_at}
    H->>C: WS /v1/splice/host?splice_id=...&endpoint=... (Bearer host_control)
    C->>C: 加入 pending splice -> active；代理帧
```

拨号方选择 `splice_id`（`splice_<random>`）并作为查询参数传递，从而双方都能将 E2EE
握手绑定到同一个 splice，而无需 Cell 向加密流中注入任何内容。如果自定义客户端省略了
`splice_id`，Cell 会生成一个；SDK 始终会携带它。重复的活跃 splice id 会以
`409 splice_exists` 拒绝。

当当前没有任何健康且非 draining 的 Cell 声明该 endpoint 时，`/v1/resolve` 返回
`404 endpoint_offline`。配额/容量限制在 Cell 创建 splice 时执行：每 endpoint 的
`max_splices_per_endpoint` 与 Cell 级 `capacity` 都会在向 host 发出任何 `OpenSplice`
之前返回 `429`（`quota_exceeded` / `capacity_exceeded`）。Pending 状态的 splice 也计入
这两项配额。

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
3. 携带内部密钥同步向每个目标 Cell 的 `/v1/internal/revoke` 推送
   `CellRevokeRequest`。每个 Cell 取消匹配的活跃 splice（`4001`），向受影响的
   endpoint Control 连接发送 `ControlMessage::Revoke`，递增吊销/踢出指标，并返回
   `kicked_splices`。
4. 汇总返回 `RevokeResponse{revoked, revoked_leases, notified_cells,
   kicked_splices}`。推送失败会被记录日志并反映在 `notified_cells` 中；持久化的
   lease 吊销仍会通过 lease 校验拒绝未来 splice。

### 6.2 Drain

`POST /v1/admin/cells/{cell_id}/drain`，可选请求体 `{deadline_ms}`：

1. 在 store 中将该 Cell 标记为 draining（`set_cell_draining`），使路由解析排除它，
   并在下一次心跳 ack/上报中传播 draining 状态。
2. 向该 Cell 的 `/v1/internal/drain` 推送 `CellDrainRequest`。Cell 设置内存中的
   `draining` 标志（以 `503 cell_draining` 拒绝新的 Control 注册与新 splice），
   若存在 `deadline_ms`，则等待该时长后以 `Drained`（`4002`）取消所有仍活跃的 splice。
3. 返回 `DrainResponse{cell_id, draining, notified_cell}`。

新的 resolve 会路由到另一个健康、非 draining 且声明该 endpoint 的 Cell；已有 splice
会继续运行，直到其中一侧关闭或 deadline 到期。

### 6.3 可观测性

`GET /healthz` 返回 `{status, role, version}`；`GET /metrics` 使用官方
`prometheus-client` `Registry` 渲染文本暴露格式：

- Gauge：`fast_relay_controls`、`fast_relay_splices`。
- Counter（存放在 `Family` 中，渲染时带 `_total` 与 `role` 标签，例如
  `role="combined"`、`role="director"` 或 `role="cell"`）：
  `fast_relay_control_registrations_total`、`fast_relay_splices_created_total`、
  `fast_relay_revocations_total`、`fast_relay_kicked_splices_total`、
  `fast_relay_resolve_total`、`fast_relay_heartbeats_total`、
  `fast_relay_drains_total`、`fast_relay_host_timeouts_total`；
  `fast_relay_splice_bytes_relayed_total` 为无标签 counter。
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

前后端完全解耦。`crates/relay-core/src/ui.rs` 不再内嵌任何构建产物；只有当启动时
设置 `--ui-dir <path>`（或 `FAST_RELAY_UI_DIR` / TOML `ui_dir`）时，combined 与
Director 路由才校验目录含 `index.html`，并提供 `GET /`（`302` 重定向到 `/ui`）、
`/ui`、`/ui/` 与 `/ui/{*path}`（SPA 回退、canonicalize 路径穿越防护、Content-Type、
`Cache-Control: no-cache`、`X-Content-Type-Options: nosniff`）。未设置 `--ui-dir`
时不挂载任何 UI 路由，`/` 返回 `404`。独立部署的控制台跨域访问必须显式配置
`--cors-origin <origin>`（可重复/逗号分隔，环境变量 `FAST_RELAY_CORS_ORIGIN`，TOML
`cors_origin`；支持 `scheme://host[:port]` origin，包括 Electron 的
`fast-relay-console://app` scheme）；拒绝通配符 `*`，且只对匹配的 origin 在 `/v1/admin/*`、`/healthz`、
`/metrics`、`/v1/jwks.json` 响应上添加 CORS 头，`OPTIONS` 预检返回 `204` 并带
`Vary: Origin`。

`console-web/` 是独立的 React 19 + TypeScript + Vite 6 单页控制台，使用 Tailwind
CSS v4 与 shadcn/ui 风格 Radix 基础组件（dialog/tabs/tooltip/sheet）、`lucide-react`
图标、`cmdk` 命令面板、`sonner` toast、`@tanstack/react-query` 轮询/缓存失效。它可
连接任意 Director Base URL（由 Director 托管时默认同源，独立/Electron 时默认
`http://127.0.0.1:19480`），支持保存多套环境配置，可通过 Vite dev/preview、任意
静态服务器或可选的 Director 挂载运行。`console-desktop/` 是轻量 Electron 封装，
在 macOS `hiddenInset` 窗口中通过 `fast-relay-console://` 协议加载同一份
`console-web` 产物（连接 Director 时需将 origin `fast-relay-console://app` 加入
`--cors-origin`）。

控制台使用管理密钥（`x-fast-relay-admin-secret`）或管理 JWT 认证，凭据只保存在当前
标签页/会话的 `sessionStorage` 中。TanStack Query 每 2 秒（可切换 5 秒或暂停）轮询
`/v1/admin/status`、`/metrics`、`/healthz`，分离模式下还轮询各 Cell 指标代理，并在
变更操作后使缓存失效。UI 展示的数据均为真实运行时状态，不含 fixture：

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
- `⌘K` / `Ctrl+K` 打开 `cmdk` 命令面板，搜索 Cell、Endpoint、Lease、已保存环境切换
  与操作；`j`/`k`、`d`、`r`、`/`、`Esc` 提供键盘导航与操作。Node Inspector 使用
  Radix Sheet 渲染，变更操作通过 `sonner` 提示。macOS Electron 中 preload 桥仅暴露
  最小桌面元数据与命令面板 IPC，顶部栏自动预留信号灯间距并设置拖拽/非拖拽区域。

前端 DTO 由 `relay-proto/src/ts_export.rs` 通过 `ts-rs` v11 从 Rust 生成
（`fast-relay generate-ts --out console-web/src/generated` 或 `just generate-ts`）。
签入的 `console-web/src/generated/` 由
`crates/relay-proto/tests/generated_ts_drift.rs` 强制校验；`console-web/dist/` 不签入，
通过 `npm --prefix console-web run build`（`just console-web-build`）构建；
`console-desktop` 通过 `npm --prefix console-desktop run build` 编译。

## 7. 存储 schema（SQLite）

迁移文件 `crates/relay-store/migrations/0001_init.sql`：

| 表 | 用途 |
| --- | --- |
| `cells` | Cell id、advertise URL、internal URL、容量、活跃 splice 数、epoch、draining/healthy 标志、最后心跳时间、时间戳。 |
| `cell_endpoints` | 当前哪个 Cell 声明了哪个 endpoint（通过心跳/注册上报）。 |
| `routes` | 粘性主 endpoint -> Cell 映射，包含路由 `epoch` 与更新时间。 |
| `leases` | Lease id（主键）、endpoint、cell、subject、epoch、签发/过期/吊销时间戳。 |
| `revocations` | 仅追加的吊销日志：endpoint、lease、reason、timestamp。 |

`RelayStore` 是 object-safe trait（`Box<dyn Future + Send>`），因此可包装在
`Arc<dyn RelayStore>` 中；SQLite 实现通过 `SqliteStore::open(path)` 打开数据库并执行
`sqlx::migrate!("./migrations").run(&pool)`，使迁移被嵌入、在 `_sqlx_migrations` 中
按校验和追踪且只应用一次，并在适用时启用外键/WAL。PostgreSQL 实现可以满足同一 trait，
而无需修改 `relay-core`。

## 8. 配置与运维说明

- `Role` 与 `ServerConfig` 位于 `relay-core::config`；为测试提供了 builder 方法，CLI
  先映射 TOML 文件值，再应用显式参数（参数优先）。
- combined 模式在未设置时会生成随机 `internal_secret` 并使用 `cell_id = cell-local`；
  分离的 Director 与 Cell 角色**必须**提供非空 `internal_secret`，Cell 角色还必须
  提供 `director_url` 与 `cell_id`。
- `TokenAuthority::load_or_generate` 创建 `<data_dir>/signing-key.pem`（PKCS#8 PEM，
  Unix 上仅属主可访问）并派生 `kid = fr-<sha256(pubkey)[..8]>`。私钥不会离开
  Director/combined 进程，除非通过运维工具读取（`token issue` 读取同一文件）。
- **原生 TLS（rustls + tokio-rustls，不使用 `axum-server`）**：同时设置
  `--tls-cert <pem>`（证书链）与 `--tls-key <pem>`（私钥），或 TOML 中的
  `tls_cert_path`/`tls_key_path`，或 `FAST_RELAY_TLS_CERT`/`FAST_RELAY_TLS_KEY` 后，
  `RelayListener` 会对每个接入流执行 `tokio_rustls::TlsAcceptor` 握手，并将对外 URL
  切换为 `https://` 与 `wss://`。两个参数必须同时设置；未设置时保持明文。
  `tls::init_crypto_provider`（以及 SDK 等价实现）在创建 TLS 监听器/客户端前一次性
  安装 `aws_lc_rs` rustls provider。SDK/CLI 客户端支持 webpki roots 以及自定义根 CA
  PEM（`ca_cert_pem` / `--ca-cert`），用于私有 CA 的 HTTPS resolve 与 WSS splice；
  combined 内部 HTTP 客户端也会信任已配置的证书链。
- **CORS 与可选控制台托管**：`--cors-origin <origin>`（可重复、逗号分隔；环境变量
  `FAST_RELAY_CORS_ORIGIN`；TOML `cors_origin`）允许显式浏览器 origin 调用
  `/v1/admin/*`、`/healthz`、`/metrics`、`/v1/jwks.json`；拒绝通配符 `*`，默认关闭
  CORS。`--ui-dir <path>`（环境变量 `FAST_RELAY_UI_DIR`；TOML `ui_dir`）可将预构建的
  `console-web/dist` 挂载到 `/ui` 并将 `/` 重定向到 `/ui`；目录或 `index.html` 缺失时
  启动即失败，未设置时不挂载任何 UI 路由。
- **认证前 HTTP 加固**：`governor` 中间件在认证与请求体解析之前执行，使用全局与按 IP
  令牌桶（默认全局 10,000/s、突发 20,000；按 IP 500/s、突发 1,000；可通过 TOML/CLI
  配置），超限返回 HTTP `429` JSON `{"error":"rate_limited","message":...}`，并递增
  `fast_relay_rate_limited_total{scope=...}`。`tower-http` 层提供
  `RequestBodyLimitLayer`（默认 1 MiB，超限 `413`）、`TimeoutLayer`（默认 30 秒，
  `408`）与用于请求追踪的 `TraceLayer`。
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
| `director_ui`（`crates/relay-core/tests/director_ui.rs`） | `--ui-dir` 静态控制台路由、默认不挂载 UI、可配置 CORS/预检并拒绝通配符、非法 UI 目录校验、管理员 Cell 指标代理 | `/` 重定向到 `/ui`；HTML/JS/CSS 返回预期 Content-Type、支持 SPA 回退与路径穿越 `404`；未设置时不挂载 UI 路由；CORS 头仅对允许 origin（包括 Electron 桌面 scheme）输出且 `OPTIONS` 预检返回 `204`、拒绝 `*`；非法 `ui_dir` 启动失败；指标代理拒绝未认证（`401`）、转发 Cell Prometheus 文本（`200`）、未知 Cell 返回 `404`。 |
| `cli_cors_ui`（`crates/relay-cli/tests/cli_cors_ui.rs`） | 编译生成的 `fast-relay serve` CLI/TOML/环境变量配置 | `--cors-origin` / `--ui-dir` 参数、TOML `ui_dir` 与 `FAST_RELAY_CORS_ORIGIN` 环境变量可正确配置 CORS 响应与 `/ui` 托管。 |
| `cli_serve_token_status_revoke_drain`（`crates/relay-cli/tests/cli_admin_smoke.rs`）、`cli_expose_and_dial_roundtrip`（`crates/relay-cli/tests/cli_expose_dial_smoke.rs`）、`cli_expose_dial_mux_carries_many_connections_over_one_splice`（`crates/relay-cli/tests/cli_expose_dial_mux.rs`） | 编译生成的 `fast-relay` 二进制 | 令牌签发、`serve` 健康检查、`status`、`revoke`、`cell drain`、`expose`、`dial` 真实 TCP echo 往返；配额为 1 时 16 条并发约 50 KiB 本地 TCP 连接通过默认 mux 单 splice 成功（`fast_relay_splices 1`）。 |
| 单元测试 | `relay-proto`、`relay-store`、`relay-core`、`relay-sdk` | 帧序列化、标识符校验、SQLite 版本化迁移/粘性路由/reaper/吊销、认证/JWKS 缓存、Prometheus 指标渲染、Noise XX 往返/篡改/重放/公钥固定不匹配/超长与握手元数据绑定、mux 帧边界/畸形帧拒绝、窗口流控、半关闭、Reset/会话错误、流数量限制。 |

CI 的纯 Rust `rust` job 不安装 Node，运行 `cargo fmt --all -- --check`、
`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`；
`cargo-deny` job 运行 `cargo deny check advisories bans licenses sources`；独立的
`console` job 使用公共 registry lockfile 安装依赖，运行
`npm ci --prefix console-web && npm --prefix console-web run build`，并以
`ELECTRON_SKIP_BINARY_DOWNLOAD=1 npm ci --prefix console-desktop` 与
`npm --prefix console-desktop run build`（TypeScript 编译）完成桌面端检查。

## 10. 已知限制与路线图

- **客户端身份与公钥分发**：Noise XX 认证 host 的持久化 X25519 静态公钥，dialer 可
  通过 `--host-pubkey` 固定（未固定时采用首次信任 TOFU）。目前没有客户端静态身份或
  host 侧客户端公钥固定，host 公钥需要带外分发/固定；密钥轮换与 PKI 集成属于未来
  工作。
- **PostgreSQL store**：在 PostgreSQL 上实现 `RelayStore`，以支持多区域 Director
  高可用；SQLite 目前是单节点。
- **令牌签发 API**：运维令牌目前基于签名密钥离线签发（`token issue`）；在线
  OIDC/团队集成的签发服务不在 MVP 范围内。
- **高级路由与限流**：健康状态基于心跳超时；主动探测、加权/地域路由、按令牌限流以及
  分布式限流属于未来工作（已存在认证前按 IP/全局的 `governor` 限流）。
- **负载分帧**：`mux_v1` 已提供带 32 KiB 分帧与每流流控的多路复用字节流，但流读取
  仍是字节流语义；需要精确消息边界的协议仍需在应用层自行编码消息帧。
