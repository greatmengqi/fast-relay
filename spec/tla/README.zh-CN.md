[English](./README.md) | 简体中文

# 高可用协议的 TLA+ 规约

五个可执行的 TLA+ 模型，覆盖多个无状态 Director 共享一个 Store、Cell 会故障、
排空与重启时，保证 fast-relay 正确性的控制面协议。每个模型都对照 Rust 代码写成：
文件头列出它依据的函数，变量就是这些函数读写的行与字段，它依赖的每条协议规则都是
一个可以关掉的开关。TLC 在有界配置内穷举检查每个模型，并检查 28 个变异体：关掉
一条规则后的同一模型，TLC 必须给出反例拒绝它。

| 模型 | 协议 | 不同状态数 | 抓到的变异体 |
|---|---|---:|---:|
| [`RouteEpochFencing`](./RouteEpochFencing.tla) | 安置、route epoch、seat 隔离、lease 判定 | 68,736 | 4 |
| [`CellEvacuation`](./CellEvacuation.tla) | drain generation、迁移、容量、deadline、undrain | 74,942 | 6 |
| [`RevokeConvergence`](./RevokeConvergence.tla) | 吊销推送、心跳对账、保留期 | 171,249 | 7 |
| [`AdmissionSelectorCAS`](./AdmissionSelectorCAS.tla) | Cell 准入选择器的 compare-and-set | 52,494 | 5 |
| [`JwksKeyRotation`](./JwksKeyRotation.tla) | 密钥轮换与 Cell 侧密钥跟随器 | 31,390 | 6 |

## 运行

```sh
bash scripts/run-tla-check.sh                  # 5 个模型与 28 个变异体
bash scripts/run-tla-check.sh CellEvacuation   # 单个模型及其变异体
```

需要 Java 11 或更高版本以及 `curl`。首次运行会从 `tlaplus/tlaplus` 的 release 下载
`tla2tools.jar` v1.8.0 到 `$TMPDIR/fast-relay-tla` 并校验 SHA-256，仓库内不提交任何
二进制。整套检查在笔记本上约一分钟。

| 变量 | 含义 |
|---|---|
| `JAVA` | Java 可执行文件，默认取 `PATH` 上的 `java` |
| `TLA_CACHE_DIR` | `tla2tools.jar` 的存放目录 |
| `TLA_WORKERS` | 通过性检查使用的 TLC worker 线程数，默认 `auto` |
| `TLA_LOG_DIR` | 保留每次运行的完整 TLC 输出 |

运行以 `TLA+ check: PASS (33 runs)` 结束；失败时输出 `FAIL` 以及每个失败项的 TLC
输出末尾。`.github/workflows/tla.yml` 在 `spec/tla/`、脚本或 workflow 变更时，用
Temurin JDK 17 运行同一个脚本。

## 模型如何被检查

模型依赖的每条协议规则都是一个布尔常量。

- `<Model>.cfg` 把所有规则设为 `TRUE`。TLC 不得发现不变式违反、性质违反或死锁。
- `<Model>_Buggy_<Rule>.cfg` 恰好改动一个常量，并在 `\* EXPECT:` 行写明 TLC 必须报告
  被违反的性质。TLC 没有带着反例轨迹报告该性质，脚本就失败。变异体用单 worker
  检查，所以安全性反例是最短的且每次运行相同；活性反例是一个 lasso，长度可能变化。

性质分三类：

- **invariant（不变式）**：关于状态的谓词；
- **action（动作性质）**：`[][...]_vars`，关于单步的安全性质，用于约束"一步可以做
  什么"；
- **temporal（时序性质）**：活性性质，只在模型 `Fairness` 公式声明的弱公平性下成立。

## 模型与代码如何保持一致

1. **可追溯性。** 每个 `.tla` 文件头列出它依据的函数，下文各节把变量和规则对应到
   这些函数。
2. **变异体。** `_Buggy_` 配置里被关掉的规则对应代码里的一处守卫；反例就是去掉这处
   守卫后会发生的事。
