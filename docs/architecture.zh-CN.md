[English](./architecture.md) | 简体中文

# fast-relay 架构

本文档说明 fast-relay 的构成：各个角色、每种凭证能打开什么、线上的流程、存了什么，以及
哪些东西是有界的。代码是唯一事实来源；文中的模块名指向具体实现。

## 1. 角色与拓扑

| 角色 | 职责 | 持有的状态 |
|---|---|---|
| **Director** | 放置 Host、签发 lease、记录吊销与 drain、回应运维请求。 | 自身没有状态，全部在数据库里。 |
| **Cell** | 让 Host 入座、接纳 Dialer、在两者之间转发密文。 | 内存中的 seat 与 splice。没有密钥，不连数据库。 |
| **Host**（`HostAgent`） | 保持到 Cell 的 Control 连接，加入 Cell 通知的 splice。 | 自己的 X25519 身份和一个 `host_base` token。 |
| **Dialer**（`ClientDialer`） | 向 Director 解析 endpoint，在它指定的 Cell 上打开 splice。 | 一个 `client_connect` token，最好还有 Host 的公钥。 |

```mermaid
%%{init: {"flowchart": {"curve": "step"}}}%%
flowchart LR
    subgraph control [控制面]
        DA[Director A]
        DB[Director B]
        PG[(PostgreSQL)]
        DA --> PG
        DB --> PG
    end
    subgraph data [数据面]
        C1[Cell 1]
        C2[Cell 2]
    end
    H[Host] -->|assign| DA
    D[Dialer] -->|resolve| DB
    C1 -->|心跳、校验| DA
    C2 -->|心跳、校验| DB
    DA -.->|revoke、drain| C1
    DB -.->|revoke、drain| C2
    H ==>|control、splice| C1
    D ==>|splice| C1
    classDef node fill:#D8DEE9,stroke:#7B8794,color:#2E3440
    classDef store fill:#E5D9C9,stroke:#A3917B,color:#2E3440
    class DA,DB,C1,C2,H,D node
    class PG store
```

**combined** 节点在一个进程里运行一个 Director 和一个 Cell，使用 SQLite，两者之间是函数调用。
**director** 与 **cell** 角色把它们分开运行。Director 无状态、双活：任意多个 Director 共用
一个 PostgreSQL 数据库、一把签名密钥和一个内部密钥。

## 2. Crate

| Crate | 模块 |
|---|---|
| `relay-proto` | `claims`（token scope）、`protocol`（HTTP 与 Control DTO）、`e2ee` 与 `mux`（帧）、`host_proof`（transcript）、`seat`（seat feed）、`ticket`、`ts_export`。只有数据与纯校验。 |
| `relay-store` | `txn`（事务执行器）、`dialect` + `engine`（规则只实现一次，建立在 SQL 原语之上）、`postgres`、`sqlite`、`seat` 与 `admission`（纯规划函数）、`url`。 |
| `relay-core` | `auth`（签发、密钥跟随）、`control_auth`（seat 授权随时间的变化）、`cell`（`control`、`splice`）、`director`（`admin`、`pairing`）、`forwarder`、`tls`、`rate_limit`、`ingress`、`readiness`、`config`、`metrics`、`server`。 |
| `relay-sdk` | `host`、`client`、`profile`（已配对设备配置与滚动 resume）、`reconnect`（重连节奏与终止判定）、`proof`、`e2ee`、`transport`、`mux`、`tunnel`。 |
| `relay-cli` | `args`、`serve`、`admin`、`pairing`、`tunnel`。 |

## 3. 凭证

每个 token 都是 ES256 JWT，包含 `iss`、`sub`、`iat`、`exp`、`jti` 与 `scope`。scope 是带标签的
和类型；凭证绑定的内容放在各自的变体里，因此不可能靠检查某个可选字段把一种凭证当成另一种。

