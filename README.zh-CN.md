[English](./README.md) | 简体中文

# fast-relay

基于 Rust 的零入站、端到端加密盲中继控制面与数据面。

`fast-relay` 让私有服务（**host**）无需在宿主机网络上开放任何监听端口，即可暴露本地
TCP 目标。host 主动向外拨号连接到中继 **Cell**，客户端向 **Director** 申请短期
lease，Cell 将两条 WebSocket 连接拼接转发，但始终只能看到密文帧。每次拼接的端到端
加密（E2EE）密钥由 host 与客户端直接协商。

- **host 零入站**：host 只建立出站 WebSocket 连接。
- **盲中继**：完成一小段 JSON 握手后，Cell 只转发
  Noise XX（`Noise_XX_25519_ChaChaPoly_SHA256`）密文记录，从不持有数据面密钥或明文。
- **带身份固定（pinning）的认证 E2EE**：host 在 Noise XX 握手中使用持久化的
  X25519 静态身份证明自身；dialer 可通过 `--host-pubkey` 固定期望的 host 公钥，
  公钥不匹配时以 `HostKeyMismatch` 拒绝被中间人劫持的 Cell。
- **单 Splice 多路复用（`mux_v1`）**：一条 E2EE splice 可承载多条并发逻辑 TCP 流，
  每条流拥有独立流控、半关闭与按流 Reset。旧的 raw 单流客户端会自动协商回 `raw`，
  Cell 对流与多路复用帧仍然完全无感知。
- **能力安全**：ES256（P-256）JWT 绑定单个 scope 和单个 endpoint；短期 lease 绑定
  单个 Cell 与路由 epoch；支持实时吊销、drain/undrain 与配额限制。
- **Active-active 高可用控制面**：无状态 Director 位于单一负载均衡 URL 之后，共享
  PostgreSQL 状态与同一个 ES256 签名密钥；Host 通过 `POST /v1/assign` 动态分配
  Cell，使用 `route_epoch` 严格隔离旧路由（`409 epoch_stale`），多密钥 JWKS 轮换
  支持有界 stale-if-error，drain 状态先持久化再推送 Cell，所有角色提供 `/readyz`。
- **运维级 Director 控制台**：内嵌深色 NOC 控制台（`/` 重定向到 `/ui`），包含实时可
  交互 SVG 拓扑（`Director → Cells → Endpoints → Active Splices`）、KPI 指标条、
  高密度 Cells / Routes / Active Leases 表格（支持 `/` 过滤与行内 `DRAIN`/`REVOKE`）、
  带两步确认与实时结果卡片的右侧 Node Inspector、毫秒级 diff 的 Live Event Feed、
  Prometheus 趋势/解析指标/原始文本视图、Admin API Playground，以及 `⌘K` 模糊命令
  面板与键盘快捷键。
- **类型化协议绑定**：通过 `ts-rs` v11 将 Director/协议 DTO 导出到
  `web/src/generated/`（`fast-relay generate-ts --out web/src/generated`）；测试套件
  包含生成绑定漂移检查与内嵌 UI/代理集成测试。
- **边界加固**：认证前的 `governor` 全局限流与按 IP 限流、HTTP 请求体大小与请求
  超时限制、WebSocket 帧大小上限、host Control 空闲超时自动清理，以及可选的基于
  rustls 的原生 TLS（HTTPS + WSS）。
- **弹性客户端与运维**：host Control 通道使用 `backon` 指数退避自动重连，mux splice
  使用有界重建；`tokio-util` 取消令牌与任务追踪实现优雅关闭；SQLite/PostgreSQL
  迁移通过 `sqlx::migrate!` 版本化管理；指标升级为官方 `prometheus-client`，支持
  标签与 resolve 延迟直方图。
- **Rust 工作区**：5 个 crate，edition 2024，Rust 1.96；SQLite 是默认单机存储，
  PostgreSQL 通过同一 object-safe `RelayStore` trait 支撑 active-active 多 Director
  高可用。
- **开箱即用**：`fast-relay` CLI（服务端、管理、令牌签发、host 代理、本地拨号器）、
  SDK、Prometheus 指标，以及使用真实 TCP/WebSocket 的端到端测试。

架构图、协议细节、状态机与威胁模型见
[docs/architecture.zh-CN.md](docs/architecture.zh-CN.md)。

## 工作区布局

| Crate | 路径 | 职责 |
| --- | --- | --- |
| `relay-proto` | `crates/relay-proto` | 线协议类型、能力声明（claims）、握手帧、二进制 mux 帧、ID、共享常量与校验。 |
| `relay-store` | `crates/relay-store` | `RelayStore` trait 与 SQLite（`migrations/`）、PostgreSQL（`postgres.rs`、`migrations_postgres/`）实现，管理 Cell、endpoint、粘性路由、路由 epoch、lease 与吊销记录。 |
| `relay-core` | `crates/relay-core` | Director 控制面、Cell 数据面、ES256 签发与 JWKS 校验、指标，以及 combined/director/cell 启动逻辑。 |
| `relay-sdk` | `crates/relay-sdk` | `HostAgent`、`ClientDialer`、`MuxSession`/`MuxStream`/`MuxTunnel`、Noise XX（`snow`）记录层与持久 host 身份/公钥固定、自动重连退避、WebSocket TLS/自定义 CA 配置。 |
| `relay-cli` | `crates/relay-cli` | `fast-relay` 二进制：`serve`、`status`、`revoke`、`cell drain`、`cell undrain`、`token issue`、`expose`、`dial`、`generate-ts`。 |

Director 控制台源码位于 `web/`（React 18 + Vite 5 + TypeScript），构建产物签入
`web/dist/` 并通过 `include_bytes!` 内嵌进二进制，因此纯 Rust 构建和测试无需
Node.js；修改前端后请运行 `npm --prefix web run build`（或 `just ui-build`）同步
产物。

## 快速开始（单进程 combined 模式）

环境要求：Rust 1.96.0（由 `rust-toolchain.toml` 固定），以及 `aws-lc-rs` 所需的
`cmake` 和 C 编译器。`jq` 可选（下方用于提取令牌）。

```sh
cargo build --release

# 终端 1：在 127.0.0.1:9000 启动 combined Director + Cell。
# ES256 签名密钥和 SQLite 数据库会创建在 .fast-relay/ 下。
fast-relay --data-dir .fast-relay serve --role combined --listen 127.0.0.1:9000

# 终端 2：从同一数据目录签发票据。
ADMIN_TOKEN=$(fast-relay --data-dir .fast-relay token issue \
  --scope admin --subject ops --ttl 3600 | jq -r .token)
HOST_TOKEN=$(fast-relay --data-dir .fast-relay token issue \
  --scope host --endpoint echo@dev --subject host-a --ttl 3600 | jq -r .token)
CLIENT_TOKEN=$(fast-relay --data-dir .fast-relay token issue \
  --scope client --endpoint echo@dev --subject client-a --ttl 3600 | jq -r .token)

# 将本地 TCP 服务（任意 echo/TCP 服务）暴露为 endpoint echo@dev。
# 该进程只发起出站连接，并自动同时支持 mux 与 raw 客户端
# （--max-streams 限制单条 mux splice 上的并发逻辑流数量）。
# expose 会把 host Noise 身份持久化到 <data-dir>/host-identity.key，并在注册
# 成功后向 stdout 打印 32 字节公钥的 64 位 hex。
fast-relay expose \
  --endpoint echo@dev \
  --target 127.0.0.1:8080 \
  --cell ws://127.0.0.1:9000 \
  --token "$HOST_TOKEN" \
  --max-streams 128

# 在另一个终端：本地监听 127.0.0.1:7000，并将所有本地 TCP 连接共享到同一条
# 按需建立的 mux_v1 E2EE splice（默认模式）。需要旧版每条连接一条 raw splice 时
# 可使用 --mode raw。
fast-relay --director http://127.0.0.1:9000 dial \
  --endpoint echo@dev \
  --listen 127.0.0.1:7000 \
  --token "$CLIENT_TOKEN" \
  --mode mux \
  --max-streams 128

# 本地使用：写入 127.0.0.1:7000 的所有内容都会由目标回显。
printf 'hello fast-relay\n' | nc 127.0.0.1 7000
```