3. **一致性测试。** 随机游走驱动真实的 store、Cell 和密钥跟随器，自己记一份"发生了
   什么"的账，每一步之后检查模型的性质。每个测试都验证过：把它对应的守卫从代码里
   去掉，测试就失败。

| 测试 | 把代码约束到 |
|---|---|
| `relay-store/tests/spec_conformance.rs` `routes_keep_the_invariants_of_route_epoch_fencing` | `MonotonicEpoch`、`RouteWithinHighWater`、`EpochNamesOneCell`、`NoSplitBrainAdmission`、`join_effects` 的隔离规则、`ExactCapacityAccounting` |
| … `drain_decisions_keep_the_generation_order_of_cell_evacuation` | 每个决定一个 generation，每次心跳都以最新决定应答 |
| … `reconciliation_keeps_the_invariants_of_revoke_convergence` | 时钟偏差下的 `NoFalseEvictionOfUnrevokedSplice` 与 `RevokedLeaseEventuallyClosed` 的安全性部分 |
| … `selector_changes_keep_the_invariants_of_admission_selector_cas` | `AdmissionSelectorCAS` 的全部性质 |
| `relay-store/tests/store_contract.rs` `concurrent_placements_of_different_hosts_never_exceed_max_hosts` | 并发下的 `ExactCapacityAccounting` |
| … `revocation_reconcile_trusts_the_lease_row_over_clocks` | 规则 `ReconcileReadsLeaseRow` 与 `PurgeKeepsJudgedRows` |
| `relay-core/tests/drain_ordering.rs`（4 个测试） | `ApplyDecision`、`NoPostUndrainEviction` |
| `relay-core/src/test/auth.rs` `the_key_follower_walks_in_step_with_the_jwks_key_rotation_model` | 校验器状态逐字段一致，以及 `JwksKeyRotation` 的全部不变式 |
| `relay-core/src/test/config.rs` `a_cached_key_set_is_trusted_at_least_until_the_refresh_that_replaces_it` | `FreshWhileAnswered` 所需的配置约束 |

store 的测试始终在 SQLite 上运行；设置了 `FAST_RELAY_TEST_POSTGRES_URL` 时（CI 即
如此）也在 PostgreSQL 上运行。

## RouteEpochFencing

一个 endpoint 及其 Host，由两个 Director 安置。

| 模型 | 代码 |
|---|---|
| `route`、`highWater` | `routes` 行、`route_epochs.epoch` |
| `storeSeat[c]` | `seats` 行及其 `fenced_at_ms` |
| `healthy[c]`、`draining[c]` | `cell_is_live`、`cells.draining` |
| `cellSeat[c]` | `cell/mod.rs` 中的 `SeatEntry.route_epoch` |
| `AssignRead`、`AssignFinish` | `Engine::assign_route`：无锁读、`keeps_placement`，然后是 `lock_endpoints` 之下的 `assign_tx` |
| `HostConnect` | `control_terms`、`CellState::seat` |
| `Resolve`、`Splice` | `resolve_route`；`CellState::reserve` 与 `judge_lease` |
| `ReportSeat`、`DeliverReport`、`CloseFenced` | seat feed、`join_effects`、`heartbeat_once` 中的 `fenced_seats` |
| `PurgeDeadCell` | `purge` |

已安置且其 Cell 存活、未排空的 Host 由一次无锁读应答。否则取得该 endpoint 的互斥锁，
迁移 Host，epoch 变为 `max(高水位, route epoch) + 1`。Cell 凭一张绑定到该 Cell 的
签名 ticket 让 Host 落座，不询问 Director，所以针对已迁走的 placement 的 ticket 要到
seat 被上报时才被发现：它被隔离，Cell 将其关闭。splice 只有在 Director 对照 route
判定其 lease 之后才会被接纳。

边界：2 个 Director，2 个 Cell，1 个 Dialer，1 次崩溃或误判，每个 Cell 至多排空一次
且不排空最后一个，2 条在途 seat report。