| Scope | 签发方 | 接受方 | 绑定 |
|---|---|---|---|
| `client_connect { endpoint }` | `token issue --scope client` | `POST /v1/resolve` | endpoint |
| `host_base { endpoint }` | `token issue --scope host-base`（默认 30 天） | `POST /v1/assign`；Cell 的 Control 端点 | endpoint；可按 `jti` 吊销 |
| `host_assigned { endpoint, cell_id, route_epoch }` | `POST /v1/assign` | 该 Cell 的 Control 端点 | endpoint、Cell、epoch |
| `dialer_lease { lease_id, endpoint, cell_id, route_epoch }` | `POST /v1/resolve` | 该 Cell 的 splice 端点 | lease、endpoint、Cell、epoch |
| `admin` | `token issue --scope admin` | 管理端点 | — |

由类型直接得出的规则：

- `/v1/assign` 只接受 `host_base`。`host_assigned` 票据会放在请求头里发给 Cell；它永远
  换不到另一张票据。
- 发给别的 Cell 的票据或 lease 会被拒绝（`wrong_cell`），epoch 不同的则是过期（`409`）。
- token 从 `exp` 所指的那一秒起即视为过期。

**密钥。** Director 用一把密钥签名，同时接受 `verify_key_paths` 里列出的密钥，密钥轮换就是
这样做的。`GET /v1/jwks.json` 发布密钥集，签名密钥排在最前。已配置的密钥文件缺失或为空
是错误；只有未配置密钥的单机节点才会生成一把，只生成一次，权限仅属主可读。Cell 跟随已发布
的密钥集（`JwksVerifier`）：

- `Unloaded`（从未拉取成功）：用很短、逐次翻倍的间隔重试（`jwks_initial_backoff_*`），
  所以先于 Director 启动的 Cell 在 Director 开始应答后几乎立刻就绪。
- `Loaded`：后台刷新；拉取失败后等待 `jwks_retry_cooldown_ms`。缓存的密钥集自最后一次
  成功拉取起最多信任 `jwks_max_stale_ms`；它必须覆盖 `jwks_refresh_interval_ms` 加上
  `jwks_request_timeout_ms`，否则即使 Director 应答了每一次刷新，Cell 也会在每次刷新前
  过期并变为未就绪。
- token 的密钥不在 Director 确实返回过的密钥集里时被拒绝（`unknown_key`）。拿不到新密钥集时
  token **不被判定**（`keys_unavailable`，503）：调用方应重试，而不是丢弃凭证。
- 不是格式正确、非空的 ES256 密钥集的应答，永远不会替换最后一份可用的密钥集。并发的校验
  共用一次拉取。

**设备配对与滚动 resume。** 在 JWT 核心之前，设备可以用一次性邀请码配对一次，此后无需
操作员再次签发 token，即可换取短时效的作用域 JWT。`POST /v1/pair/redeem` 消费 Host 或
Client 邀请码，返回设备记录、版本为 1 的初始 resume 密钥以及一个短时效 JWT。
`POST /v1/pair/refresh` 只接受 `device_id` 与 resume 密钥（绝不接受 JWT），返回新的
JWT；只要 Store 轮换了 current 密钥或通过 grace 密钥恢复，应答还会携带新的 resume 密钥
与版本。已配对的 Host 可以为自己的 endpoint 签发 Client 邀请码
（`POST /v1/pair/invites`）；操作员通过 `POST/GET /v1/admin/pair/invites`、
`GET /v1/admin/devices` 与 `POST /v1/admin/devices/{device_id}/revoke` 管理邀请码与
设备。Store 的 `pairing_invites`、`endpoint_hosts` 与 `paired_devices` 表只保存邀请码
与 resume 密钥的 SHA-256 哈希，从不保存 JWT 或明文密钥。出示超过宽限窗口的已退役密钥会
得到 `401`，且不会修改或吊销设备。客户端与 SDK 在本地配置
（`~/.fast-relay/profiles/<name>.json`，权限 `0600`）中保存 current resume 密钥以及
换取它时出示的 fallback 密钥；遇到 `401` 时用 fallback 重试，且绝不采纳更低或相同的
版本。`expose` 与 `dial` 的 `--profile <name>` 启用自动续期；`--token` 保持原样可用。

## 4. Host 入座

### 4.1 放置（`POST /v1/assign`）

使用 Director 的 Host 先询问该去哪里。Director 在一个事务里锁住该 endpoint 的 epoch 行，
保留当前路由或挑选一个 Cell，并记录一条票据 lease。