如需固定 `expose` 打印的 host 身份，可向 `dial` 传入 64 位 hex 公钥
（`--host-pubkey <hex>`）；公钥不匹配会在任何应用数据转发前以 `HostKeyMismatch`
失败。

服务端提供 PEM 证书链与私钥即可启用原生 TLS；不信任公共 CA 的客户端可通过自定义
根 CA PEM 建立信任：

```sh
# 服务端：同一监听端口启用 HTTPS + WSS（参数或 FAST_RELAY_TLS_CERT/KEY）。
fast-relay --data-dir .fast-relay serve --role combined --listen 127.0.0.1:9000 \
  --tls-cert cert.pem --tls-key key.pem

# Host 与 dialer：信任私有 CA 并固定 host 公钥。
fast-relay expose --endpoint echo@dev --target 127.0.0.1:8080 \
  --cell wss://127.0.0.1:9000 --token "$HOST_TOKEN" \
  --identity-key .fast-relay/host-identity.key --ca-cert ca.pem

fast-relay --director https://127.0.0.1:9000 dial --endpoint echo@dev \
  --listen 127.0.0.1:7000 --token "$CLIENT_TOKEN" \
  --host-pubkey "$HOST_PUBKEY" --ca-cert ca.pem
```

服务运行期间的管理操作：

```sh
# 查看 Cell、路由、活跃 lease 与吊销计数。
fast-relay --director http://127.0.0.1:9000 --admin-token "$ADMIN_TOKEN" status

# 吊销一个 endpoint（或单个 --lease <lease-id>）。在途 splice 会立即被
# 以关闭码 4001 踢出，旧 lease 重连会被拒绝。
fast-relay --director http://127.0.0.1:9000 --admin-token "$ADMIN_TOKEN" \
  revoke --endpoint echo@dev --reason compromised

# Drain 一个 Cell：停止将新 splice 路由到它，并可选在宽限期后踢出
# 仍在途的 splice（关闭码 4002）。
fast-relay --director http://127.0.0.1:9000 --admin-token "$ADMIN_TOKEN" \
  cell drain cell-local --deadline-ms 5000
```

当服务通过 `--admin-secret` / `FAST_RELAY_ADMIN_SECRET` 启动时，管理接口也接受
`x-fast-relay-admin-secret` 请求头。

### Director 控制台 UI

二进制内嵌 Director 控制台，在 `/ui` 提供服务（访问 `/` 会重定向到 `/ui`）。可使
用管理密钥（`x-fast-relay-admin-secret`）或管理 JWT 登录；凭据仅保存在当前标签页的
浏览器 `sessionStorage` 中。

控制台延续深色 obsidian NOC 交互：顶部 KPI 指标条与可交互拓扑下方是三列高密度表格
（Cells、Routes、Active Leases），每列支持 `/` 过滤与行内 `DRAIN` / `REVOKE`。
点击任意表格行会同步高亮对应拓扑节点并打开右侧 Node Inspector；Drain / Revoke 采用
两步确认并展示实时 API 结果卡片。底部工作台可在三个标签间切换：

1. **Live Event Feed**：对比每次 `/v1/admin/status` 快照，流式展示毫秒时间戳的变化
   （`CELL ONLINE`、`HEARTBEAT`、`ROUTE ADD`、`LEASE ISSUED`、`LEASE REVOKED`、
   `API DRAIN`、`API REVOKE` 等），支持过滤与清空。
2. **Prometheus Trends**：保留 6 张滑动趋势图，并新增解析后的指标明细表与原始
   `/metrics` 文本视图。
3. **Admin API Playground**：记录最近发出的真实管理请求及 JSON 请求/响应体，便于排查
   与复制。

`⌘K` / `Ctrl+K` 打开模糊命令面板，可搜索 Cell、Endpoint、Lease 以及操作
（`drain <cell>`、`revoke <lease|endpoint>`、`refresh`、`toggle pause`）；`j`/`k`
移动选择，`d` 执行 drain，`r` 执行 revoke，`/` 聚焦过滤，`Esc` 关闭。分离模式下，
控制台通过仅限管理员的代理 `GET /v1/admin/cells/{cell_id}/metrics` 将 Director
`/metrics` 与各 Cell 指标聚合展示。

前端源码与生成绑定：

```sh
# 重新生成 ts-rs v11 TypeScript 绑定（签入在 web/src/generated/）。
fast-relay generate-ts --out web/src/generated   # 或：just generate-ts

# 重新构建签入的 web/dist/ 内嵌产物。
npm --prefix web ci
npm --prefix web run build                       # 或：just ui-build
```

## Director + Cell 分离部署

```sh
export INTERNAL_SECRET="$(openssl rand -hex 32)"

# Director（控制面、签名密钥、SQLite 状态）。
fast-relay --data-dir director-data serve --role director --listen 127.0.0.1:9000 \
  --internal-secret "$INTERNAL_SECRET"

# 两个 Cell（数据面）。它们通过 HTTP 心跳向 Director 注册。
fast-relay --data-dir cell1-data serve --role cell --cell-id cell-1 \
  --listen 127.0.0.1:9101 --director-url http://127.0.0.1:9000 \
  --internal-secret "$INTERNAL_SECRET"

fast-relay --data-dir cell2-data serve --role cell --cell-id cell-2 \
  --listen 127.0.0.1:9102 --director-url http://127.0.0.1:9000 \
  --internal-secret "$INTERNAL_SECRET"
```

从 **Director 的**数据目录（`director-data`）签发令牌；Cell 从 Director 拉取
`/v1/jwks.json` 校验令牌。Host 通过 `ws://127.0.0.1:9101`（或 `:9102`）注册到
Cell；客户端通过 `http://127.0.0.1:9000` 向 Director 做 resolve。只要主 Cell 健康且
未处于 draining 状态，路由就保持粘性；drain 某个 Cell 后，新 lease 会重新路由到另一个
健康且声明了该 endpoint 的 Cell。