| 性质 | 类别 | 陈述 |
|---|---|---|
| `TypeOK` | invariant | 所有变量保持在其类型内 |
| `MonotonicEpoch` | action | 高水位永不下降；route 永不被更低 epoch 的 route 取代，换到另一个 Cell 时 epoch 严格更高 |
| `RouteWithinHighWater` | invariant | route 永不超出已签发的 epoch |
| `EpochNamesOneCell` | invariant | 任何两张 ticket、lease、seat、report 或读到的值，都不会在同一 epoch 指向不同 Cell |
| `NoSplitBrainAdmission` | invariant | 只要 splice 可以被接纳，接纳它的就是当时 route 指向的 `(cell, epoch)` |
| `HostEventuallyServed` | temporal | Host 最终落座在 route 指向之处，且该 Cell 运行中、存活、未排空 |
| `EventualFailover` | temporal | 排空中的 Cell 最终既不持有 route 也不持有 Host；结合 `MonotonicEpoch`，Host 此时落座于严格更高的 epoch |

| 变异体 | 去掉的规则 | 违反 | 轨迹 |
|---|---|---|---:|
| `AssignWithoutEndpointLock` | 迁移在 endpoint 互斥锁之下读写 | `EpochNamesOneCell` | 5 个状态 |
| `VerifyIgnoresEpoch` | `judge_lease` 要求当前的 `(cell, epoch)` | `NoSplitBrainAdmission` | 9 个状态 |
| `StaleSeatReportTakesRoute` | 上报的 seat 只有 epoch 更高时才接管 route | `MonotonicEpoch` | 9 个状态 |
| `DrainLeavesHostSeated` | 排空中的 Cell 通知 Host 去申请 placement | `EventualFailover` | lasso |

抽象：seat 以其 epoch 命名，而非 Cell 的 generation 计数器；seat report 无论顺序都会
被应用，这覆盖了延迟的分页与过期的快照；故障检测是 Store 的一个事件，可能对也可能
错；Cell 自身的排空标志即 Store 的；判定 lease 与登记 splice 是同一步。

## CellEvacuation

一个 Cell（Source）的撤离。

| 模型 | 代码 |
|---|---|
| `decision` | `cells.draining`、`cells.drain_generation`，由 `set_drain` 以 `RETURNING` 写入 |
| `inbox` | `CellDrainRequest.generation`（推送）与 `HeartbeatResponse.drain_generation` |
| `applied`、`timer` | `cell/mod.rs` 中的 `Drain { draining, generation, timer }` |
| `ApplyDecision`、`TimerFire` | `CellState::set_drain`、`finish_drain` |
| `route`、`other[c]`、`Hosts(c)` | `routes`；`assigned_routes` 由它计数得出 |
| `MoveRead`、`MoveCommit` | `assign_tx`：`candidates`，然后 `lock_host_slots` 并写入 route |
| `HostConnect` | `CellState::seat`（`cell_draining`、`cell_full`） |
| `AdmitSplice` | `CellState::reserve`、`judge_lease` |
| `ReportSeat`、`DeliverReport` | `join_effects`、`fenced_seats` |

每次 drain 与 undrain 都先被记录，并在记录它的那条语句里得到下一个 generation。它以
推送的形式、也在每次心跳应答里到达 Source，顺序任意、次数任意；Source 丢弃比当前
生效决定更旧的决定。Host 的迁移与其他任何 Host 的安置是同一条路径：不做任何预留。
Cell 上的 Host 数由 route 计数得出，并在写入 route 之前，在该 Cell 的安置锁之下重新
计数。Target 在 Host 落座前失效时，下一次安置会离开它：若 Source 存活且已不再排空则
回到 Source，否则去往另一个 Cell。

边界：3 个 Cell 各容纳 1 个 Host，每个 Cell 1 条 splice，2 次排空决定（含重复排空），
1 次故障（崩溃、关闭准入或另一个 Host 到来），1 条在途 seat report。

