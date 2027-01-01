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
  单个 Cell；支持实时吊销、drain 与配额限制。
- **前后端解耦的 Director 控制台（`console-web/`）**：Rust 二进制不包含任何编译期
  前端依赖（不再使用 `include_bytes!`，不签入 `dist/`）。控制台是独立 SPA，采用
  React 19 + TypeScript + Vite + Tailwind CSS v4 + shadcn/ui（Radix UI）+
  TanStack Query + cmdk + sonner，可运行在任意 origin 并连接任意 Director Base URL
  （支持保存多套环境），也可通过 `--ui-dir <dist>` 由 Director 可选挂载到 `/ui`。
  保留深色 obsidian NOC A+C 融合体验：实时可交互 SVG 拓扑
  （`Director → Cells → Endpoints → Active Splices`）、KPI 指标条、高密度
  Cells / Routes / Active Leases 表格（支持 `/` 过滤与行内 `DRAIN`/`REVOKE`）、
  右侧 Radix Sheet Node Inspector、毫秒级 diff 的 Live Event Feed、Prometheus
  趋势/解析指标/原始文本视图、Admin API Playground，以及 `cmdk` `⌘K` 命令面板与
  `j/k/d/r` 快捷键。
- **Electron 桌面壳（`console-desktop/`）**：轻量 TypeScript Electron 封装，复用同一份
  `console-web` 产物，支持 macOS `hiddenInset` 原生标题栏拖拽区、原生菜单
  （`⌘K`、刷新、DevTools）、`contextIsolation: true`、`nodeIntegration: false`，
  并通过 `electron-builder` 打包 `.app`/`.dmg`。
- **类型化协议绑定**：通过 `ts-rs` v11 将 Director/协议 DTO 导出到
  `console-web/src/generated/`（`fast-relay generate-ts --out console-web/src/generated`）；
  测试套件包含生成绑定漂移检查，以及无需前端构建即可通过的纯 Rust `--cors-origin` /
  `--ui-dir` 集成测试。
- **边界加固**：认证前的 `governor` 全局限流与按 IP 限流、HTTP 请求体大小与请求
  超时限制、WebSocket 帧大小上限、host Control 空闲超时自动清理，以及可选的基于
  rustls 的原生 TLS（HTTPS + WSS）。
- **弹性客户端与运维**：host Control 通道使用 `backon` 指数退避自动重连，mux splice
  使用有界重建；`tokio-util` 取消令牌与任务追踪实现优雅关闭；SQLite 迁移通过
  `sqlx::migrate!` 版本化管理；指标升级为官方 `prometheus-client`，支持标签与
  resolve 延迟直方图。
- **Rust 工作区**：5 个 crate，edition 2024，Rust 1.96；SQLite 持久化封装在 store
  trait 之后，可平滑替换为 PostgreSQL。
- **开箱即用**：`fast-relay` CLI（服务端、管理、令牌签发、host 代理、本地拨号器）、
  SDK、Prometheus 指标，以及使用真实 TCP/WebSocket 的端到端测试。

架构图、协议细节、状态机与威胁模型见
[docs/architecture.zh-CN.md](docs/architecture.zh-CN.md)。

## 工作区布局

| Crate | 路径 | 职责 |
| --- | --- | --- |
| `relay-proto` | `crates/relay-proto` | 线协议类型、能力声明（claims）、握手帧、二进制 mux 帧、ID、共享常量与校验。 |
| `relay-store` | `crates/relay-store` | `RelayStore` trait 与 SQLite 实现，带迁移（Cell、Cell endpoint、粘性路由、lease、吊销记录）。 |
| `relay-core` | `crates/relay-core` | Director 控制面、Cell 数据面、ES256 签发与 JWKS 校验、指标，以及 combined/director/cell 启动逻辑。 |
| `relay-sdk` | `crates/relay-sdk` | `HostAgent`、`ClientDialer`、`MuxSession`/`MuxStream`/`MuxTunnel`、Noise XX（`snow`）记录层与持久 host 身份/公钥固定、自动重连退避、WebSocket TLS/自定义 CA 配置。 |
| `relay-cli` | `crates/relay-cli` | `fast-relay` 二进制：`serve`、`status`、`revoke`、`cell drain`、`token issue`、`expose`、`dial`、`generate-ts`。 |
| `console-web` | `console-web/` | 独立 Director NOC 控制台（React 19、TypeScript、Vite、Tailwind CSS v4、Radix UI/shadcn 风格基础组件、TanStack Query、cmdk、sonner）。协议 DTO 不手写，统一来自 `console-web/src/generated/`。 |
| `console-desktop` | `console-desktop/` | 轻量 Electron 桌面壳（TypeScript main/preload、安全默认值、原生菜单、electron-builder macOS 打包），复用同一套 `console-web` UI。 |