- 路由是**粘性**的。续期（`reconnect: false`）总是返回当前的 Cell 与 epoch。重连时只要
  该 Cell 存活且未在 drain，也保持不变；否则 Host 被移走，epoch 恰好加一。
- 候选是健康、就绪、未 drain 且准入该 Host（§7.3）的 Cell，并且低于 `max_hosts` 与容量。
  Cell 上的 Host 数由路由计数得出，并在写入路由之前、在所选 Cell 的安置锁之下重新计数，
  因此同时进行的不同 Host 的安置不会让它超过 `max_hosts`。
  已分配 Host 最少的优先，其次是负载最低的，最后用 rendezvous 哈希决定，因此空闲 Host
  会分散开，而不是堆在第一个 Cell 上。
- 没有可准入的 Cell 或全部已满时返回 `503` 与 `Retry-After`：Host 绝不会把它当作对自己
  凭证的判定。
- epoch 只增不减：取持久化的行与任何 Cell 为某个 seat 上报过的 epoch 中的最大值，再加一。

### 4.2 Control 握手（`GET /v1/control`）

```mermaid
%%{init: {"sequence": {"mirrorActors": false}}}%%
sequenceDiagram
    participant H as Host
    participant C as Cell
    H->>C: 携带 token 升级（host_base 或 host_assigned）
    H->>C: Hello { endpoint, host_public_key, previous_generation }
    C->>H: HostChallenge { origin, cell, nonce, 有效期, Noise NK 消息 1 }
    H->>C: HostChallengeAck { Noise NK 消息 2 }
    C->>H: HelloAck { generation, auth_expires_at }
    C-->>H: OpenSplice { splice_id, conn_ticket, generation }
    H-->>C: AuthRefresh { token }
    C-->>H: AuthRefreshAck { outcome, auth_expires_at, state }
```

Cell 针对 Host 宣称的公钥发起一次 Noise `NK` 交换。prologue 是一段带长度前缀的 transcript，
包含 Cell 的 origin 与 id、一个 nonce、challenge id 与有效期、token 的 subject、endpoint、
Host 公钥、路由 epoch，以及被替换的 generation（`HostProofTranscript`）。只有持有该密钥、
并且看到同一份 transcript 的一方，才能给出 Cell 接受的应答。

- Host 用**自己拨打的** origin 构造 transcript，拒绝声称另一个 origin、或落在 ±30 秒时钟窗口
  之外的 challenge。中继转发别的 Cell 的 challenge 得不到可用的应答。这就是 Cell 的
  `advertise_url` 必须等于 Host 实际连接的 URL 的原因。
- 证明通过之前，seat 当前持有者的任何状态都不会改变。握手失败或被放弃时，已入座的 Host
  继续服务。
- 通过证明的 Host 顶替之前的持有者，后者被以 `4009` 关闭；仍在等待被顶替连接的 Dialer 会被
  关闭，而不是悬挂。每个 seat 得到一个新的 **generation**。
- Host 在握手期间关闭连接的原因只从固定集合里计数（`clock_skew`、`origin_mismatch`、
  `proof_refused`、`other`），原文从不记录。
- 直接出示的 `host_base` token 在升级前会向 Director 核对是否已被吊销。

### 4.3 Seat feed 与隔离

Cell 在心跳里把自己承载的 Host 以 **seat feed** 的形式告诉 Director：一个游标
（`incarnation`、`seq`），加上完整快照或自游标以来的变更。incarnation 变了或序号出现空洞时，
Director 会要求一份快照；超过一页的快照以后续的 join 变更继续发送。seat 变化会触发一次提前
的心跳，所以 Host 入座后几毫秒内 Dialer 就能解析到它。

当 Host 以更高的 epoch 在新 Cell 入座后，Director 在旧 Cell 下一次心跳的应答里指出哪个 seat
已被**隔离**，旧 Cell 以 `4409` 关闭它。停止心跳的 Cell 上的 seat 属于无法核实，绝不假定
已消失；超过 `dead_cell_retention_ms` 后才被移除。

### 4.4 授权随时间的变化（`control_auth`）