| 性质 | 类别 | 陈述 |
|---|---|---|
| `TypeOK` | invariant | 所有变量保持在其类型内 |
| `NoPostUndrainEviction` | invariant | deadline 只会代表 Source 见过的最新决定关闭 splice；已被 undrain 或被替换的排空，其计时器永不关闭 splice |
| `NoStaleSourceResurrection` | action | 迟到的 seat report 不会复活旧的 `(cell, epoch)` |
| `ExactCapacityAccounting` | invariant | 无论安置如何交错，任何 Cell 得到的 Host 都不超过它能容纳的数量 |
| `NoNewAdmissionWhileDraining` | action | Source 排空期间，没有任何一步在其上新开 splice |
| `EventualCellQuiescence` | temporal | 持续排空的 Source 最终没有 splice、没有 seat、没有 route |

| 变异体 | 去掉的规则 | 违反 | 轨迹 |
|---|---|---|---:|
| `StaleDecisionReapplied` | `set_drain` 丢弃低于当前 generation 的决定 | `NoPostUndrainEviction` | 10 个状态 |
| `UndrainKeepsTimer` | 应用 undrain 会取消 deadline 计时器 | `NoPostUndrainEviction` | 10 个状态 |
| `StaleSeatReportTakesRoute` | 上报的 seat 只有 epoch 更高时才接管 route | `NoStaleSourceResurrection` | 6 个状态 |
| `PlacementWithoutCellLock` | 安置在 Cell 的锁之下重新计数 | `ExactCapacityAccounting` | 8 个状态 |
| `DrainingAdmitsSplice` | `reserve` 以 `503 cell_draining` 应答 | `NoNewAdmissionWhileDraining` | 6 个状态 |
| `DrainWithoutDeadline` | 应用排空会启动 deadline 计时器 | `EventualCellQuiescence` | lasso |

`PlacementWithoutCellLock` 是代码里曾经存在的竞态：两个不同 Host 的安置各自只持有
自己 endpoint 的互斥锁，读到同一个 Host 计数，于是都向只剩一个位置的 Cell 写入了
route。

抽象：其他 Host 只表现为每个 Cell 上的一个计数；只为 Source 建模排空状态；每次排空
都有 deadline，其计时器是一个启动后任意时刻都可能触发的令牌，这覆盖了包括零在内的
所有宽限期；崩溃与其被发现是同一步。`finish_drain` 还会检查 Cell 是否仍在排空；模型
只依赖令牌本身，所以代码比模型所需多一道守卫。

## RevokeConvergence

一个 endpoint，其 splice 运行在一个 Cell 上。

| 模型 | 代码 |
|---|---|
| `row[l]`、`marked[l]` | `leases` 行、`leases.revoked_at_ms` |
| `revoked`、`record` | `revoke_endpoint` 或 `revoke_lease` 写入的 `revocations` 行 |
| `stampLe[l]` | `revoked_among` 中的 `r.revoked_at_ms >= a.issued_at_ms` |
| `Revoked(l)`、`Reconcile` | `revoked_among` |
| `PurgeLease`、`RetentionGC` | `purge` |
| `queue`、`flying`、`PushStart`、`PushFail` | `fan_out_revoke`：`for_each_concurrent(revoke_concurrency)`、`revoke_cell_timeout_ms` |
| `PushDeliver` | `apply_revoke`、`kick` |
| `HeartbeatSend`、`HeartbeatAnswer` | `heartbeat_request`（`active_leases`）、`heartbeat_once` |

一次吊销指向 endpoint 或某个 lease。它先被提交：它覆盖且仍然 live 的 lease 的行被
标记，并写入一条记录。Cell 列出的 lease 里哪些已被吊销，只要 lease 行还在，就从行上
读取。endpoint 级吊销也会终止那些 lease 已经过期、或者行已不存在的 splice，对这些
splice 要比较签发时间与吊销时间。这两个时间戳来自不同 Director 的时钟，而一毫秒内
可以发生不止一件事，所以对于在吊销前后很近的时间签发的 lease，时间戳的先后并不等于
事件的先后。因此只要某条保留中的吊销仍可能对一条 lease 行判断错误，维护任务就保留
这条行。

边界：2 个 Cell，2 个 lease（其中一个只在吊销之后才签发），1 次吊销，同时 1 个推送，
1 次 Cell 故障。

