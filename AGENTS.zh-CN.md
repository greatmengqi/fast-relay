[English](./AGENTS.md) | 简体中文

# AGENTS.md

面向参与 fast-relay 开发的贡献者与自动化代理的规范。

## 仓库规则

- 本仓库公开可见。切勿提交内部公司名称、私有域名、私有 IP 地址、凭证、令牌、本机用户路径，或从私有仓库提取的配置。
- 保持 `Cargo.lock` 与 `Cargo.toml` 同步；依赖变更时一并提交锁文件变更。
- 不要添加 `unsafe` 代码。工作区已禁止使用。

## 代码风格

### 穷尽匹配

- 匹配协议、事件或状态机枚举时，绝不使用 `_ =>` 通配分支，必须显式匹配每个变体。
- 将按枚举分发的逻辑放在该枚举的固有 `impl` 方法中，而不是分散成处理器里的自由函数。

### 表达式导向的 Rust

- 正常路径应使用块、`if`/`match` 表达式和尾表达式，而非显式 `return`。
- 仅在提前守卫、错误短路，或确实能减少嵌套时使用显式 `return`。
- 避免只创建一次、仅供消费的无意义中间变量。内联 1-3 行的简单辅助逻辑，除非它隔离了某个领域不变量或边界。
- 优先使用固有实现或 trait impl，其次才是扩展 trait，最后才是私有自由函数。不要在没有真实边界的情况下创建只有一个实现的 trait 或空的 `*Service` 包装。
- 使用类型化 ADT 表达不变量。不要用“部分初始化的 `new()` 加 setter”来表示协议状态、权限、配额或超时。
- 不要用裸 `0`、`""`、`None` 或 `false` 表示协议状态、权限、配额或超时；应使用类型化的值。
- 不要用 `unwrap_or`、`unwrap_or_default`、`.ok()` 或 `let _ =` 静默吞掉缺失配置、失败或后台任务错误。应传播带上下文的类型化错误，或通过 `tracing::warn!`/`tracing::error!` 记录日志。
- 禁止隐式窄化或改变符号的 `as` 转换，应使用受检或显式转换。
- 避免无意义的 `clone()`、`to_string()` 或 `to_owned()`。

### 锁与并发

- 保持锁作用域尽量短。绝不在 `.await` 期间持有阻塞锁。
- 后台任务必须通过 `tracing` 记录日志，并包含取消与关闭清理逻辑。

### 注释

- 默认不写注释。注释应解释*为什么*，而不是*做什么*。
- 行内注释保持一行。不要复述名称，也不要引用当前 PR。
- 任何 `TODO` 都必须包含跟踪 issue 以及移除条件。

### 文件内顺序

文件内按以下顺序组织：核心类型、核心 trait、公共 API、主要执行路径、辅助函数、错误转换，最后是测试入口。测试绝不出现在生产代码之前。

### 生产代码 lint

- `Cargo.toml` 中的工作区 lint 配置是权威来源。每个成员 crate 都通过 `[lints] workspace = true` 继承。
- 生产代码不得为被拒绝的 lint 添加全局 `allow`。若确实需要例外，应缩小 `allow` 范围并添加一行 `WHY:` 注释。
- 有意允许 `uninlined_format_args`。

## 测试

### 公开/私有测试划分

- 依赖公共 API 的契约测试和端到端测试应放在 `crates/<crate>/tests/<scenario>.rs`，每个文件只放一个场景。共享夹具放在 `crates/<crate>/tests/support/`。
- 仅当私有辅助函数、内部不变量或本地状态机需要时才编写 `#[cfg(test)]` 单元测试。
- 不要为了测试而把私有项改为 `pub` 或 `pub(crate)`。不要向生产公共 API 添加仅测试用构造器、setter 或观察器。

### 单元测试文件布局

- 源文件底部只保留测试入口：
  ```rust
  #[cfg(test)]
  #[path = "test/<module>.rs"]
  mod tests;
  ```
- 将单元测试主体放在 `src/test/<module>.rs`。
- 集成测试文件可在开头使用：
  ```rust
  #![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used, clippy::unreachable)]
  ```
  单元测试文件可在测试模块内使用相同的 allow。

### 覆盖率与确定性

- 除了正常路径，还要覆盖非法状态、未授权访问、过期与已吊销令牌、配额耗尽、Cell drain 重新分配，以及 Cell 零明文盲中继不变量。
- 使用临时端口（`127.0.0.1:0`）和每测试独立临时目录。测试必须确定且不依赖外部服务。

## 开 PR 前的验证

- 使用简洁的祈使句提交信息，不要带 AI co-author trailer。
- 格式化与 lint：
  ```sh
  just check-everything
  cargo test --workspace
  ```
- 提交后、在干净的工作树上运行：
  ```sh
  bash scripts/git/pre-pr-check.sh origin/main
  ```
  脚本必须输出 `Pre-PR check: PASS`。
- 推送分支并使用 `gh pr create` 创建 pull request；在 GitHub Actions CI 全绿且 PR 可合并之前，保持 PR 为打开状态并作为负责人跟进。