seat 的授权来自打开它的那张凭证。

| 阶段 | 时间 | 效果 |
|---|---|---|
| Active | 直到凭证过期 | 可以开始新的 splice |
| Drain-only | 过期后的 `expired_auth_grace_ms` 内 | 已有 splice 继续，不再开始新的 |
| Closed | 宽限期之后 | Control 以 `4401` 关闭 |

Host 用 `AuthRefresh` 原地续期。token 必须绑定同一个 subject、endpoint 与 epoch；否则 seat
立即关闭。重放同一次续期不改变任何东西，更旧的 token 也不会缩短 seat。如果 Cell 因为拿不到
校验密钥而无法判定一次续期，seat 会在宽限期之后被**保留**：每张凭证只保留一次，最长
`keys_unavailable_grace_ms`（再减去一个随机量），这样密钥故障不会让所有 Host 在同一瞬间重连。

SDK 的 Host 在票据寿命过去约三分之二时向 Director 续期（`reconnect: false`），并把新票据
带内发送；它从不为了续期而重连。

### 4.5 Host 何时迁移（`reconnect`）

Host 每隔 `ping_interval` 发送一次 ping，并记录最后一次收到任何帧的时间。超过
`control_silence_timeout` 没有收到帧就认为 seat 已丢失，这是发现“Cell 没关连接就消失了”
的唯一办法。

| 发生了什么 | agent 的处理 |
|---|---|
| Director 拒绝 Host 自己的凭证（401/403） | 停止：`TerminationReason::CredentialRefused` |
| 固定配置的 Cell 拒绝 Host 自己的凭证 | 停止，原因同上 |
| Director 选定的 Cell 拒绝它的票据 | 重新询问 Director（分散 ≤ 2 秒） |
| Drain（`Drain` 消息、`4002`、503 `cell_draining`） | 迁移；旧连接保留到它的 splice 结束（分散 ≤ 10 秒） |
| 被顶替（`4009`） | 至少等 30 秒：同一 endpoint 上的两个 Host 不会循环互相顶替 |
| 静默、传输错误、`4408`、`4409`、5xx | 重连（分散 ≤ 3 秒） |

等待时间带抖动并逐步退避，上限五分钟；只有存活满一分钟的连接才会重置退避。`Retry-After`
是下限，后续失败不能把它缩短，抖动加在它之上。`HostHandle::wait_terminated()` 返回终止原因，
除关闭之外的任何原因都会让 `fast-relay expose` 以非零码退出。

## 5. 连到 Host

### 5.1 解析（`POST /v1/resolve`）

Director 找到 endpoint 的路由与 seat，签发一个绑定 lease、endpoint、Cell 与 epoch 的
`dialer_lease` token（`lease_ttl_secs`），并记录这条 lease。未知 endpoint 返回 `404`；
Host 离线或其 Cell 不在服务时返回 `503` 与 `Retry-After`。

### 5.2 Splice 生命周期（`cell::splice`）

```mermaid
%%{init: {"flowchart": {"curve": "step"}}}%%
flowchart LR
    A[校验 lease token] --> B[占用槽位]
    B --> C[Director 校验 lease]
    C --> D[升级]
    D --> E[向 Host 发 OpenSplice]
    E --> F[Host 凭票据加入]
    F --> G[转发密文]
    classDef step fill:#D8DEE9,stroke:#7B8794,color:#2E3440
    class A,B,C,D,E,F,G step
```

- **先占槽位，且槽位有所有者。** `reserve` 在向 Director 校验 lease 之前就占用 endpoint 级
  与 Cell 级的槽位，所以与校验竞争的吊销能找到这条 splice。槽位是一个 `SpliceSlotGuard`；
  在任何路径上丢弃它都会归还槽位：lease 被拒、升级被拒或中断、handler 被取消、Host 始终
  没有加入、Host 被顶替或离开、吊销、drain，或 splice 正常结束。
- **加入需要一次性票据。** `OpenSplice` 携带随机的 `conn_ticket` 与 seat generation。Host
  在 `/v1/splice/host` 上把两者放进请求头；票据以常数时间比较，只能用一次，而且只有在发送它
  的 Control 连接仍然是该 seat 时才有效。加入 splice 永远不依赖某个 JWT 的有效期。