Rust 工作区与前端完全解耦：`cargo build` / `cargo test` 不内嵌、不依赖、也不触碰
前端构建产物。Director 仅在显式传入 `--ui-dir <path>` 时才托管本地构建产物；仅在
显式配置 `--cors-origin <origin>` 时才允许独立部署的浏览器控制台（或 Vite dev
server）跨域访问。默认不启用 CORS 通配符，也不挂载任何 UI 路由。

前端技术栈概览：

- `console-web/`：React 19 + TypeScript + Vite 6、Tailwind CSS v4
  （`@tailwindcss/vite`）、基于 Radix UI 的 shadcn/ui 风格组件
  （`@radix-ui/react-dialog`、`@radix-ui/react-tabs`、`@radix-ui/react-tooltip`、
  `class-variance-authority`、`clsx`、`tailwind-merge`）、`lucide-react` 图标、
  `cmdk` 命令面板、`sonner` 通知、`@tanstack/react-query` 轮询与缓存失效。
  使用公共 npm registry 的 lockfile（`console-web/package-lock.json`）。
- `console-desktop/`：TypeScript + Electron（macOS `titleBarStyle: 'hiddenInset'`、
  `contextIsolation: true`、`nodeIntegration: false`、带 CSP 的自定义
  `fast-relay-console://` 协议、开发/验证时可用的 `FAST_RELAY_CAPTURE_PATH`
  `capturePage()` 截图钩子），以及 `electron-builder` macOS `.app`/`.dmg` 配置。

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

### Director 控制台 UI（`console-web/` + `console-desktop/`）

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
fast-relay --data-dir .fast-relay serve --role director --listen 127.0.0.1:19480 \
  --internal-secret "$INTERNAL_SECRET" \
  --cors-origin http://127.0.0.1:5173

# 静态构建产物可交给任意 Web 服务器（nginx、python -m http.server 等）：
npm --prefix console-web run build
npx --prefix console-web vite preview --base /ui/ --port 4173

# 2. 可选单机模式：由 Director 二进制挂载 console-web/dist。
fast-relay --data-dir .fast-relay serve --role combined --listen 127.0.0.1:19480 \
  --ui-dir console-web/dist                     # 提供 /ui（并将 / 重定向到 /ui）