| 性质 | 类别 | 陈述 |
|---|---|---|
| `TypeOK` | invariant | 所有变量保持在其类型内 |
| `NoFalseEvictionOfUnrevokedSplice` | invariant | 对账只关闭被吊销覆盖的 lease 的 splice：不关闭仅仅过期的，也不关闭吊销之后才签发的 |
| `FanOutWithinConcurrency` | invariant | 扇出占用的槽位永不超过 `revoke_concurrency` |
| `RevokedLeaseEventuallyClosed` | temporal | 每个被覆盖 lease 的 splice 最终被关闭；推送没有任何公平性假设，可以全部丢失 |
| `HungCellDoesNotBlockHealthyPush` | temporal | 发往永不应答的 Cell 的推送会归还槽位，所以每个推送都能得到一个 |

| 变异体 | 去掉的规则 | 违反 | 轨迹 |
|---|---|---|---:|
| `ExpiryTreatedAsRevoke` | 对账依据吊销，而不是"不再 live" | `NoFalseEvictionOfUnrevokedSplice` | 6 个状态 |
| `StampsDecideFalseEviction` | `revoked_among` 先读 lease 行，再比较时间戳 | `NoFalseEvictionOfUnrevokedSplice` | 6 个状态 |
| `StampsDecideMissedRevocation` | 同一条规则 | `RevokedLeaseEventuallyClosed` | lasso |
| `PurgeForgetsJudgedRow` | `purge` 保留仍被某条保留中的吊销用来判断的行 | `NoFalseEvictionOfUnrevokedSplice` | 8 个状态 |
| `NoHeartbeatReconcile` | 心跳应答携带 `revoked_lease_ids` | `RevokedLeaseEventuallyClosed` | lasso |
| `PushWithoutDeadline` | 推送至迟在 `revoke_cell_timeout_ms` 结束 | `HungCellDoesNotBlockHealthyPush` | lasso |
| `EarlyRetentionGC` | 吊销记录存活超过保留期 | `RevokedLeaseEventuallyClosed` | lasso |

两个 `StampsDecide…` 变异体就是代码原先的行为：它只比较时间戳而不读 lease 行，于是
会关闭与 endpoint 吊销同一毫秒签发的 lease，又会漏掉被更快的时钟打戳的已吊销 lease。

抽象：时间戳只用规则读取的那一个事实建模，即 lease 的签发时间戳是否不晚于吊销的时间
戳；对于吊销前已过期的 lease 这是确定的，对于在吊销附近签发的 lease 则是任意的；
保留期长于存活 Cell 的一次心跳往返，模型没有时钟，用这个保证来表示保留期；心跳应答
在计算出它的那一步被应用。

## AdmissionSelectorCAS

| 模型 | 代码 |
|---|---|
| `admission`、`generation`、`selAttempt` | `cells.admission`、`admission_selector` 行 |
| `SetAdmission` | `set_admission_tx`（generation 大于 0 后以 `BoundaryActive` 拒绝） |
| `Propose`、`Submit` | `apply_admission`：`decide_intent`、`decide_apply`、`write_selector … WHERE generation = $5` |
| `cas[d].read` | `expected_membership_sha256`、`require_fingerprint` |
| `Place`、`Reconnect` | `assign_tx`：带 `migrating_from` 的 `choose_cell`、`keeps_placement` |
| `fit[c]` | `cell_is_live` 且未排空 |

在运维方的第一次变更之前，Cell 的状态可以被直接设置而 generation 不变，所以在
generation 0 上的变更还必须指明它读到的成员关系。此后成员关系只能通过对 generation
的 compare-and-set 改变，每次变更都记录在一个 attempt id 下，丢失应答的调用方会重放
同一个 attempt。没有 route 的 Host 去往 `general` Cell。其 Cell 不存活或正在排空的
Host 被迁移到 `general` 或 `migration_only` Cell。其 Cell 存活的 Host 保有它，无论其
准入状态如何。

边界：2 个 Director，初始 1 个 general Cell 与 1 个 migration-only Cell，1 个 Host，
3 次选择器变更，1 次直接设置，1 次 Cell 故障。