- **早到的数据。** Dialer 在 Host 加入之前发送的内容按顺序暂存，上限为单方向的字节窗口，
  Host 加入后最先送达。
- **关闭码透传。** 对端的正常关闭与应用层关闭码原样到达另一端。

### 5.3 转发与背压（`forwarder`）

每个方向把帧读进有界队列（`splice_queue_frames`、`splice_queue_bytes`），再写到另一端。
接收方慢时队列填满，源端就不再被读取，由 TCP 向发送方施加背压。一帧可以使用的时间按
`splice_min_drain_bytes_per_sec` 与它的大小计算，且不少于 `splice_wedged_timeout_ms`：
慢链路上的大帧没有问题，停住的链路会以 `4429` 关闭。进程级的 `ProcessQueuedByteBudget`
（`process_queued_bytes`）限制所有 splice 合计的排队字节；超过后关闭 splice，而不是让进程
无限增长。

### 5.4 端到端加密（`relay-sdk::e2ee`）

Dialer 与 Host 通过 splice 运行 Noise `XX`（`Noise_XX_25519_ChaChaPoly_SHA256`）。prologue
与握手 payload 绑定协议版本、成帧模式与 splice id，所以握手不能被挪到另一条 splice 上，
模式标签也不能被改写。Host 的静态密钥就是它的持久身份；固定了公钥的 Dialer 拒绝任何其他
密钥（`HostKeyMismatch`）。握手之后每个方向是一串不超过 32 KiB 的 AEAD 记录；被篡改、重放
或乱序的记录无法解开。Cell 从不持有密钥。

### 5.5 多路复用（`mux_v1`）

在加密记录内部，`Open`、`Data`、`Fin`、`Reset`、`WindowUpdate` 与 `GoAway` 帧承载由 Dialer
打开的逻辑流。每条流有 256 KiB 的窗口，可以单方向关闭而另一方向继续，也可以单独 reset 而
不影响其他流。超出窗口发送的一方会失去那条流；破坏协议的帧会结束整个会话。raw splice 没有
半关闭：任意一方结束时，已发送的数据送达后，两个方向一起结束。

## 6. 吊销

`POST /v1/admin/revoke` 指定一个 endpoint 或一个 lease。

1. 吊销先提交到数据库。此后该 lease 在任何地方都被拒绝。
2. Director 推送给所有健康的 Cell，同时最多 `revoke_concurrency` 个，每个推送受
   `revoke_cell_timeout_ms` 限制。推送与请求的生命周期脱钩：请求最迟在
   `revoke_budget_ms` 后返回，并列出尚未确认的 Cell（`unconfirmed_cells`），其中包括
   所有不健康、因而没有被推送的 Cell。
3. 每次心跳都携带 Cell 正在运行的一批 lease。应答里指出其中已被吊销的，Cell 随即关闭它们
   （`4001`）。因此丢失的推送会在几次心跳内被补上。“已吊销”与“只是过期”被区分开，lease
   已过期但仍在运行的长连接不会被误杀。只要 lease 行还在，结论就从行上读取。endpoint
   级吊销也会结束 lease 已过期或行已不存在的 splice；只有对这些才比较签发时间与吊销时间，
   因为两者由不同 Director 的时钟打戳，对吊销前后片刻内签发的 lease 说明不了先后。

吊销 endpoint 会结束它的 splice 与 lease，但 Host 仍然在座。`POST /v1/admin/tokens/revoke`
按 `jti` 吊销 `host_base` 凭证：Director 在 `/v1/assign` 拒绝它，Cell 在它被直接出示或用于
续期时进行核对。吊销记录保留 `revocation_retention_ms`，用来判断它们的 lease 行也随之保留。

## 7. Drain、就绪与准入

### 7.1 Drain

`POST /v1/admin/cells/{id}/drain`（可选 `grace_ms`，否则使用 `drain_default_grace_ms`，
后者未设置表示“没有截止时间”）会写入数据库、推送给 Cell，并在每次心跳应答中重复。