# 3. Electron 桌面壳，复用同一份 console-web 构建产物。
npm --prefix console-web run build
npm --prefix console-desktop ci
npm --prefix console-desktop run start           # 原生窗口加载 ../console-web/dist
npm --prefix console-desktop run dev             # Vite dev server + Electron
npm --prefix console-desktop run dist            # electron-builder 打包 macOS .app/.dmg
```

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

`⌘K` / `Ctrl+K` 打开 `cmdk` 模糊命令面板，可搜索 Cell、Endpoint、Lease 以及操作
（`drain <cell>`、`revoke <lease|endpoint>`、`refresh`、`toggle pause`、
`switch director environment`）；`j`/`k` 移动选择，`d` 执行 drain，`r` 执行
revoke，`/` 聚焦过滤，`Esc` 关闭。Drain/Revoke 与错误提示使用 `sonner` toast，
轮询/缓存/暂停以及操作后的缓存失效使用 `@tanstack/react-query`，右侧 Node
Inspector 是 Radix Sheet。分离模式下，控制台通过仅限管理员的代理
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

常用服务端参数（均有对应的 TOML 配置项）：

| 参数 | 默认值 | 含义 |
| --- | --- | --- |
| `--role combined\|director\|cell` | `combined` | 进程角色。 |
| `--listen <addr>` | `127.0.0.1:9000` | HTTP/WebSocket 监听地址（`:0` 会分配临时端口）。 |
| `--data-dir <dir>` | `.fast-relay` | SQLite 数据库 + ES256 签名密钥（`signing-key.pem`）。 |
| `--cell-id <id>` | `cell-local` | Cell 标识（cell 与 combined 角色）。 |
| `--director-url <url>` | - | cell 角色必填。 |
| `--advertise-url <ws-url>` | 由绑定地址推导 | 面向 dialer 的 Cell WebSocket URL。 |
| `--internal-url <http-url>` | 由绑定地址推导 | Director 访问 Cell 的内部 HTTP URL。 |
| `--internal-secret <secret>` | combined 模式随机生成；director/cell 必填 | Director 与 Cell 内部调用共享密钥。 |
| `--admin-secret <secret>` | - | 可选的基于请求头的管理密钥。 |
| `--lease-ttl <secs>` | `30` | 租约令牌 TTL。 |
| `--cell-timeout-ms <ms>` | `5000` | 心跳间隔超过该值时 Director 将 Cell 标记为不健康。 |
| `--heartbeat-interval-ms <ms>` | `500` | Cell 心跳周期。 |
| `--max-splices-per-endpoint <n>` | `4` | 每个 Cell 上每个 endpoint 的并发入站 splice 配额。使用 `mux_v1` 时一条 splice 可承载多条逻辑流，配额设为 `1` 往往已足够。 |
| `--host-timeout-ms <ms>` | `5000` | Cell 等待 host 加入 `OpenSplice` 的时长。 |
| `--cell-capacity <n>` | `1024` | 每个 Cell 的并发 splice 硬上限（同时会对外通告）。 |
| `--tls-cert <pem>` | - | PEM 证书链路径；与 `--tls-key` 同时设置时启用原生 HTTPS + WSS。 |
| `--tls-key <pem>` | - | PEM 私钥路径；必须与 `--tls-cert` 成对设置。 |
| `--control-idle-timeout-ms <ms>` | `75000` | host Control 连接空闲超时（每隔一半时间发送 Ping，超时以关闭码 `1000 control_idle_timeout` 关闭）。 |
| `--max-request-body-bytes <n>` | `1048576` | HTTP 请求体大小上限；超限返回 `413`。 |
| `--rate-limit-global-per-second <n>` | `10000` | 所有客户端共享的认证前全局请求速率。 |
| `--rate-limit-global-burst <n>` | `20000` | 全局令牌桶突发容量。 |
| `--rate-limit-per-ip-per-second <n>` | `500` | 按客户端 IP 的认证前请求速率。 |
| `--rate-limit-per-ip-burst <n>` | `1000` | 按客户端 IP 的令牌桶突发容量。 |
| `--cors-origin <origin>` | - | 允许浏览器跨域访问 Director API 的显式 origin（可重复/逗号分隔；拒绝通配符 `*`；环境变量 `FAST_RELAY_CORS_ORIGIN`）。 |
| `--ui-dir <path>` | - | 可选的预构建 `console-web/dist` 目录，挂载到 `/ui` 且 `/` 重定向到 `/ui`；未设置时不挂载任何 UI 路由（环境变量 `FAST_RELAY_UI_DIR`）。 |
| `--config <file.toml>` | - | 从 TOML 加载默认值；显式 CLI 参数会覆盖文件值。 |

示例 TOML 配置：

```toml
role = "combined"
listen = "127.0.0.1:9000"
data_dir = ".fast-relay"
cell_id = "cell-local"
lease_ttl_secs = 30
cell_timeout_ms = 5000
heartbeat_interval_ms = 500
max_splices_per_endpoint = 4
cell_capacity = 1024
host_timeout_ms = 5000
rate_limit_enabled = true
rate_limit_global_per_second = 10000
rate_limit_global_burst = 20000
rate_limit_per_ip_per_second = 500
rate_limit_per_ip_burst = 1000
max_request_body_bytes = 1048576
request_timeout_ms = 30000
control_idle_timeout_ms = 75000
# tls_cert_path = "cert.pem"
# tls_key_path = "key.pem"
cors_origin = "http://127.0.0.1:5173"
ui_dir = "console-web/dist"
```

环境变量：`FAST_RELAY_DIRECTOR`、`FAST_RELAY_ADMIN_TOKEN`、
`FAST_RELAY_DATA_DIR`、`FAST_RELAY_LOG_FORMAT`（`text` 或 `json`）、
`FAST_RELAY_INTERNAL_SECRET`、`FAST_RELAY_ADMIN_SECRET`、
`FAST_RELAY_TLS_CERT`、`FAST_RELAY_TLS_KEY`、`FAST_RELAY_IDENTITY_KEY`、
`FAST_RELAY_CA_CERT`、`FAST_RELAY_HOST_PUBKEY`、
`FAST_RELAY_HOST_TOKEN`、`FAST_RELAY_CLIENT_TOKEN`、`RUST_LOG`、
`FAST_RELAY_CORS_ORIGIN`、`FAST_RELAY_UI_DIR`。

## CLI 参考

| 命令 | 说明 |
| --- | --- |
| `fast-relay serve [--config file.toml]` | 启动 `combined`、`director` 或 `cell` 服务；Ctrl-C 会优雅关闭。 |
| `fast-relay status` | `GET /v1/admin/status`；输出 JSON（Cell、路由、活跃 lease、吊销计数）。 |
| `fast-relay revoke (--endpoint <id> \| --lease <id>) [--reason <text>]` | 吊销 lease 并实时踢出在途 splice。 |
| `fast-relay cell drain <cell-id> [--deadline-ms <ms>]` | 将 Cell 标记为 draining；可选 deadline 关闭剩余 splice。 |
| `fast-relay token issue --scope client\|host\|admin [--endpoint <id>] [--subject <s>] [--ttl <secs>]` | 使用 `<data-dir>/signing-key.pem` 签发 ES256 能力令牌。 |
| `fast-relay expose --endpoint <id> --target <host:port> --cell <ws-url> --token <host-token> [--max-streams <n>] [--identity-key <path>] [--ca-cert <pem>]` | 运行 `HostAgent`：Control 连接 + E2EE splice host；同时接受 `mux_v1` 与 `raw` 客户端。持久化 host Noise 身份（默认 `<data-dir>/host-identity.key`），并在 stdout 打印 64 位 hex 公钥。 |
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
18. `director_ui`（`crates/relay-core/tests/director_ui.rs`）：`--ui-dir` 在 `/ui`
    静态托管控制台（`/` 重定向、SPA 回退、资源 Content-Type、路径穿越/缺失资源
    `404`），未设置时不挂载 UI 路由，可配置 CORS 响应头与预检并拒绝通配符，
    启动时校验非法 UI 目录，以及仅管理员可访问的跨 Cell 指标代理（未认证 `401`、
    未知 Cell `404`）。
19. `cli_cors_ui`（`crates/relay-cli/tests/cli_cors_ui.rs`）：编译后的
    `fast-relay serve` 使用 `--cors-origin` / `--ui-dir` 参数、TOML `ui_dir` 与
    `FAST_RELAY_CORS_ORIGIN` 环境变量配置。

`crates/relay-cli/tests/cli_admin_smoke.rs` 与 `cli_expose_dial_smoke.rs` 还会执行编译
生成的 `fast-relay` 二进制，覆盖 `serve`、`token issue`、`status`、`revoke`、
`cell drain`、`expose` 和 `dial`。

`crates/relay-proto/tests/generated_ts_drift.rs` 会校验签入的
`console-web/src/generated/` 与 `export_typescript` 输出完全一致。CI 的 Rust job
在不安装 Node 的情况下运行 `cargo fmt`、`cargo clippy --workspace --all-targets --
-D warnings`、`cargo test --workspace` 与 `cargo deny check`；独立的 `console` job
运行 `console-web` 的 `npm ci` + `npm run build`，并以
`ELECTRON_SKIP_BINARY_DOWNLOAD=1` 编译 `console-desktop` 的 TypeScript。

## 协议与 API 接口

- HTTP（Director）：`POST /v1/cells/heartbeat`、`POST /v1/resolve`、
  `GET /v1/admin/status`、`POST /v1/admin/revoke`、
  `POST /v1/admin/cells/{cell_id}/drain`、
  `GET /v1/admin/cells/{cell_id}/metrics`（仅管理员可用的跨 Cell 指标代理）、
  `GET /v1/jwks.json`、`GET /healthz`、`GET /metrics`、
  `POST /v1/internal/leases/verify`（内部密钥）。
- 可选挂载的 Director 控制台（`--ui-dir`）：`GET /` 重定向到 `/ui`；
  `GET /ui` 与 `GET /ui/*` 提供本地 `console-web/dist` 产物并支持 SPA 回退。
  未设置 `--ui-dir` 时不挂载这些路由。仅在显式配置 `--cors-origin` 时返回 CORS
  响应头。
- WebSocket（Cell）：`GET /v1/control?endpoint=...`（host 控制连接）、
  `GET /v1/splice?splice_id=...`（拨号方）、`GET /v1/splice/host?splice_id=...&endpoint=...`
  （host 加入）、`POST /v1/internal/revoke`、`POST /v1/internal/drain`。
- 能力 scope：`client_connect`（仅 resolve）、`host_control`（仅控制连接与 host splice
  注册）、`lease_splice`（单次 Cell splice，短期 TTL）、`admin`（status/revoke/drain）。
  令牌绑定 scope 与 endpoint；lease 还额外绑定 cell。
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
  应按 root 凭证同等保护。host Noise 身份密钥保存在 `<data_dir>/host-identity.key`
  （可用 `--identity-key` 覆盖），同样需要严格保护。`internal_secret` 在分离角色中
  必填，用于认证 Director 与 Cell 之间的调用；`admin_secret` 可作为管理 JWT 的可选
  替代。切勿在示例中复用生产密钥，也不要提交密钥。
- **吊销与 drain 语义**：吊销会更新持久化 lease 状态，并同步向受影响的 Cell 推送
  内存取消信号；可达的 Cell 会立即踢出匹配的活跃 splice（关闭码 4001/4002）。如果某
  Cell 不可达，则无法远程踢出其上的在途 splice，但该 Cell 恢复连接后，针对已吊销
  lease 的新 splice 会被 Director 的 lease 校验拒绝。Drain 会立即停止新 splice，并在
  可选 deadline 到期后关闭剩余 splice。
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
  `fast_relay_rate_limited_total{scope="ip|global"}`。HTTP 请求体默认上限 1 MiB
  （`--max-request-body-bytes`，超限返回 `413`），请求默认 30 秒超时；Control
  WebSocket 帧上限 64 KiB，splice 帧上限 32768+16 字节；空闲 host Control 连接默认
  75 秒后关闭（`--control-idle-timeout-ms`），自动清理失联 host。目前仍不包含分布式
  限流器或按令牌限流。
- **可观测性**：`/healthz`、`/metrics` 与 `/v1/jwks.json` 无需认证。`/metrics` 由
  `prometheus-client` 渲染，计数器带 `role` 标签，限流拒绝带 `scope` 标签，并提供
  `fast_relay_resolve_duration_seconds` 直方图；只包含计数/延迟，不含负载或令牌。
  请据此限制网络访问。
- **存储**：SQLite 存储 Cell 记录、路由、lease 元数据（ID、endpoint、Cell、subject、
  时间戳、吊销时间戳）以及吊销原因；不存储负载或私有应用数据。`RelayStore` trait
  有意设计为 object-safe，以便替换为 PostgreSQL 后端。

## 许可证

Apache-2.0。见 [LICENSE](LICENSE)。