单机分离部署使用 `--data-dir` 中的 SQLite 即可；active-active 多 Director 高可用部署见
[高可用部署](#高可用部署无状态-director--postgresql)。

服务端配置按严格优先级解析：`CLI 参数 > FAST_RELAY_* 环境变量 > TOML 文件 > 内置默认值`。
启动时会在打开密钥、存储与监听端口之前校验全部运行参数；非法或越界值直接返回配置
错误，不会静默截断或 clamp。带完整注释、默认值与生产 HA 建议的参考模板位于
[`config.example.toml`](config.example.toml)：

```sh
fast-relay config example                  # 打印标准 TOML 配置模板
fast-relay config validate --config ./config.toml  # 执行与启动一致的校验
fast-relay serve --config ./config.toml
```

常用服务端参数（每项均有对应的 TOML 配置项与 `FAST_RELAY_*` 环境变量覆盖）：

| 参数 | 默认值 | 含义 |
| --- | --- | --- |
| `--role combined\|director\|cell` | `combined` | 进程角色。 |
| `--listen-addr <addr>`（别名 `--listen`） | `127.0.0.1:9000` | HTTP/WebSocket 监听地址（`:0` 会分配临时端口）。 |
| `--data-dir <dir>` | `.fast-relay` | 本地 SQLite 数据库（未设置 `--database-url` 时）、host 身份与可选开发签名密钥（`signing-key.pem`）。 |
| `--database-url <url>` | - | 以 `postgres://`/`postgresql://` 开头时选择 `PostgresStore`；`sqlite://<path>` 或未设置时选择 SQLite。PostgreSQL 部署在打开存储前必须提供显式签名密钥。环境变量：`FAST_RELAY_DATABASE_URL`。 |
| `--database-max-connections <n>` | `32` | PostgreSQL 连接池大小，校验 `4..=256`。环境变量：`FAST_RELAY_DATABASE_MAX_CONNECTIONS`。 |
| `--database-acquire-timeout-ms <ms>` | `10000` | PostgreSQL 连接池获取超时，校验 `1..=600000`。环境变量：`FAST_RELAY_DATABASE_ACQUIRE_TIMEOUT_MS`。 |
| `--signing-key-path <pem>` | `<data-dir>/signing-key.pem` | 共享 PKCS#8 PEM ES256 签名密钥。环境变量：`FAST_RELAY_SIGNING_KEY_PATH`。 |
| `--signing-key-pem <pem>` | - | 内联 PKCS#8 PEM 签名密钥（生产环境优先用环境变量）。环境变量：`FAST_RELAY_SIGNING_KEY_PEM`。 |
| `--verify-key-paths <pem>`（别名 `--verify-key-path`） | - | 用于平滑轮换的历史验证密钥 PEM 路径（可重复）；内联 PEM 用 `FAST_RELAY_VERIFY_KEYS_PEM`。 |
| `--jwks-refresh-interval-ms <ms>` | `60000` | 远程 JWKS 周期刷新间隔；实际刷新阈值为 `min(interval, max_stale / 2)`。环境变量：`FAST_RELAY_JWKS_REFRESH_INTERVAL_MS`。 |
| `--jwks-fetch-retry-after-ms <ms>` | `30000` | 远程 JWKS 刷新失败后的冷却时间；不得超过 `jwks_max_stale_ms`。环境变量：`FAST_RELAY_JWKS_FETCH_RETRY_AFTER_MS`。 |
| `--jwks-max-stale-ms <ms>` | `1800000` | Cell 缓存远程 JWKS 的有界 stale-if-error 窗口。环境变量：`FAST_RELAY_JWKS_MAX_STALE_MS`。 |
| `--cell-id <id>` | `cell-local` | Cell 标识（cell 与 combined 角色）。 |
| `--director-url <url>` | - | cell 角色必填；Cell 通过该 Director/LB 基础 URL 心跳、拉取 JWKS 并校验 lease。 |
| `--advertise-url <ws-url>` | 由绑定地址推导 | 面向 dialer 的 Cell WebSocket URL。 |
| `--internal-url <http-url>` | 由绑定地址推导 | Director 访问 Cell 的内部 HTTP URL。 |
| `--internal-secret <secret>` | combined 模式随机生成；director/cell 必填 | Director 与 Cell 内部调用共享密钥。 |
| `--admin-secret <secret>` | - | 可选的基于请求头的管理密钥。 |
| `--lease-ttl-secs <secs>`（别名 `--lease-ttl`） | `30` | 租约令牌 TTL，校验 `1..=604800`。环境变量：`FAST_RELAY_LEASE_TTL_SECS`。 |
| `--cell-timeout-ms <ms>` | `5000` | 心跳间隔超过该值时 Director 将 Cell 标记为不健康；必须大于 `heartbeat_interval_ms`。 |
| `--heartbeat-interval-ms <ms>` | `500` | Cell 心跳周期。 |
| `--max-splices-per-endpoint <n>` | `4` | 每个 Cell 上每个 endpoint 的并发入站 splice 配额；不得超过 `cell_capacity`。使用 `mux_v1` 时一条 splice 可承载多条逻辑流，配额设为 `1` 往往已足够。 |
| `--host-timeout-ms <ms>` | `5000` | Cell 等待 host 加入 `OpenSplice` 的时长。 |
| `--cell-capacity <n>` | `1024` | 每个 Cell 的并发 splice 硬上限（同时会对外通告）。 |
| `--tls-cert-path <pem>`（别名 `--tls-cert`） | - | PEM 证书链路径；与 `--tls-key-path` 同时设置时启用原生 HTTPS + WSS。 |
| `--tls-key-path <pem>`（别名 `--tls-key`） | - | PEM 私钥路径；必须与 `--tls-cert-path` 成对设置。 |
| `--control-idle-timeout-ms <ms>` | `75000` | host Control 连接空闲超时（每隔一半时间发送 Ping，超时以关闭码 `1000 control_idle_timeout` 关闭）。 |
| `--control-heartbeat-interval-ms <ms>` | `10000` | `HelloAck` 中通告给 host 的心跳间隔。 |
| `--cell-hello-timeout-ms <ms>` | `5000` | WebSocket 升级后等待首帧 Control `Hello` 的超时。 |
| `--cell-close-drain-timeout-ms <ms>` | `200` | 发送 splice 关闭帧后有限等待对端帧的排空超时。 |
| `--readyz-cache-ttl-ms <ms>` | `500` | 共享 `/readyz` 存储探测缓存 TTL。环境变量：`FAST_RELAY_READYZ_CACHE_TTL_MS`。 |
| `--readyz-warn-interval-ms <ms>` | `5000` | 就绪失败重复告警的最小间隔。 |
| `--max-request-body-bytes <n>` | `1048576` | HTTP 请求体大小上限；超限返回 `413`。 |
| `--request-timeout-ms <ms>` | `30000` | 单请求 HTTP 超时。环境变量：`FAST_RELAY_REQUEST_TIMEOUT_MS`。 |
| `--rate-limit-enabled [true\|false]` | `true` | 启用/关闭认证前限流。 |
| `--rate-limit-global-per-sec <n>`（别名 `--rate-limit-global-per-second`） | `10000` | 所有客户端共享的认证前全局请求速率。 |
| `--rate-limit-global-burst <n>` | `20000` | 全局令牌桶突发容量。 |
| `--rate-limit-ip-per-sec <n>`（别名 `--rate-limit-per-ip-per-second`、`--rate-limit-per-ip-per-sec`） | `500` | 按客户端 IP 的认证前请求速率。 |
| `--rate-limit-ip-burst <n>`（别名 `--rate-limit-per-ip-burst`） | `1000` | 按客户端 IP 的令牌桶突发容量。 |
| `--trusted-proxies <ip\|cidr>`（别名 `--trusted-proxy`） | - | 可重复/逗号分隔的可信代理跳点，用于解析 `X-Forwarded-For` 客户端 IP（支持 IPv4/IPv6/CIDR）。环境变量：`FAST_RELAY_TRUSTED_PROXIES`；TOML：`trusted_proxies`（别名 `trusted_proxy`）。 |
| `--drain-default-deadline-ms <ms>` | `30000` | 未提供 `deadline_ms` 时 drain 强制关闭剩余 splice 的默认宽限期；`0` 表示立即强制关闭，且不得超过 `drain_max_deadline_ms`。 |
| `--drain-max-deadline-ms <ms>` | `86400000` | drain deadline 允许的最大上限（最大 7 天）。 |
| `--host-assign-token-ttl-secs <secs>` | `3600` | `/v1/assign` 分配的 host-control token TTL。 |
| `--revoked-lease-retention-ms <ms>` | `60000` | 清理周期中已吊销/过期 lease 行的保留窗口。 |
| `--wal-truncate-interval-ms <ms>` | `30000` | WAL truncate checkpoint 间隔。 |
| `--cell-push-max-attempts <n>` | `3` | Director 向 Cell 推送 revoke/drain 的最大尝试次数。 |
| `--cell-push-retry-backoff-ms <ms>` | `50` | Director 向 Cell 推送失败的基础退避间隔。 |
| `--shutdown-grace-ms <ms>` | `5000` | 优雅关闭时等待后台任务的宽限期。 |
| `--internal-http-timeout-ms <ms>` | `5000` | 内部 HTTP 客户端（Director/Cell/JWKS）超时。 |
| `--internal-http-pool-idle-timeout-ms <ms>` | `15000` | 内部 HTTP 连接池空闲超时。 |
| `--internal-http-pool-max-idle-per-host <n>` | `32` | 每个 host 的最大空闲内部 HTTP 连接数。 |
| `--config <file.toml>` | - | 加载 TOML 配置；环境变量覆盖文件，显式 CLI 参数覆盖两者。 |

每个服务端配置项都有对应的 `FAST_RELAY_<UPPER_SNAKE_CASE>` 环境变量（例如
`FAST_RELAY_DATABASE_URL`、`FAST_RELAY_DATABASE_MAX_CONNECTIONS`、
`FAST_RELAY_DATABASE_ACQUIRE_TIMEOUT_MS`、`FAST_RELAY_RATE_LIMIT_GLOBAL_PER_SEC`、
`FAST_RELAY_RATE_LIMIT_IP_PER_SEC`、`FAST_RELAY_RATE_LIMIT_IP_BURST`、
`FAST_RELAY_TRUSTED_PROXIES`、`FAST_RELAY_READYZ_CACHE_TTL_MS`、
`FAST_RELAY_HEARTBEAT_INTERVAL_MS`、`FAST_RELAY_CELL_TIMEOUT_MS`、
`FAST_RELAY_DRAIN_DEFAULT_DEADLINE_MS`、`FAST_RELAY_DRAIN_MAX_DEADLINE_MS`、
`FAST_RELAY_SIGNING_KEY_PATH`、`FAST_RELAY_SIGNING_KEY_PEM`、
`FAST_RELAY_VERIFY_KEY_PATHS`、`FAST_RELAY_VERIFY_KEYS_PEM`、
`FAST_RELAY_JWKS_REFRESH_INTERVAL_MS`、`FAST_RELAY_JWKS_FETCH_RETRY_AFTER_MS`、
`FAST_RELAY_JWKS_MAX_STALE_MS`、`FAST_RELAY_LEASE_TTL_SECS`、
`FAST_RELAY_CELL_CAPACITY`、`FAST_RELAY_MAX_SPLICES_PER_ENDPOINT`）。CLI/工具类变量仍为
`FAST_RELAY_DIRECTOR`、`FAST_RELAY_ADMIN_TOKEN`、`FAST_RELAY_DATA_DIR`、
`FAST_RELAY_LOG_FORMAT`（`text` 或 `json`）、`FAST_RELAY_IDENTITY_KEY`、
`FAST_RELAY_CA_CERT`、`FAST_RELAY_HOST_PUBKEY`、`FAST_RELAY_HOST_TOKEN`、
`FAST_RELAY_CLIENT_TOKEN`、`RUST_LOG`。完整注释列表见
[`config.example.toml`](config.example.toml)。

## 高可用部署（无状态 Director + PostgreSQL）

Director 完全无状态：所有控制面状态（Cell、心跳状态、endpoint 路由、单调递增的
`route_epochs`、lease、吊销记录）都保存在 PostgreSQL 中，所有 Director 共享同一个
ES256 签名密钥。在单一负载均衡 URL 之后运行两个或更多 Director；Cell、Host 和客户端
都无需 leader 选举、Director 间状态同步或多 Director 列表。

```mermaid
flowchart LR
    Host[HostAgent HA] -->|POST /v1/assign| LB[负载均衡 URL]
    Client[Client / ClientDialer] -->|resolve、admin、JWKS| LB
    LB --> D1[Director 1<br/>无状态]
    LB --> D2[Director 2<br/>无状态]
    D1 --> PG[(PostgreSQL<br/>权威存储)]
    D2 --> PG
    C1[Cell 1] -->|心跳 + JWKS + lease 校验| LB
    C2[Cell 2] -->|心跳 + JWKS + lease 校验| LB
    Host -->|WS Control 分配到的 Cell| C1
    Host -.->|自动迁移| C2
    Client -->|WS splice| C1
    Client -.->|新 resolve| C2
```

关键行为：

- **存储选择**：`--database-url`（或 `FAST_RELAY_DATABASE_URL`）以
  `postgres://`/`postgresql://` 开头时启用 `PostgresStore`；`sqlite://<path>` 或未设置
  时保留本地 SQLite 文件。PostgreSQL 部署**必须**显式提供签名密钥
  （`--signing-key-path`/`FAST_RELAY_SIGNING_KEY_PATH` 或
  `--signing-key-pem`/`FAST_RELAY_SIGNING_KEY_PEM`），否则在打开存储前以配置错误拒绝
  启动，不会生成节点本地随机密钥；SQLite/combined 保留开发用自动生成行为。
  PostgreSQL 迁移在启动时持有 `pg_advisory_lock` 执行，多个 Director 并发启动安全。
  连接池通过 `--database-max-connections`/`database_max_connections`（默认 `32`，
  `4..=256`）与 `--database-acquire-timeout-ms`/`database_acquire_timeout_ms`
  （默认 `10000` ms；环境变量 `FAST_RELAY_DATABASE_MAX_CONNECTIONS` /
  `FAST_RELAY_DATABASE_ACQUIRE_TIMEOUT_MS`）调节。命中的粘性 resolve/assign 走无锁
  只读 `routes JOIN cells` 快路径；路由缺失或过期才进入确定性加锁顺序事务（Cell 行、
  endpoint advisory lock、route 行，使用 `FOR UPDATE`/`FOR UPDATE SKIP LOCKED`）。
  lease 创建使用单条条件 `INSERT ... SELECT` 校验当前 route/cell/epoch 与
  healthy/ready/非 draining 状态；并发路由变更返回 `StaleRoute`，重试一次后仍失败则
  返回 `409 epoch_stale`。候选选择排除已满 Cell，并按 `active_splices / capacity`
  升序、再按 `active_splices` 与 `cell_id` 排序。
- **共享签名密钥**：每个 Director 通过 `--signing-key-path`/
  `FAST_RELAY_SIGNING_KEY_PATH` 或 `FAST_RELAY_SIGNING_KEY_PEM` 获得同一个 PKCS#8
  密钥，因此所有 Director 发布的 `/v1/jwks.json` 完全一致且 active `kid` 相同。轮换
  分两步：1）在所有 Director 部署新 active 密钥，同时通过可重复的
  `--verify-key-path` 或 `FAST_RELAY_VERIFY_KEYS_PEM` 保留旧 active 密钥在验证集合中；
  2）等待 Cell 刷新 JWKS 且旧密钥签发的令牌/lease 全部过期后，再移除旧验证密钥。Cell
  缓存完整多密钥 map，并在每次心跳后台 `warm_up` 刷新（即使当前 ready）；刷新阈值为
  `min(jwks_refresh_interval_ms, jwks_max_stale_ms / 2)`。成功刷新但缺少请求的 `kid`
  时该令牌立即 fail closed（未知 `kid` 刷新风暴受 `--jwks-fetch-retry-after-ms`
  节流）；空或非法 JWKS 负载按刷新失败处理，绝不视为成功的空密钥集。仅网络/5xx/非法
  负载等刷新失败可在 `--jwks-max-stale-ms`（默认 30 分钟）窗口内回退到缓存密钥，
  超出后校验器不就绪（`503 jwks_unavailable`）。刷新失败 WARN 每个
  `--jwks-fetch-retry-after-ms` 窗口最多一条（其余为 DEBUG），并计入
  `fast_relay_jwks_refresh_failures`。
- **Host 动态分配**：`POST /v1/assign`（host 认证）选择健康、ready、非 draining 且
  未满的负载比（`active_splices / capacity`）最低 Cell，事务性更新粘性路由，在 Cell
  变化时递增 `route_epoch`，返回 `{cell_id, cell_ws_url, route_epoch,
  expires_at_unix_ms, token}`，其中 `token` 是绑定 Cell、endpoint 与 epoch 的短期
  `HostControl` 票据。`fast-relay expose --director-url <lb-url>`（或全局
  `--director`）启用 HA 模式：`HostAgent` 在启动和重连时调用 `/v1/assign`，并在所在
  Cell drain 或故障时自动迁移；`expose --cell <ws-url>` 仍作为直连兼容模式保留。
- **严格 epoch 隔离**：`HostControl` 与 `LeaseSplice` claims 携带 `route_epoch`。
  Cell 在接收 host assignment 和校验 lease 时严格校验；`POST
  /v1/internal/leases/verify` 要求携带的 epoch 同时等于当前路由 epoch 与 lease
  epoch，落后或超前都返回 `409` 与 `error: "epoch_stale"`，并递增
  `fast_relay_epoch_fencing_rejections_total{role=...}`。
- **先持久化再 drain/undrain**：`drain` 先把 draining 标志与绝对
  `drain_deadline_ms` 持久化到 PostgreSQL，再带重试推送 Cell；推送失败不会丢失权威
  状态。省略 `deadline_ms` 时应用 `--drain-default-deadline-ms`/
  `drain_default_deadline_ms`（默认 `30000`，环境变量
  `FAST_RELAY_DRAIN_DEFAULT_DEADLINE_MS`）；请求的 deadline 受可配置的
  `drain_max_deadline_ms` 限制（默认 24 小时，最大 7 天），`0` 表示立即强制关闭。
  心跳上报 `cell_incarnation`、`ready`、负载与 `active_lease_ids`，ack 返回权威
  `draining` 与 `drain_deadline_ms`，Cell 幂等应用并在重启或漏推后按持久化 deadline
  自愈（管理员状态与 drain 响应暴露活跃 splice 视图）。drain 计时器带 generation/取消令牌，因此 `undrain` 会立即
  取消旧计时器，后续 drain 会替换旧 deadline（只有最新 deadline 生效）。`POST
  /v1/admin/cells/{cell_id}/undrain`（CLI：`fast-relay cell undrain <cell-id>`）将
  draining 的 Cell 恢复服务。活跃状态新增 `CellView.drain_deadline_ms`、
  `CellView.active_lease_ids`、`LeaseView.active_splices` 与
  `DrainResponse.active_splices`/`active_leases`/`stale_leases`（心跳请求携带
  `active_lease_ids`）。
- **就绪探针**：`GET /readyz` 与 `/healthz` 一样公开。Director/Combined 通过带短 TTL
  共享缓存（`readyz_cache_ttl_ms`，默认 500 ms）与 singleflight 的 `store.ping()` 检查存储，正/负结果均共享，
  恶意探针风暴不会放大数据库连接池消耗；失败返回 `503 dependency_unavailable`，探针
  失败告警已节流。Cell draining 时返回 `503 cell_draining`，尚无可用 JWKS 缓存时
  返回 `503 jwks_unavailable`。
- **客户端 IP、限流豁免与可信代理**：全局与按 IP 限流豁免 `/healthz`、`/readyz`、
  `/metrics`、`/v1/cells/heartbeat`、`/v1/internal/*`、`/v1/jwks.json`、`/ui`、
  `/ui/*` 与 `/`。按 IP 令牌桶默认使用真实 TCP 对端地址，忽略来自非可信对端的
  `X-Forwarded-For`。可配置可重复/逗号分隔的 `--trusted-proxies`/`--trusted-proxy`（IP 或 CIDR；
  `FAST_RELAY_TRUSTED_PROXIES`，TOML `trusted_proxies`，别名 `trusted_proxy`）信任
  代理跳点：XFF 从右向左跳过可信代理，取第一个有效的非可信地址；畸形 XFF 回退到
  对端地址。

最小 HA 拓扑示例（在两个 Director 前放置外部 TCP/HTTP 负载均衡器，对外提供同一逻辑
URL `RELAY_URL`，例如 `http://relay-lb:9000`）：

```sh
export DATABASE_URL="postgres://relay:change-me@postgres:5432/fast_relay"
export INTERNAL_SECRET="$(openssl rand -hex 32)"
export SHARED_KEY=/etc/fast-relay/signing-key.pem

# 两个无状态 Director，共享 PostgreSQL 与签名密钥。
fast-relay --data-dir director1 serve --role director --listen 0.0.0.0:9001 \
  --database-url "$DATABASE_URL" --signing-key-path "$SHARED_KEY" \
  --internal-secret "$INTERNAL_SECRET"
fast-relay --data-dir director2 serve --role director --listen 0.0.0.0:9002 \
  --database-url "$DATABASE_URL" --signing-key-path "$SHARED_KEY" \
  --internal-secret "$INTERNAL_SECRET"

# Cell 指向单一 Director 负载均衡 URL。
fast-relay --data-dir cell1 serve --role cell --cell-id cell-1 \
  --listen 0.0.0.0:9101 --director-url "$RELAY_URL" \
  --internal-secret "$INTERNAL_SECRET"
fast-relay --data-dir cell2 serve --role cell --cell-id cell-2 \
  --listen 0.0.0.0:9102 --director-url "$RELAY_URL" \
  --internal-secret "$INTERNAL_SECRET"

# HA 模式 Host 自动获取并迁移 Cell 分配。
fast-relay expose --endpoint echo@dev --target 127.0.0.1:8080 \
  --director-url "$RELAY_URL" --token "$HOST_TOKEN"
```

## CLI 参考

| 命令 | 说明 |
| --- | --- |
| `fast-relay serve [--config file.toml]` | 按 CLI > 环境变量 > TOML > 默认值优先级加载配置并启动 `combined`、`director` 或 `cell` 服务；Ctrl-C 会优雅关闭。 |
| `fast-relay config validate --config <file.toml>` | 加载 TOML 配置（叠加 `FAST_RELAY_*` 环境变量）并执行与启动一致的校验，不绑定端口。 |
| `fast-relay config example` | 打印完整的标准配置模板（`config.example.toml`）。 |
| `fast-relay status` | `GET /v1/admin/status`；输出 JSON（Cell、路由、活跃 lease、吊销计数）。 |
| `fast-relay revoke (--endpoint <id> \| --lease <id>) [--reason <text>]` | 吊销 lease 并实时踢出在途 splice。 |
| `fast-relay cell drain <cell-id> [--deadline-ms <ms>]` | 将 Cell 标记为 draining（先持久化，再尽力推送 Cell）；deadline（或配置的默认宽限期，`0` 表示立即）到期后关闭剩余 splice。 |
| `fast-relay cell undrain <cell-id>` | 将 draining 的 Cell 恢复服务（先持久化，再尽力推送 Cell）。 |
| `fast-relay token issue --scope client\|host\|admin [--endpoint <id>] [--subject <s>] [--ttl <secs>] [--signing-key-path <pem>] [--verify-key-path <pem>...]` | 使用共享签名密钥（或 `<data-dir>/signing-key.pem`）签发 ES256 能力令牌，可选发布历史验证密钥。 |
| `fast-relay expose --endpoint <id> --target <host:port> (--director-url <http-url> \| --cell <ws-url>) --token <host-token> [--max-streams <n>] [--identity-key <path>] [--ca-cert <pem>]` | 运行 `HostAgent`：Control 连接 + E2EE splice host；同时接受 `mux_v1` 与 `raw` 客户端。`--director-url` 启用 HA `/v1/assign` 动态分配与自动 Cell 迁移；`--cell` 使用直连 Cell WebSocket URL。持久化 host Noise 身份（默认 `<data-dir>/host-identity.key`），并在 stdout 打印 64 位 hex 公钥。 |
| `fast-relay --director <http-url> dial --endpoint <id> --listen <host:port> --token <client-token> [--mode mux\|raw] [--max-streams <n>] [--host-pubkey <hex>] [--ca-cert <pem>]` | 本地 TCP 监听器；默认 `mux` 让本地连接共享一条按需建立的 splice，`raw` 则每条连接单独 resolve 并拨号。`--host-pubkey` 固定 host Noise 身份；`--ca-cert` 信任 HTTPS/WSS 的私有根 CA。 |
| `fast-relay generate-ts --out <dir>` | 使用 `ts-rs` v11 将所有 Director/协议 TypeScript 类型导出到 `<dir>`（包含生成文件头与 `index.ts`）。 |

所有输出 JSON 的命令都会将格式化 JSON 打印到 stdout；遇到 API 错误时以非零退出码
和诊断信息失败。

## 测试与质量门禁

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check advisories bans licenses sources
# 或：just check-everything  (fmt-check + check + test-no-run + clippy)
# 或：just ci               (check-everything + test)
```

PostgreSQL HA 集成测试由 `FAST_RELAY_TEST_POSTGRES_URL` 控制，未设置时会优雅跳过；
CI 在 `postgres-ha` job 中针对真实 PostgreSQL 16 服务运行它们。示例：

```sh
FAST_RELAY_TEST_POSTGRES_URL=postgres://postgres:postgres@localhost:5432/fast_relay_test \
  cargo test -p relay-core --test postgres_ha -- --nocapture
```

提交后、在干净的工作树上开 PR 前，请运行 `just pre-pr-check`；它会检查与
`origin/main` 的合并冲突，并运行 fmt、clippy、测试和 cargo-deny。完整代码与测试规范
见 [AGENTS.zh-CN.md](AGENTS.zh-CN.md)。

集成测试使用真实回环 TCP 和 WebSocket 服务，不使用 mock：

1. `combined_e2ee_blind_relay`：combined 模式下，host 暴露真实 TCP echo 服务，
   客户端 resolve 得到短期 lease，E2EE 往返成功（包括超过 32 KiB 的分片），
   且 Cell 的流量观察器证明转发帧中从不包含明文标记。
2. `in_flight_revoke_kicks_splice_and_rejects_old_lease`：执行 `revoke` 后，已建立的
   splice 会在时限内以关闭码 4001 被踢出，使用已吊销 lease 票据重连会收到 HTTP 401；
   新签发的 lease 仍可正常工作。
3. `separated_director_cells_drain_reroute`：Director + 两个 Cell 验证 HTTP 心跳
   注册、到 Cell-1 的粘性路由、带 deadline 的 drain 踢出在途 splice（4002）、新的
   resolve 路由到 Cell-2、draining 状态的 Cell 拒绝新 splice（503），以及经由 Cell-2
   的流量成功转发。
4. `unidirectional_permissions_and_quota`：host 令牌不能 resolve，client 令牌不能
   注册为 host，绑定 endpoint 的令牌会拒绝其他 endpoint，过期的能力令牌/lease 令牌
   会被拒绝（401），每 endpoint 配额会拒绝第二个并发 splice（429）且不影响第一个，
   关闭 splice 后会释放配额槽位。
5. `mux_quota_blind_relay`（`crates/relay-core/tests/mux_quota_blind_relay.rs`）：
   `max_splices_per_endpoint = 1` 时，20 条并发逻辑流在一条 mux splice 上交换各自
   负载；Cell 指标 `fast_relay_splices == 1`，且 `TrafficObserver` 中既无明文标记，
   也无任何可解码的 mux 帧。
6. `mux_stream_isolation`（`mux_stream_isolation.rs`）：一条流半关闭
   （`shutdown` -> `Fin`）后仍可读回完整响应，另一条流被主动 `Reset`，其余流继续
   正常往返。
7. `mux_large_transfer`（`mux_large_transfer.rs`）：4 条并发 768 KiB 传输保持逐字节
   一致；一条 3 MiB 慢消费者流被流控背压阻塞后仍能完整排空，无死锁或截断。
8. `mux_revoke_cascade`（`mux_revoke_cascade.rs`）：在途 `revoke` 以关闭码 4001 关闭
   mux splice，并把明确的 4001/revoked 错误迅速传播到所有活跃流；旧 lease 重连被拒
   （401），新签发的 mux lease 仍可正常工作。
9. `mux_stream_limit`（`mux_stream_limit.rs`）：超过配置的流数量限制时会被干净拒绝
   （host 返回 `Reset(StreamLimitExceeded)`，或 client 返回
   `SdkError::StreamLimitExceeded`），会话与已有流不受影响；释放槽位后可建立新流。
10. `mux_tunnel_and_raw_compat`（`mux_tunnel_and_raw_compat.rs`）：raw
    `ClientDialer::connect` 仍可与 mux 并存；`MuxTunnel` 懒共享一条 splice，在 host
    断开（4404 级联）后的下一次开流时自动重建，并正常返回认证错误。
11. `cli_expose_dial_mux`（`crates/relay-cli/tests/cli_expose_dial_mux.rs`）：编译生成
    的 `expose` 与默认 mux 的 `dial` 在 `max_splices_per_endpoint = 1` 下，通过单条
    splice 承载 16 条并发约 50 KiB 本地 TCP 连接（`fast_relay_splices 1`）。
12. `noise_anti_mitm`（`noise_anti_mitm.rs`）：固定 host 公钥时握手成功，错误公钥返回
    `HostKeyMismatch`，Cell 流量观察器看不到任何明文，持久化 host 身份重载后公钥一致。
13. `http_limits`（`http_limits.rs`）：较低的按 IP 与全局限流阈值返回 `429` JSON
    `rate_limited`，并更新 `fast_relay_rate_limited_total{scope=...}`；超大请求体返回
    `413`，小请求仍成功。
14. `host_reconnect`（`host_reconnect.rs`）：Control 意外断开/重启后 `HostAgent` 使用
    退避自动重连并重新注册，随后新的 dial 成功完成往返。
15. `control_idle_timeout`（`control_idle_timeout.rs`）：静默 Control WebSocket 在
    较短的配置超时后被关闭，endpoint 与路由被清理，活跃 splice 被取消。
16. `tls_https_wss`（`tls_https_wss.rs`）：使用临时 CA/叶证书链验证原生 tokio-rustls
    HTTPS/WSS；自定义 CA 客户端完成 `https://` resolve、`wss://` mux splice 往返以及
    HTTPS 管理端 revoke。
17. `metrics_shutdown`（`metrics_shutdown.rs`）：combined 模式下 revoke、kicked splices
    与 drain 均只按 `role="combined"` 计数一次，`/metrics` 为合法 Prometheus 文本并
    含直方图 bucket/sum/count；`RunningServer::shutdown` 能及时取消活跃 control/splice
    任务且不挂起。
18. `director_ui`（`crates/relay-core/tests/director_ui.rs`）：内嵌 `/ui` 控制台资源
    正常返回、`/` 重定向到 `/ui`，正式融合控制台标题与功能存在；仅管理员可访问的
    跨 Cell 指标代理返回 Prometheus 文本（未认证 `401`、未知 Cell `404`）。
19. `host_assign_failover`（`host_assign_failover.rs`）：HA `HostAgent` 通过
    `/v1/assign` 获取 Cell，在当前 Cell drain 时迁移，并在下一个 Cell 故障时再次
    迁移；路由 epoch 递增，每次切换后流量成功。
20. `epoch_fencing`（`epoch_fencing.rs`）：路由从 Cell-1 的 epoch 1 迁移到 Cell-2 的
    epoch 2 后，旧 lease 在 Cell-1 返回 `409 epoch_stale`（Cell 与 Director 指标均
    记录），epoch 2 lease 正常；内部 verify 对落后/超前 epoch 也返回 409。
21. `jwks_rotation_stale`（`jwks_rotation_stale.rs`）：真实本地 JWKS 服务下的多密钥
    轮换；未知 `kid` fail closed，`max_stale` 内 5xx 使用缓存密钥，超过 `max_stale`
    返回 `JwksUnavailable`/`is_ready=false`，恢复后移除旧 kid；仅调用 `warm_up()`
    的静默 Cell 超过 `max_stale` 仍保持 ready；刷新失败只产生有界 O(1) 条 WARN，
    并递增 `fast_relay_jwks_refresh_failures`。
22. `undrain_readyz`（`undrain_readyz.rs`）：Director 与 Cell 的 `/readyz` 生命周期；
    drain 持久化并返回 `503 cell_draining`，undrain 幂等恢复就绪状态与真实流量。
23. `postgres_ha`（`postgres_ha.rs`，`FAST_RELAY_TEST_POSTGRES_URL`）：真实
    PostgreSQL 16 测试，两个无状态 Director 共享密钥与数据库；覆盖并发迁移
    （`pg_advisory_lock`）、reaper 互斥（`pg_try_advisory_xact_lock`）、并发
    resolve/assign/heartbeat 压测、非法连接池大小拒绝、单热点并发
    `resolve_route` + 条件 `insert_lease` 压测（无锁超时且 lease/epoch 一致）、
    杀死 Director-1 后 LB failover 期间在途流量与心跳持续、Cell 丢失后 HostAgent
    迁移，以及通过 LB 的 revoke。
24. `rate_limit_control_plane`（`rate_limit_control_plane.rs`）：全局与按 IP 令牌桶
    耗尽时，豁免的健康检查/控制面/JWKS/UI 路径仍可用，而 `/v1/resolve` 返回 `429`；
    来自非可信对端的伪造 `X-Forwarded-For` 被忽略；配置可信代理后 XFF 客户端按独立
    桶限流。
25. `drain_deadline`（`drain_deadline.rs`）：持久化绝对 deadline 与活跃状态增强
    （`CellView.active_lease_ids`、`LeaseView.active_splices`、`DrainResponse` 的
    active/stale 计数）；1000 ms drain 约 100 ms 后 undrain 会取消旧计时器，新 splice
    在旧 deadline 之后仍存活；重复 drain 只有最新 deadline 生效；省略 deadline 时
    应用配置的默认值。
26. `relay-core` 单元测试：`/readyz` 正/负 `ping` 结果的共享缓存与 singleflight、
    可信代理解析与路径豁免、drain deadline 默认/零值/上限辅助函数，以及 PostgreSQL/
    HA 启动在打开存储或创建 `data_dir` 前因缺少签名密钥返回配置错误。

`crates/relay-cli/tests/cli_admin_smoke.rs` 与 `cli_expose_dial_smoke.rs` 还会执行编译
生成的 `fast-relay` 二进制，覆盖 `serve`、`token issue`、`status`、`revoke`、
`cell drain`、`expose` 和 `dial`。

`crates/relay-proto/tests/generated_ts_drift.rs` 会校验签入的 `web/src/generated/`
与 `export_typescript` 输出完全一致。修改前端后应通过 `npm --prefix web run build`，
CI 的 `web` job 也会重新构建控制台并检查签入的 `web/dist/` 与源码构建结果一致。

## 协议与 API 接口

- HTTP（Director）：`POST /v1/cells/heartbeat`、`POST /v1/resolve`、
  `POST /v1/assign`（host 认证的动态 Cell 分配，携带 `route_epoch`）、
  `GET /v1/admin/status`、`POST /v1/admin/revoke`、
  `POST /v1/admin/cells/{cell_id}/drain`、
  `POST /v1/admin/cells/{cell_id}/undrain`、
  `GET /v1/admin/cells/{cell_id}/metrics`（仅管理员可用的跨 Cell 指标代理）、
  `GET /v1/jwks.json`、`GET /healthz`、`GET /readyz`、`GET /metrics`、
  `POST /v1/internal/leases/verify`（内部密钥；严格 epoch 校验失败返回
  `409 epoch_stale`）。
- 内嵌 Director 控制台：`GET /` 重定向到 `/ui`；`GET /ui`、
  `GET /ui/assets/app.js`、`GET /ui/assets/app.css` 提供构建后的控制台资源。
- WebSocket（Cell）：`GET /v1/control?endpoint=...`（host 控制连接）、
  `GET /v1/splice?splice_id=...`（拨号方）、`GET /v1/splice/host?splice_id=...&endpoint=...`
  （host 加入）、`POST /v1/internal/revoke`、`POST /v1/internal/drain`、
  `POST /v1/internal/undrain`、`GET /readyz`。
- 能力 scope：`client_connect`（仅 resolve）、`host_control`（控制连接、`/v1/assign`
  与 host splice 注册）、`lease_splice`（单次 Cell splice，短期 TTL）、`admin`
  （status/revoke/drain/undrain）。令牌绑定 scope 与 endpoint；lease 还额外绑定 cell
  与路由 epoch。Cell 对过期 epoch 返回 HTTP `409 epoch_stale`。
- 关闭码：`4001` 已吊销、`4002` draining、`4003` 配额（历史遗留常量）、
  `4009` 已被取代、`4401` 未认证、`4403` 禁止、`4404` endpoint 离线/host 已断开、
  `4408` host 超时、`4400` 协议错误。
- E2EE 握手与记录层：使用 Noise XX（`Noise_XX_25519_ChaChaPoly_SHA256`，基于
  `snow`），通过三个 JSON 握手帧（`ClientHello`、`ServerHello`、`ClientFinish`）完成。
  协议版本、帧模式与 `splice_id` 同时绑定进 Noise prologue 与每个握手负载。host 用
  持久化的 X25519 静态身份（`HostIdentity`）认证；dialer 可选择用固定公钥
  （`HostIdentityPin`）校验，不匹配时返回 `HostKeyMismatch`。传输记录使用
  `snow::TransportState`；每个 WebSocket 二进制帧是一条 Noise 消息，明文按最大
  32 KiB 分块。
- 帧模式协商：`ClientHello`/`ServerHello`/`ClientFinish` 携带 `mode`（`raw` 或
  `mux_v1`；旧对端缺省字段解码为 `raw`）。host 回显请求的模式，dialer 遇到不匹配
  会直接拒绝而不会静默降级，模式标签会绑定进 Noise prologue 与认证握手负载。
- Mux 层（`mux_v1`）：13 字节二进制头部（类型、stream id、arg、payload 长度），支持
  `Open`、`Data`、`Fin`、`Reset`、`WindowUpdate` 与 `GoAway` 帧，全部加密在 E2EE
  记录内部；每个编码帧不超过 32 KiB 并自动切片。客户端 stream id 从 1 开始按 2 单调
  递增。每条流有独立的 256 KiB 初始收发窗口，接收方消费过半后发送 `WindowUpdate`，
  从而限制内存并避免队头阻塞。默认 `max_concurrent_streams` 为 128。

## 安全边界（V1 MVP）

在暴露任何敏感内容前请先阅读本节。

- **零入站与盲中继**由架构本身强制保证：host 只发起出站 WebSocket，Cell 只转发不透明
  二进制帧。握手帧是承载 Noise XX 握手消息的明文 JSON 元数据；应用负载在到达 Cell
  之前就已加密，测试中的 Cell 流量观察器确认转发帧中不会出现明文标记。
- **Noise XX 认证 host 身份。** 每个 host 拥有持久化的 X25519 静态密钥
  （`HostIdentity`，默认保存于 `<data_dir>/host-identity.key`，Unix 上仅属主可读），
  并在 Noise XX 握手中证明持有该私钥。dialer 可以固定期望的 host 公钥
  （`--host-pubkey` / `HostIdentityPin::Pinned`）；公钥不匹配或握手被篡改会以
  `HostKeyMismatch` 失败，从而阻止恶意或被攻陷的 Cell 实施中间人攻击。未固定公钥的
  dialer 会接受握手呈现的任意 host 公钥（TOFU）；host 静态密钥不绑定 CA 证书，也
  不包含客户端身份认证。
- **传输加密取决于部署方式。** 服务端同时支持明文 `ws://`/`http://` 与原生 TLS
  `wss://`/`https://`。设置 `--tls-cert` 与 `--tls-key`（或
  `FAST_RELAY_TLS_CERT`/`FAST_RELAY_TLS_KEY`）即可在同一监听端口启用基于 rustls 的
  HTTPS + WSS；SDK/CLI 客户端可通过 `--ca-cert` 信任私有 CA。生产环境请始终使用
  `wss`/`https`（或可信 TLS 终止层），否则 bearer 令牌和内部密钥会以明文传输。
- **密钥**：ES256 签名密钥保存在 `<data_dir>/signing-key.pem`，在 Unix 上仅属主可读，
  应按 root 凭证同等保护。PostgreSQL/HA 部署必须显式提供共享签名密钥，缺少时在打开
  存储前以配置错误拒绝启动（PG-only 模式也不会创建 `data_dir`），不会自动生成节点
  本地密钥；SQLite/combined 保留开发用自动生成行为。host Noise 身份密钥保存在
  `<data_dir>/host-identity.key`（可用 `--identity-key` 覆盖），同样需要严格保护。
  `internal_secret` 在分离角色中必填，用于认证 Director 与 Cell 之间的调用；
  `admin_secret` 可作为管理 JWT 的可选替代。切勿在示例中复用生产密钥，也不要提交密钥。
- **吊销与 drain 语义**：吊销会更新持久化 lease 状态，并同步向受影响的 Cell 推送
  内存取消信号；可达的 Cell 会立即踢出匹配的活跃 splice（关闭码 4001/4002）。如果某
  Cell 不可达，则无法远程踢出其上的在途 splice，但该 Cell 恢复连接后，针对已吊销
  lease 的新 splice 会被 Director 的 lease 校验拒绝。Drain 会立即停止新 splice，并在
  生效 deadline（`deadline_ms`，或配置的 `--drain-default-deadline-ms`，默认 30 秒，
  上限由 `drain_max_deadline_ms` 配置且默认 24 小时、最大 7 天，`0` 立即关闭）到期后
  关闭剩余 splice。绝对 deadline 持久化在存储中并
  通过心跳 ack 重新应用；`undrain` 会取消待执行的 Cell 计时器使后续 splice 存活，
  重复 drain 会替换旧计时器，只有最新 deadline 生效。
- **Lease** 是短期能力凭证，并非严格的一次性令牌：有效 lease 在过期或被吊销前，可在
  其绑定的 Cell 上用于多次 splice，但仍受配额/容量限制。可使用
  `/v1/admin/revoke --lease <id>` 或 `--endpoint <id>` 使其失效。
- **配额**：每个 endpoint 的并发入站 splice 配额以及 Cell 级容量在各自 Cell 内存中
  强制执行，重启后重置；容量也会通过心跳对外通告。一条 `mux_v1` splice 可承载多条
  逻辑流，因此每个 splice 实际可承载的 TCP 连接数由协商的 `max_concurrent_streams`
  而非 splice 配额决定；请根据负载同时配置 `max_splices_per_endpoint` 与
  `--max-streams`。认证前请求限流由 `governor` 在认证与请求体解析之前执行，支持
  可配置的全局与按 IP 令牌桶（默认全局 10000/s、突发 20000；按 IP 500/s、突发
  1000），超限返回 HTTP `429` JSON（`error: "rate_limited"`），并计入
  `fast_relay_rate_limited_total{scope="ip|global"}`。`/healthz`、`/readyz`、
  `/metrics`、`/v1/cells/heartbeat`、`/v1/internal/*`、`/v1/jwks.json`、`/ui`、
  `/ui/*` 与 `/` 豁免限流，健康探针与控制面流量不会被节流。按 IP 桶默认使用 TCP
  对端地址，仅当对端匹配 `--trusted-proxy`/`trusted_proxies` 时才采信
  `X-Forwarded-For`；配置可信代理后，XFF 从右向左跳过可信跳点取第一个有效非可信 IP，
  畸形 XFF 回退到对端地址。HTTP 请求体默认上限 1 MiB
  （`--max-request-body-bytes`，超限返回 `413`），请求默认 30 秒超时；Control
  WebSocket 帧上限 64 KiB，splice 帧上限 32768+16 字节；空闲 host Control 连接默认
  75 秒后关闭（`--control-idle-timeout-ms`），自动清理失联 host。目前仍不包含分布式
  限流器或按令牌限流。
- **可观测性**：`/healthz`、`/metrics` 与 `/v1/jwks.json` 无需认证。`/readyz` 对
  `store.ping()` 使用短 TTL 共享缓存与 singleflight（包含负缓存），因此 LB/恶意探针
  风暴不会耗尽 PostgreSQL 连接；探针失败与 JWKS 刷新失败 WARN 日志均已节流
  （`fast_relay_jwks_refresh_failures` 统计每次刷新失败）。预期的就绪/健康 `503`
  由追踪层以 DEBUG 记录，意外 5xx 才记 ERROR。`/metrics` 由 `prometheus-client`
  渲染，计数器带 `role` 标签，限流拒绝带 `scope` 标签，并提供
  `fast_relay_resolve_duration_seconds` 直方图；只包含计数/延迟，不含负载或令牌。
  请据此限制网络访问。
- **存储**：SQLite（单机/开发）或 PostgreSQL（HA 权威存储）保存 Cell 记录（含持久化
  `drain_deadline_ms` 与 `active_lease_ids`）、心跳状态、endpoint、粘性路由与单调
  路由 epoch、lease 元数据（ID、endpoint、Cell、subject、时间戳、吊销时间戳）以及
  吊销原因；不存储负载或私有应用数据。SQLite 迁移 `0004` 与 PostgreSQL 迁移 `0002`
  新增 drain deadline 与活跃 lease 状态。多 Director 部署需安全共享
  `--signing-key-path`/`FAST_RELAY_SIGNING_KEY_PEM`，并通过
  `--verify-key-path`/`FAST_RELAY_VERIFY_KEYS_PEM` 分两步轮换（新 active 密钥 +
  旧验证密钥，待 Cell 刷新且旧令牌过期后移除旧验证密钥）。

## 许可证

Apache-2.0。见 [LICENSE](LICENSE)。
