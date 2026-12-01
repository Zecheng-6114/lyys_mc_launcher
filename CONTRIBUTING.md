# 参与贡献

LYYS MC Launcher（LYYSML）是 Minecraft 启动器，GUI 与 CLI 共用同一套 `src/core` 业务实现。本文说明开发、构建与发布流程；编码规范、权限边界和 AI 协作要求见 [AGENTS.md](AGENTS.md)。

## 开发环境

- Rust 1.92 或更高（edition 2024；`rfd` 0.18 要求 1.92）
- 目标平台只有 `x86_64-pc-windows-msvc` 与 `x86_64-unknown-linux-gnu`，CI 也只构建这两个平台
- Linux 需要系统开发库（与发布工作流一致）：

  ```
  pkg-config libgl1-mesa-dev libx11-dev libxcb1-dev libxkbcommon-dev libwayland-dev
  ```

## 构建与运行

```bash
cargo build --release --locked
cargo run                 # 无参数启动 GUI
cargo run -- --help       # 查看 CLI 用法
```

- 默认启用 `self-update` 特性。包管理器分发时用 `--no-default-features` 关闭自更新，更新交给包管理器。
- Windows 发布构建使用静态链接的 MSVC 运行库：

  ```powershell
  $env:RUSTFLAGS = "-C target-feature=+crt-static"
  cargo build --release --locked --target x86_64-pc-windows-msvc
  ```

## 测试

```bash
cargo test
```

单元测试位于 `src/core/update.rs` 与 `src/core/modpack/`。发布工作流只构建和打包，不运行测试，提交前请在本地执行。

## 目录结构

- `src/main.rs`：程序入口，调用 `cli::run()`，统一把错误输出到终端并返回退出码
- `src/cli/`：基于 clap 的命令行入口，负责参数解析与输出
- `src/core/`：业务逻辑，包含 `auth`、`config`、`i18n`、`install`、`java`、`launch`、`logging`、`modpack`、`modrinth`、`region`、`tasks`、`update`
- `src/gui/`：egui / eframe 界面，按 `app`、`background`、`components`、`pages` 拆分
- `locales/`：`en_us`、`zh_cn`、`zh_tw`、`ja_jp` 四个语言文件，编译期通过 `include_str!` 嵌入二进制
- `.github/workflows/release.yml`：标签触发的发布工作流

## 运行时数据目录

数据默认写到进程工作目录下的 `.lyysml/`，可用环境变量 `LYYS_DATA_DIR` 覆盖。目录内有 `config.json`（配置）和 `launcher.log`（英文文件日志）。这些运行时文件不要提交进仓库。

## 代码约定

- 新增界面文案先写入 `locales/en_us.json`；缺失的 key 会回退英文，再回退 key 本身。其他语言文件按需补齐。
- GUI 与 CLI 共用 `src/core` 的逻辑，不在界面层复制业务实现。
- 新增依赖、调整公共接口或改变架构前先讨论，不要自行扩大修改范围。

### 注释规范
- **注释使用中文，解释“为什么”这么做（长期有效的设计原因），而不是仅仅描述代码在“干什么”。**
- **严禁将 AI 自身的实现过程、临时妥协或无价值的编译器报错记录进注释。**
- 对于因 Rust 借用检查机制而必须采用的克隆、拆分等操作，**必须准确点明业务场景中的借用冲突原因**。如果克隆有性能开销或存在替代方案，应当一并注明。
- **正例（鼓励添加）**：
  ```rust
  // 循环体中会调用需要 &mut self 的方法；若直接遍历 self.accounts，
  // 会与 self.accounts 的不可变借用冲突。这里先克隆 accounts 来解除借用。
  // 注意：这里会克隆整个 accounts；若列表较大，可考虑先收集 id/索引再处理。
  let accounts = self.accounts.clone();
  ```
- 只有当注释能提供代码本身无法清楚表达的长期信息（如不明显的业务规则、外部协议约束、复杂算法原理）时，才允许添加。

## 提交信息

格式为 `type: 中文描述`，`type` 沿用现有历史：`feat`、`fix`、`chore`。
- **必须依据实际提交的代码差异（diff）编写**，不得凭空脑补或直接复制任务描述。
- 一个提交只做一件事，不要把无关改动混在一起。
- 严禁将多个相互独立的变更包装成一个笼统的描述。

## 版本与发布

发布由标签触发，流程定义在 `.github/workflows/release.yml`：

1. 修改 `Cargo.toml` 中的 `version`。
2. 在 `CHANGELOG.md` 增加 `## [x.y.z] - YYYY-MM-DD` 段。发布说明从该段提取，缺少对应段落会导致发布失败。
3. 提交后打标签 `v{version}`，必须与 `Cargo.toml` 的版本完全一致，工作流会校验，不一致直接失败。
4. 推送标签。
5. 工作流构建 Linux 与 Windows，生成含自更新和不含自更新的两种压缩包及 `.sha256` 校验文件，然后创建 GitHub Release。标签含 `-` 时自动标记为预发布。

### CHANGELOG 编写要求
- 必须记录已实际完成且保留的变更。不得记录尝试、临时修改或计划。
- **应面向用户描述实际功能和行为的演进，严禁将其写成 Git Commit Message 的集合或开发过程的流水账。**
- 每条记录应有明确的变化主题，不得将修改文件数或代码行数作为主要内容。

## 发布产物约定

- 文件名固定为 `LYYS-MC-Launcher-{version}-{platform}.{zip|tar.gz}`，自更新按这个名字和同名 `.sha256` 在 Release 资源中查找文件。改名或调整包内结构必须同步修改 `src/core/update.rs`。
- `-no-update` 产物只供包管理器分发，不参与自更新。
- 版本号含 `-` 的预发布构建可以跟随任意发布更新，正式版只跟随稳定发布。