- 正在 drain 的 Cell 拒绝新的 Host 与 Dialer（`503 cell_draining`），且不就绪。Director
  不再向它放置任何东西，也不再把任何解析指向它。
- 它上面的 Host 收到通知（`Drain`）后迁移；它们承载的 splice 继续运行。
- 到截止时间时，剩余的 splice 以 `4002` 关闭，seat 也被关闭。
- 每次 drain 与 undrain 都是一个新的 **drain generation**：在记录该决定的同一条语句里递增，
  并随推送和每次心跳应答一起下发。两条路径送达的顺序不确定：undrain 之前发出的心跳，其应答
  可能在 undrain 推送之后才到。Cell 会丢弃比当前生效决定更旧的决定，因此已解除的 drain 不会被
  再次执行，刚下达的 drain 也不会被过期的应答解除。同一个决定到达两次不产生任何变化。
  （Cell 启动时 generation 为 0，第一次心跳后采用 Director 的值。）
- 截止定时器是一个取消令牌，与 drain 状态在同一把锁内替换，所以推送与心跳同时到达时不会
  留下过期的定时器，也不会丢失截止时间。`undrain` 会取消它。
- drain 的应答只统计 splice lease；Host 的 control 票据不是 splice。

### 7.2 就绪

`/healthz` 表示进程活着。`/readyz` 表示它能完成自己的工作：Director 的存储能应答 ping；
Cell 持有可用的校验密钥且没有在 drain。Director 的探测同一时刻只运行一个，受
`readiness_timeout_ms` 限制；期间到达的调用方共用它的结论，结论在探测**结束**时打时间戳，
并在 `readiness_cache_ms` 内复用。数据库故障期间的二十个探测只花费一次短 ping，而不是
连续二十次连接池超时。

### 7.3 准入状态

每个 Cell 处于 `general`（接受任何 Host）、`existing_only`（保留已有的 Host，不接新的）或
`migration_only`（只接从别的 Cell 迁来的 Host）。运维通过对自己读到的 generation 与成员
指纹做 compare-and-set 来整体修改成员（`/v1/admin/admission`），并以幂等的 attempt id 为键。
已退役的 Cell 不会被之后的修改重新开放。

## 8. 存储（`relay-store`）

表：`cells`、`seats`、`route_epochs`、`routes`、`leases`、`revocations`、`revoked_tokens`、
`admission_selector`、`admission_intents`、`pairing_invites`、`endpoint_hosts`、
`paired_devices`。两个后端的迁移都由 `sqlx::migrate!` 应用（配对新增
`0002_pairing.sql`）。

规则只在 `engine` 里写一次，建立在 `Dialect` 的 SQL 原语之上。PostgreSQL 与 SQLite 各自实现
这些原语；一套契约测试把每条规则在两个后端上各跑一遍。

**事务执行器（`txn`）。** 每条规则都经过同一个执行器：

- 序列化失败、死锁或锁超时会重试整个事务，次数有上限。过期的缓存执行计划同样处理。
- 丢失的应答（超时、连接断开）会让事务**中毒**：之后不会提交任何东西，即使代码捕获了错误
  继续往下走；连接会被销毁而不是复用。丢失的 `COMMIT` 应答属于结果未知：不回滚，也不重试。
- after-commit 钩子只在真正提交之后运行一次；被重试的那次尝试注册的钩子会被丢弃。

**加锁。** endpoint 级的互斥就是它的 `route_epochs` 行；行按主键顺序加锁。一次心跳的语句数
是固定的，与 endpoint 数量无关（用 `unnest` 做集合操作）。维护任务先取 advisory lock，
所以同一时刻只有一个 Director 在运行它；遇到被心跳持有的行会跳过，而不是等待。

**维护**会移除离开超过 `dead_cell_retention_ms` 的 Cell 的放置记录、超过保留期的吊销记录，
以及不再被任何保留中的吊销用来判断的过期 lease。

## 9. 配置

`ServerConfig` 只声明一次（`config_schema!`）：每个配置项有类型、默认值和一行说明，TOML 层、
环境变量层、命令行参数与 `config.example.toml` 都由它派生。各层按默认值、文件、环境变量、
命令行的顺序叠加，结果再整体校验（`validate`）：每个取值范围，以及某个角色无法满足的组合。

