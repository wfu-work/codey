# Codey 贡献与架构维护指南

本文档记录 Codey Workspace 的模块拆分规范、状态容器约定、依赖锁定与联调策略、凭据安全存储机制，以及面向跨版本兼容的命名边界，避免在演进过程中引入架构退化或协议破坏。

---

## 1. Workspace 分层与模块化规范

Codey 采用严格单向无环的 **5-Crate Workspace**：

```text
codey-i18n  ◀──  codey-common  ◀──  codey-core  ◀──  codey-cli  ◀──  codey (Desktop & Binary)
```

- **`crates/codey-core/` 严禁引入 GPUI / WebView 依赖**：必须保证 `--no-default-features` 无头服务端可以独立编译与测试。
- **子模块拆分风格（Rust 2024）**：使用 `foo.rs` + `foo/*.rs` 扁平目录风格（参考 `hub/`、`agl_bridge/`、`desktop_core/`、`peer/`、`agent_panel/bots_ui/`、`usage_panel/`、`surfaces/preview/`、`terminal/`）。单个 `.rs` 文件超过 ~800 行时，应按职责（状态/协议/渲染/辅助逻辑/测试）拆分为内聚子模块。
- **状态容器封装（避免裸全局单例）**：
  - 后台运行期状态统一封装为可独立实例化的结构体（`new()` / `new_in_memory()`），并通过单个 `LazyLock<XxxState>` 向外提供默认实例，便于并发单元测试隔离状态：
    - `desktop_core::CoreState` / `desktop_core::AttachState`
    - `peer::PeerState`
    - `remote::RemoteState`
    - `ssh::SshState`
    - `pty_host::PtyHostState`
    - `browser_host::BrowserHostState`
    - `sync::SyncState`
    - `live::LiveFeed` / `live::FollowerState`
    - `db::DbWriter`

---

## 2. 依赖治理与可复现构建

### 2.1 工具链与锁文件

- Rust 工具链由 [rust-toolchain.toml](rust-toolchain.toml) 统一锁定（Rust 2024 Edition）。
- 所有 CI 与发布任务均强制执行 `--locked`，修改 [Cargo.toml](Cargo.toml) 后必须同步提交更新后的 `Cargo.lock`。

### 2.2 内部 Git 依赖与本地联调

Codey 依赖三个 ThinkAny 生态内部 Crate，在 [Cargo.toml](Cargo.toml) 中明确锁定版本/修订号，并由 `Cargo.lock` 固定完整 commit SHA：

| Crate | 上游仓库 | 锁定策略 | 说明 |
| :--- | :--- | :--- | :--- |
| `agl` | `thinkany-ai/agl` | 语义化 Git Tag（如 `v0.3.26`） | 智能体守护进程与多协议适配 |
| `agc-core` | `thinkany-ai/agc` | 语义化 Git Tag（如 `v0.1.0`） | 多 Bot 群聊动态路由与委托调度 |
| `nex` | `thinkany-ai/nex` | 固定 Commit SHA（上游暂未发布 Tag） | 中继连接与设备发现；上游打 Tag 后应优先切回 `tag = "v..."` |

- **本地联调**：将 [.cargo/config.local.example.toml](.cargo/config.local.example.toml) 复制为 `.cargo/config.toml`（已加入 `.gitignore`），通过 `[patch]` 指向同级本地 checkout。
- **Git SSH 重写兼容**：若本机 `~/.gitconfig` 配置了 `url.git@github.com:.insteadOf = https://github.com/`，Cargo 内置 `libgit2` 可能认证失败；请在 `.cargo/config.toml` 中启用 `[net] git-fetch-with-cli = true` 或传入 `CARGO_NET_GIT_FETCH_WITH_CLI=true`。
- **升级准则**：升级 `gpui-kit` / `gpui-webview` 时需确保 `wry = { package = "lb-wry", ... }` 版本与 `gpui-webview` 完全匹配，避免 `WebView` 类型不兼容。

---

## 3. 安全存储约定（SSH 密码与密钥）

- **OS 密钥链优先 + 无头回退**（[crates/codey-core/src/ssh_secrets.rs](crates/codey-core/src/ssh_secrets.rs)）：
  - **macOS**：通过 `/usr/bin/security -i` 从 `stdin` 写入纯 ASCII Base64URL 载荷到系统 Keychain（Service `ai.codey.ssh`，Account 按 `$CODEY_HOME` 哈希隔离，绝不经由命令行参数暴露密码）。
  - **Linux**：当存在 `DBUS_SESSION_BUS_ADDRESS` 且可用 `secret-tool` 时，通过 `stdin` 写入 freedesktop Secret Service。
  - **Windows**：调用原生 Win32 Credential Manager（`advapi32.dll` `CredWriteW`/`CredReadW`/`CredDeleteW`）。
  - **无头服务器回退**：当系统无密钥链服务、密钥链已锁定或设置 `CODEY_SSH_KEYRING=off` 时，自动透明回退到 `0600` 仅当前用户可读的 `ssh.json`；`codey serve` 启动时会自动将历史明文密码迁移至密钥链并清除磁盘明文。
  - **单测隔离**：`#[cfg(test)]` 下默认不访问真实系统密钥链，使用 `MemorySecretStore` / `UnavailableSecretStore` 做确定性测试。
- **其余敏感文件**：设备 X25519 私钥（`nex-identity.json`）、中继凭据（`nex.json`）、本地 IPC 令牌（`cli.json`）统一通过原子 `0600` 写入（`peer::write_secret` / `agl::config::write_private`）。

---

## 4. `codey` 与历史 `codeany` 命名边界

产品名、Crate 名、二进制命令与默认数据目录均统一为 **`codey`**；但跨设备协议、加密域分离标签、云端域名与 CDN 路径仍保留历史 **`codeany`** 标识以维持与旧版客户端/服务端的线协议兼容。**请勿随意重命名下列兼容常量：**

| 类别 | 标识符（保持兼容，禁止破坏性更名） | 位置 |
| :--- | :--- | :--- |
| 加密协议前缀与 HKDF 标签 | `codeany-peer/v1 `、`codeany-pairing/v1`、`codeany-direct/v1` | `crates/codey-core/src/peer/crypto.rs` |
| 授权码前缀 | `codeany1.` | `crates/codey-core/src/peer.rs` |
| 跨设备服务名与标记 | `codeany`（同步）、`codeany.e2e`、`codeany.direct`、`codeany.pty`、`codeany.browser`、`codeany.host`、`codeany.server`、`codeany.id.<peer>` | `sync.rs`、`peer.rs`、`pty_host.rs`、`browser_host.rs`、`remote.rs` |
| 账号域名与分发 CDN | `codeany.ai`、`cdn.codeany.ai`、`/scripts/headless-codeany/`、`/skills/headless-codeany/` | `remote.rs`、`paths.rs`、`script_connect.rs`、`online_updater.rs` |
| 兼容识别（新旧并存） | `codey:` / `codeany:` 会话名前缀 | `agl_bridge/daemon.rs`、`agl_bridge/isolation.rs` |

新增的内部接口、配置键、环境变量（`CODEY_*`）、桌面服务与本地数据路径一律使用 `codey`。

---

## 5. 提交前必须通过的检查

```sh
# 1. 桌面全特性严格 Lint 与测试
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# 2. 无头服务端严格 Lint 与测试（确保核心层零 GUI 耦合）
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings
cargo test --workspace --locked --no-default-features
```