| 性质 | 类别 | 陈述 |
|---|---|---|
| `TypeOK` | invariant | 所有变量保持在其类型内 |
| `SingleWinnerPerGeneration` | action | 安装一个 attempt 的那一步恰好把 generation 加一 |
| `ChangeReplacesWhatItRead` | action | 提交的变更恰好替换其发起者读到的成员关系，在 generation 0 上也是如此 |
| `NoLegacyCellReEnable` | action | 首次变更之后，被退役为 `existing_only` 的 Cell 永不重新开放 |
| `StickyPreservedAcrossUpdates` | action | 已有 Cell 的 Host 只有在其 Cell 不存活或正在排空时才会被换到另一个 |
| `NewPlacementOnlyOnGeneral` | action | 原本没有 Cell 的 Host，被安置到在该事务中为 `general` 的 Cell |
| `EveryAttemptDecided` | temporal | 每个 attempt 都会得到应答 |
| `ContendedGenerationAdvances` | temporal | 首次变更之后，存在可接受 attempt 竞争的 generation 终将被越过 |

| 变异体 | 去掉的规则 | 违反 | 轨迹 |
|---|---|---|---:|
| `NoGenerationCheck` | `write_selector` 只在变更读到的 generation 上写入 | `SingleWinnerPerGeneration` | 6 个状态 |
| `NoFingerprintAtGenerationZero` | generation 0 上的变更指明它读到的成员关系 | `ChangeReplacesWhatItRead` | 4 个状态 |
| `LegacyReenabled` | 首次变更之后，`existing_only` 的 Cell 保持不变 | `NoLegacyCellReEnable` | 5 个状态 |
| `NewHostOnMigrationOnly` | `choose_cell` 只把 `migration_only` Cell 给迁移中的 Host | `NewPlacementOnlyOnGeneral` | 2 个状态 |
| `StickyOnlyOnGeneral` | `keeps_placement` 不看准入状态 | `StickyPreservedAcrossUpdates` | 6 个状态 |

抽象：Cell 集合固定（没有新 Cell 的心跳，没有 `add_migration_cells`）；成员关系只存
一份，所以没有需要拒绝的成员关系漂移；一次提议只改变它读到的成员关系中的一个 Cell；
每个 attempt 的应答至多丢失一次；运维方始终保留一个 `general` Cell。

## JwksKeyRotation

| 模型 | 代码 |
|---|---|
| `loaded`、`keys`、`fetchedAgo`、`failed` | `JwksState::{Unloaded, Loaded { keys, fetched_at, failed_at }}` |
| `backoff`、`nextBackoff` | `Unloaded` 的 `retry_at` 与 `backoff`；`Loaded` 的 `failed_at + retry_cooldown` |
| `Accepts(c, k)` | `JwksVerifier::verify` 中的 `known && !stale` |
| `Fetch` | `JwksVerifier::fetch` |
| `Refresh`、`RefreshDue` | `JwksVerifier::run_refresher` |
| `VerifyToken` | `verify` 的按需抓取（`cooling`、`just_fetched`） |
| `ColdStart` | `JwksVerifier::new` |
| `Jwks` | `TokenAuthority::jwks` |

Director 用一把密钥签名，并分两步轮换：先把新签名密钥与旧密钥一同发布，再停止发布
旧密钥。端点可能返回 `503`。Cell 在首次成功抓取前是 `Unloaded`，并在一个会倍增到
上限的短暂停顿后重试。成为 `Loaded` 之后，抓取失败会进入冷却，并继续使用缓存的密钥，
但仅限其年龄小于 `MaxStale` 期间。刷新任务在一次成功后的刷新间隔到期时抓取；令牌
携带缓存无法判定的 kid 时抓取一次。

时间是离散的。校验器只读取与 `now` 的差值，所以模型把 `fetched_at` 存成年龄，把
`retry_at` 与 `failed_at` 存成倒计时。时间不会越过一次已到期的刷新。令牌即其 kid，
不变式在每个可达状态、对每个 kid（包括任何 Director 都未发布过的 kid）成立。校验器
自身的记账与事实真相分开保存：这次进程实例真正被下发过什么，以及是多久之前。