- `combined` 不能指定 `director_url`。
- `director` 需要 `internal_secret`，且不带任何流量相关的配置。
- `cell` 需要 `director_url` 与 `internal_secret`，不持有存储和密钥。
- 使用 PostgreSQL 时必须显式指定 `signing_key_path` 与 `internal_secret`：各自生成密钥的
  Director 会互相拒绝对方签发的 token。
- scheme 未知的数据库 URL 是错误，绝不会被当作文件路径。凡是显示 URL 的地方，密码都被遮蔽。

## 10. 边界

- **TLS（`tls`）。** accept 循环只做 TCP accept。每个握手在自己的任务里运行，受
  `tls_handshake_timeout_ms` 限制，同时最多 `max_tls_handshakes` 个，完成后把连接交给服务。
- **限流（`rate_limit`）。** 认证之前有全局与按地址的两个令牌桶。健康、就绪、指标、密钥与
  Cell 到 Director 的调用不受限。客户端地址来自通过校验的 ingress 头，或者经
  `trusted_proxies` 从右往左读取的 `X-Forwarded-For`。
- **Ingress 头（`ingress`）。** 终结 TLS 的前置可以添加
  `x-fast-relay-ingress: v1 <name> <origin> <client-ip> <unix-seconds> <hmac>`，用
  `ingress_secrets` 中的密钥签名。只有 MAC 在两分钟内校验通过时才被信任；否则请求的处理方式
  与没有这个头时完全一样。
- **限制。** 普通请求受 `max_request_body_bytes` 限制，心跳受 `heartbeat_body_bytes` 限制，
  每个 splice 帧 32 KiB 加认证标签，每条 Control 消息 64 KiB，另有
  `max_splices_per_endpoint`、`cell_capacity`、`cell_max_hosts`，以及每次心跳最多 2000 个
  seat 与 2000 个 lease。
- **CORS 与 UI。** `cors_origins` 是显式白名单，不允许通配符。`ui_dir` 在 `/ui` 提供构建好的
  控制台，附带内容安全策略、`X-Frame-Options: DENY`、`nosniff`，带哈希的资源使用不可变缓存。

## 11. 可观测性

`GET /metrics`（OpenMetrics）。Gauge：`fast_relay_controls`、`fast_relay_splices`、
`fast_relay_splice_queued_bytes`。Counter：`splices_created`、`splice_bytes_relayed`、
`splice_ends{kind}`、`revocations`、`kicked_splices`、`revoke_unconfirmed_cells`、`resolve`、
`assigns{kind}`、`heartbeats`、`drains`、`host_timeouts`、`rate_limited{kind}`、
`tls_handshakes{kind}`、`control_handshakes{kind}`、`control_auth_expiry{kind}`，以及直方图
`resolve_duration_seconds`。所有标签值都来自固定集合。Director 通过
`/v1/admin/cells/{id}/metrics` 把 Cell 的指标代理给运维。

请求日志是每个请求一个 span；5xx 应答不会再被作为错误重复记录一次。后台任务在开始失败与
恢复时各记录一次，而不是每次尝试都记录。

## 12. 设计的限制

- 不固定 Host 公钥的 Dialer 等于信任中继。
- Director 之间会比较彼此写入的心跳时间；它们的时钟偏差必须远小于 `cell_timeout_ms`。
- Director 知道每个 Cell 的活跃 splice 数，但不知道每个 lease 的。控制台里按 lease 标注的
  “活跃”是根据路由与 Cell 的计数推断出来的。
- raw splice 不能半关闭。需要半关闭的协议请使用 `mux_v1`。
- 控制协议 2 及其 token 格式与更早的构建不互通；见 README 中的升级说明。

## 13. 形式化模型

`spec/tla/` 里是安置与隔离、Cell 撤离、吊销、准入选择器、密钥跟随器，以及用一次性邀请码
配对设备并滚动 resume 密钥的 TLA+ 模型，对照上文提到的函数写成，并在 CI 中由 TLC 检查。
它的 README 把每个模型对应到代码，列出每个模型证明了什么、假设了什么，并指出把代码
约束到模型上的测试。
