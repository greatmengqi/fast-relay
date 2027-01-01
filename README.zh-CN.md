[English](./README.md) | 简体中文

# fast-relay

基于 Rust 的零入站、端到端加密盲中继控制面与数据面。

`fast-relay` 让私有服务（**host**）无需在宿主机网络上开放任何监听端口，即可暴露本地
TCP 目标。host 主动向外拨号连接到中继 **Cell**，客户端向 **Director** 申请短期
lease，Cell 将两条 WebSocket 连接拼接转发，但始终只能看到密文帧。每次拼接的端到端
加密（E2EE）密钥由 host 与客户端直接协商。

- **host 零入站**：host 只建立出站 WebSocket 连接。
- **盲中继**：完成一小段 JSON 握手后，Cell 只转发 ChaCha20-Poly1305 密文记录，
  从不持有数据面密钥或明文。
- **单 Splice 多路复用（`mux_v1`）**：一条 E2EE splice 可承载多条并发逻辑 TCP 流，
  每条流拥有独立流控、半关闭与按流 Reset。旧的 raw 单流客户端会自动协商回 `raw`，
  Cell 对流与多路复用帧仍然完全无感知。
- **能力安全**：ES256（P-256）JWT 绑定单个 scope 和单个 endpoint；短期 lease 绑定
  单个 Cell；支持实时吊销、drain 与配额限制。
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
| `relay-sdk` | `crates/relay-sdk` | `HostAgent`、`ClientDialer`、`MuxSession`/`MuxStream`/`MuxTunnel`、X25519/HKDF/ChaCha20-Poly1305 记录层与 WebSocket TLS 配置。 |
| `relay-cli` | `crates/relay-cli` | `fast-relay` 二进制：`serve`、`status`、`revoke`、`cell drain`、`token issue`、`expose`、`dial`。 |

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
```

环境变量：`FAST_RELAY_DIRECTOR`、`FAST_RELAY_ADMIN_TOKEN`、
`FAST_RELAY_DATA_DIR`、`FAST_RELAY_LOG_FORMAT`（`text` 或 `json`）、
`FAST_RELAY_INTERNAL_SECRET`、`FAST_RELAY_ADMIN_SECRET`、
`FAST_RELAY_HOST_TOKEN`、`FAST_RELAY_CLIENT_TOKEN`、`RUST_LOG`。

## CLI 参考

| 命令 | 说明 |
| --- | --- |
| `fast-relay serve [--config file.toml]` | 启动 `combined`、`director` 或 `cell` 服务；Ctrl-C 会优雅关闭。 |
| `fast-relay status` | `GET /v1/admin/status`；输出 JSON（Cell、路由、活跃 lease、吊销计数）。 |
| `fast-relay revoke (--endpoint <id> \| --lease <id>) [--reason <text>]` | 吊销 lease 并实时踢出在途 splice。 |
| `fast-relay cell drain <cell-id> [--deadline-ms <ms>]` | 将 Cell 标记为 draining；可选 deadline 关闭剩余 splice。 |
| `fast-relay token issue --scope client\|host\|admin [--endpoint <id>] [--subject <s>] [--ttl <secs>]` | 使用 `<data-dir>/signing-key.pem` 签发 ES256 能力令牌。 |
| `fast-relay expose --endpoint <id> --target <host:port> --cell <ws-url> --token <host-token> [--max-streams <n>]` | 运行 `HostAgent`：Control 连接 + E2EE splice host；同时接受 `mux_v1` 与 `raw` 客户端。 |
| `fast-relay --director <http-url> dial --endpoint <id> --listen <host:port> --token <client-token> [--mode mux\|raw] [--max-streams <n>]` | 本地 TCP 监听器；默认 `mux` 让本地连接共享一条按需建立的 splice，`raw` 则每条连接单独 resolve 并拨号。 |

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

`crates/relay-cli/tests/cli_admin_smoke.rs` 与 `cli_expose_dial_smoke.rs` 还会执行编译
生成的 `fast-relay` 二进制，覆盖 `serve`、`token issue`、`status`、`revoke`、
`cell drain`、`expose` 和 `dial`。

## 协议与 API 接口

- HTTP（Director）：`POST /v1/cells/heartbeat`、`POST /v1/resolve`、
  `GET /v1/admin/status`、`POST /v1/admin/revoke`、
  `POST /v1/admin/cells/{cell_id}/drain`、`GET /v1/jwks.json`、`GET /healthz`、
  `GET /metrics`、`POST /v1/internal/leases/verify`（内部密钥）。
- WebSocket（Cell）：`GET /v1/control?endpoint=...`（host 控制连接）、
  `GET /v1/splice?splice_id=...`（拨号方）、`GET /v1/splice/host?splice_id=...&endpoint=...`
  （host 加入）、`POST /v1/internal/revoke`、`POST /v1/internal/drain`。
- 能力 scope：`client_connect`（仅 resolve）、`host_control`（仅控制连接与 host splice
  注册）、`lease_splice`（单次 Cell splice，短期 TTL）、`admin`（status/revoke/drain）。
  令牌绑定 scope 与 endpoint；lease 还额外绑定 cell。
- 关闭码：`4001` 已吊销、`4002` draining、`4003` 配额（历史遗留常量）、
  `4009` 已被取代、`4401` 未认证、`4403` 禁止、`4404` endpoint 离线/host 已断开、
  `4408` host 超时、`4400` 协议错误。
- E2EE 记录层：在 JSON 握手帧中交换 X25519 临时密钥，使用 HKDF-SHA256 派生双向密钥，
  salt 同时包含双方公钥、splice id 与协商得到的帧模式标签，采用 ChaCha20-Poly1305、
  96 位确定性计数器 nonce 以及绑定 splice 的 AAD。单块明文最大 32 KiB。
- 帧模式协商：`ClientHello`/`ServerHello` 携带 `mode`（`raw` 或 `mux_v1`；旧对端缺省
  字段解码为 `raw`）。host 回显请求的模式，dialer 遇到不匹配会直接拒绝而不会静默
  降级，模式标签也会绑定进 HKDF transcript salt。
- Mux 层（`mux_v1`）：13 字节二进制头部（类型、stream id、arg、payload 长度），支持
  `Open`、`Data`、`Fin`、`Reset`、`WindowUpdate` 与 `GoAway` 帧，全部加密在 E2EE
  记录内部；每个编码帧不超过 32 KiB 并自动切片。客户端 stream id 从 1 开始按 2 单调
  递增。每条流有独立的 256 KiB 初始收发窗口，接收方消费过半后发送 `WindowUpdate`，
  从而限制内存并避免队头阻塞。默认 `max_concurrent_streams` 为 128。

## 安全边界（V1 MVP）

在暴露任何敏感内容前请先阅读本节。

- **零入站与盲中继**由架构本身强制保证：host 只发起出站 WebSocket，Cell 只转发不透明
  二进制帧。握手帧是明文 JSON 元数据（版本、splice id、临时 X25519 公钥）；应用负载
  在到达 Cell 之前就已加密，测试中的 Cell 流量观察器确认转发帧中不会出现明文标记。
- **V1 的 E2EE 不认证 endpoint 身份。** 目前没有长期 host 身份密钥、配对或密钥固定
  （key pinning）。握手可以抵御被动网络观察者，提供机密性与前向保密，并绑定记录到
  splice id 以防跨 splice 重放；但**恶意或被攻陷的 Cell** 位于握手路径中，可能对
  X25519 交换发起主动中间人攻击。在 V1 中请将 Cell 视为在完整性与真实性上可信；
  host 身份认证是后续计划。
- **传输加密取决于部署方式。** 服务端为本地开发接受 `ws://` 和 `http://`，同时也
  支持 `wss://`/`https://`。生产环境请将 Cell/Director 置于 TLS 终止之后，或使用
  `wss`/`https`；否则 bearer 令牌和内部密钥会以明文传输。
- **密钥**：ES256 签名密钥保存在 `<data_dir>/signing-key.pem`，在 Unix 上仅属主可读，
  应按 root 凭证同等保护。`internal_secret` 在分离角色中必填，用于认证 Director 与
  Cell 之间的调用；`admin_secret` 可作为管理 JWT 的可选替代。切勿在示例中复用生产
  密钥，也不要提交密钥。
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
  `--max-streams`。V1 不包含分布式限流器或按令牌限流。
- **可观测性**：`/healthz`、`/metrics` 与 `/v1/jwks.json` 无需认证（Prometheus 指标
  仅包含计数器，不含负载或令牌）。请据此限制网络访问。
- **存储**：SQLite 存储 Cell 记录、路由、lease 元数据（ID、endpoint、Cell、subject、
  时间戳、吊销时间戳）以及吊销原因；不存储负载或私有应用数据。`RelayStore` trait
  有意设计为 object-safe，以便替换为 PostgreSQL 后端。

## 许可证

Apache-2.0。见 [LICENSE](LICENSE)。