边界：2 个 Cell，3 把密钥，停顿先 1 后 2，刷新间隔 2，冷却 3，`MaxStale` 4 个 tick，
1 次中断，1 次冷启动；Cell 启动时端点可能尚未就绪。

| 性质 | 类别 | 陈述 |
|---|---|---|
| `TypeOK` | invariant | 所有变量保持在其类型内 |
| `ColdBootFailsClosed` | invariant | 这次进程实例首次成功抓取之前，不接受任何令牌 |
| `UnloadedNeverEntersLongCooldown` | invariant | 在首次成功抓取之前，下一次尝试的间隔永不超过短停顿的上限 |
| `BoundedStaleWindow` | invariant | 真实抓取时间早于 `MaxStale` 的密钥，不用于接受任何令牌 |
| `UnknownKidFailsClosed` | invariant | 只接受最近一次下发给该 Cell 的密钥集中的 kid |
| `FreshWhileAnswered` | invariant | 上一次抓取得到应答的 Cell 永不持有过期的密钥集，因此保持 ready |
| `EventualKeyPickup` | temporal | 端点持续可用后，每个 Cell 最终恰好持有已发布的密钥集 |

| 变异体 | 去掉的规则 | 违反 | 轨迹 |
|---|---|---|---:|
| `ColdStartKeepsKeys` | `JwksVerifier::new` 以 `Unloaded` 开始 | `ColdBootFailsClosed` | 3 个状态 |
| `UnloadedLongCooldown` | `Unloaded` 时抓取失败绝不启动冷却 | `UnloadedNeverEntersLongCooldown` | 2 个状态 |
| `FailedFetchRenewsAge` | 抓取失败不改动 `fetched_at` | `BoundedStaleWindow` | 11 个状态 |
| `FetchMergesKeys` | 抓取到的密钥集替换缓存 | `UnknownKidFailsClosed` | 7 个状态 |
| `NoPeriodicRefresh` | `run_refresher` 无需等待令牌就会抓取 | `EventualKeyPickup` | lasso |
| `StaleBeforeRefresh` | `RefreshInterval <= MaxStale`（是配置，不是规则） | `FreshWhileAnswered` | 8 个状态 |

`StaleBeforeRefresh` 是代码曾经接受的一种配置：`jwks_max_stale_ms` 小于
`jwks_refresh_interval_ms` 时，尽管 Director 应答了每一次刷新，Cell 仍会在每次刷新
之前报告自己未就绪。`ServerConfig::validate` 现在拒绝这种配置。

抽象：抓取不耗时，所以校验时加在刷新间隔上的单次请求期限没有出现；
`jwks_min_refetch_interval_ms` 是一个 tick；共享一次抓取的并发校验就是一次抓取。

## 局限

- 检查对上述边界是穷举的，对边界之外不作任何断言。一致性测试是游走，不是证明。
- 活性只在各模型声明的公平性下成立；没有任何模型假设推送会送达。
- 重启后的 Cell 已经忘记它应用过的 drain generation。在收到第一次心跳应答之前，
  无论什么决定到达它都会被接受，所以跨越重启仍在途的推送可以让它排空一个心跳周期。
- 吊销推送会关闭它到达时该 Cell 上这个 endpoint 的每一条 splice，包括吊销提交之后
  才接纳的。只有对账能把它们区分开。
- 对账只能到达发心跳的 Cell。与所有 Director 隔绝的 Cell 保有它的 splice；它回来
  时，吊销只有在 `revocation_retention_ms` 之内才会被应用。
- 安置不再让 Cell 得到超过 `max_hosts` 的 Host。Host 的 Cell 因其他原因（例如调低了
  `max_hosts`）以已满拒绝它时，只要该 Cell 存活，Host 仍然保有它。

## 修改模型或它所依据的代码

每个通过性配置都保留 `TypeOK`。新规则要有一个常量、一个带 `\* EXPECT:` 行的
`_Buggy_` 配置，以及一个在代码里去掉对应守卫时会失败的测试。放大边界时留意运行
时间：活性检查是耗时的主要部分，形如 `<>[]P` 的性质比对每个取值各写一条 `~>` 便宜
得多。
