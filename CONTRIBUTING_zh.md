<p align="center">
	<a href="CONTRIBUTING.md">English</a>
	&nbsp;&nbsp;&nbsp;|&nbsp;&nbsp;&nbsp;
	<a href="CONTRIBUTING_zh.md">简体中文</a>
</p>

# 为 CNMPlayer 贡献代码

CNMPlayer 是一个运行在终端中的网易云音乐客户端（Rust + TUI）。本文档说明分支与 PR 规则、开发环境、仓库布局、格式与 CI 约定，以及终端界面特有的额外要求。

## 分支与 PR 规则

- **所有 PR 一律向 `develop` 分支发起。** `develop` 是集成分支，不要直接向 `main` 发起 PR。
- **`main` 是发布分支，仅由仓库作者维护**：由作者本人从 `develop` 向 `main` 发起 PR，请不要自行向 `main` 提交改动。
- **一个 PR 只处理一个主题。** 面向 `develop` 的每个 PR 只能处理一个修改主题；有多个互不相关的修改时，请拆成多个 PR —— 混合多个主题的 PR 将被拒绝。重大贡献除外，由作者判断。

## 开发环境

Rust 1.95 或更新版本。`rust-toolchain.toml` 请求当前 stable 工具链，使用 rustup 时 `cargo` 会选用已安装的最新 stable。crate 使用 edition 2024。

锁定依赖需要 Rust 1.95：`compio-driver 0.12.4` 使用了在 1.95 稳定的 [`std::cfg_select!`](https://doc.rust-lang.org/stable/std/macro.cfg_select.html)。依赖 manifest 声明曾提示 1.90，但真实 1.90 构建在 `compio-buf 0.8.3` 的 `MaybeUninit` slice API 处失败，1.93 构建又在 `cfg_select!` 处失败。单看 edition 2024 只需要 1.85；edition 与不完整的 manifest 声明都不能代替真实依赖 MSRV 验证。

网易云 API 客户端是独立的 [CRIA](https://github.com/alpaca-herd/cria) crate（crates.io 上为 `cria-api`，导入名 `cria`）。新增接口与请求层改动应提交到 CRIA 仓库，待 CRIA 发布包含它们的版本后，再在本仓库用单独的 PR 更新 `cria-api` 版本。想在本地试用尚未发布的 CRIA 改动时，添加 `[patch.crates-io] cria-api = { path = "../cria" }` 指向本地检出，且不要提交该配置。

系统构建依赖 —— 与 CI 在 `ubuntu-24.04` 上安装的列表一致：

```bash
# Debian / Ubuntu
sudo apt update
sudo apt install -y build-essential cmake pkg-config \
  libasound2-dev libchafa-dev libpipewire-0.3-dev libssl-dev libglib2.0-dev libclang-dev
```

```bash
# Arch Linux
sudo pacman -S --needed base-devel cmake pkg-config alsa-lib chafa pipewire openssl glib2 clang
```

- `libchafa-dev` 要求 chafa ≥ 1.8.0 —— 图像渲染通过 `pkg-config` 探测它；
- `libclang-dev` 与 `libpipewire-0.3-dev` 是 PipeWire 音频后端在构建期生成绑定所需；
- `libasound2-dev` / `alsa-lib` **只在构建期需要**：`cpal` 在 Linux 上无条件编译其 ALSA 后端，缺了这个开发包就构建不出来；但播放走 PipeWire，ALSA 路径不属于受支持的运行配置。

运行要求：Linux 上的 PipeWire 音频（ALSA 后端已弃用，不要按它测试或写文档），外加运行时的 chafa 共享库。频谱可视化全部为内部实现（`bars` 是 Cava 算法的 Rust 移植），不涉及外部 `cava` 可执行文件。播放和导航图标要求安装 Nerd Font，程序固定使用 Nerd Font 字形。

常用命令：

```bash
cargo run                              # 开发构建
cargo build --release                  # release 构建
cargo test --workspace --all-targets   # 全部 crate 测试
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

开发时有用的环境变量：`CNMPLAYER_ASSET_DIR`（资产根目录，默认 `~/.config/cnmplayer`）。

Cargo feature：`default = ["easter-egg"]` —— About 弹窗里的形象彩蛋，用 `--no-default-features` 可剔除。

## 仓库布局

| 路径 | 内容 |
| --- | --- |
| `src/main.rs` | 入口：终端初始化、资产根目录、日志、panic 钩子与运行结束后的报错清单，以及交给应用程序。 |
| `src/status.rs` | 运行状态与报错文案的唯一出口（见「状态与报错」）。 |
| `src/app/` | 应用核心。`mod.rs` 是装配点与顶层协调者：`App` 结构体（共享状态、各子控制器、命中区），以及驱动它们的事件处理。领域类型、请求与行为各自归对应职责模块 —— `ApiState` 与封面抓取在 `api.rs`，响应结构辅助函数在 `response.rs`，搜索在 `search_controller.rs`，browse/download/input/playback/settings/startup 各有对应的 `*_controller.rs`，另有 player、streaming、download 与 MPRIS 模块。 |
| `src/ui/` | 主程序 UI 面板：登录、首页、歌单、作者、搜索、设置、播放栏、歌词、加载、小窗口与主题模块。 |
| `src/data/` | 共享 `Config`，以及资产、原子持久化、会话、播放/私人漫游状态与主题加载。 |
| `src/render/` | 封面与图形渲染，以及彩蛋形象的帧数据。 |
| `src/tmplayer/` | 内置全屏播放 UI、渲染器与音频可视化辅助模块；播放由主程序负责，配置使用共享 `Config`。 |
| （依赖）`cria-api` | 网易云 API 客户端，维护于 [alpaca-herd/cria](https://github.com/alpaca-herd/cria)；接口文档见该仓库的 `docs/API.md` 与 [docs.rs/cria-api](https://docs.rs/cria-api)。 |
| `config/default.toml` | 默认配置模板。启动时程序会据此在资产根目录下写入并修复 `config/default.toml`。 |
| `themes/` | 内置 20 款 TOML 配色主题（Catppuccin 各变体、ayu、everforest、monokai、nord、rose pine、solarized、tomorrow、zenburn、zinc 与 `system`；默认 `frappe`）。 |
| `about/` | About 弹窗的内容 —— 链接、QQ 群、点阵图案。 |
| `assets/`、`tools/` | 彩蛋形象源图，以及重新生成其点阵帧的脚本。 |
| `packaging/aur/` | 稳定版 AUR 配方模板与完整的 `cnmplayer-git` 配方。 |
| `.github/` | Rust 与打包 CI、发版流程及 AUR 同步脚本。 |
| 根目录文档 | `README.md` / `README_zh.md`（中英两份并行维护）、`DISCLAIMER.md` / `DISCLAIMER_zh.md`、`CITATION.cff`、`THIRD_PARTY_NOTICES.md`、`LICENSE`（AGPL-3.0-only）。 |

## 模块维护规则

`src/app/` 按职责拆分，`mod.rs` 只负责装配与顶层协调，不承载领域实现。新增代码请沿用同一形状：

- **显式导入。** 用到什么就导入什么；不要加 glob 导入，也不要为了省事经由上级模块转发条目 —— 调用方直接导入定义该条目的模块。
- **直接引用所属模块。** 写 `crate::app::search_controller::SearchController`，而不是 `crate::app::SearchController`：`mod.rs` 不是门面。领域类型、请求与行为归对应职责模块，所以就写在那里，而不是写进 `mod.rs`。
- **可见性取最小。** 只有确实被其他顶层模块（`src/ui/`、`src/render/`、`src/data/`、`src/tmplayer/`、`src/main.rs`）共用的接口才用 `pub(crate)`；`src/app/` 内部兄弟模块之间共用的用 `pub(super)`；其余保持模块私有，通过所属类型的方法访问。
- **搬动代码时不留兼容层。** 在同一次改动里更新所有调用方并删掉旧路径；靠 re-export 让旧路径继续编译的写法不予接受。
- **测试放在独立文件。** Rust 生产模块不得内嵌测试模块、测试专用辅助函数、常量或 impl。`foo.rs` 的测试放到同目录 `foo/tests.rs`，`mod.rs` 的测试放到同目录 `tests.rs`；生产模块不得保留 `cfg(test)` 实现。通过最小可见性保持对私有实现的访问，不得为了测试新增生产 API。

## 状态与报错

应用内不显示任何状态或报错文字——主程序与全屏页都没有状态行或 toast。这类文案一律经过 `src/status.rs`：

- **`status::info(text)`**：状态，即发生了什么或某个操作为何被忽略（打开页面、正在播放、已收藏、开始/完成下载、重绑快捷键、必填项为空、按键不支持绑定、下载路径为相对路径被拒）。只以 info 级写入 `Player.log`。
- **`status::error(text)`**：报错，即程序尝试做的事失败了或无法完成（网络或接口失败、播放/解码失败、保存失败、下载目录不可写、超时）。以 error 级写入 `Player.log`，同时记入本次运行的报错清单；退出并恢复终端后，清单输出到主终端（stdout；fd 2 已重定向到 `Player.stderr.log`）。相同文案只列一次并计数；清单条数有上限，超出部分只计数。
- **致命错误与 panic** 走同一份清单：`main` 报告应用返回的错误；保留 `panic = "abort"`，由 panic 钩子先恢复终端、记下 panic 并输出清单，再终止进程。
- **不要新增**应用内状态行、toast 或 `status_line` 字段；TUI 运行期间不要用 `eprintln!`（stderr 是日志文件）或直接写 stdout 输出状态/报错。不面向用户的内部诊断仍用普通 `log::*`。
- **例外：页面内容。** 页面加载失败时错误保留在该页面里（歌单/专辑/作者占位页的简介），这是页面内容而不是状态行，同时仍用 `status::error` 报告。首页侧栏头部保留自己的同步摘要行。
- **中英双语。** 每条报错都要有中英文：能拿到 `App` 或 `Language` 时用 `lang_text`，否则用 `status::localized(zh, en)`，它跟随当前界面语言（与 `config.language` 同步）。

## 格式与 CI

格式化工具是 rustfmt，仓库在根目录 `.rustfmt.toml` 中自带配置：`max_width = 100`、`edition = "2024"`。

Clippy：`cargo clippy --all-targets` 只是本地快速检查，下面的门禁会带上 `-D warnings`。

CI（`.github/workflows/ci.yml`）在面向 `main` / `develop` 的 PR 以及推送到 `develop` 时触发：

- `build-and-test`：在 stable 上以默认特性与 `--no-default-features` 两组运行 `cargo check` 与 `cargo test`（`--workspace --locked --all-targets`）。
- `quality`：在 stable 上并装好 `rustfmt`、`clippy` 组件后运行 `cargo fmt --all -- --check`，随后是两次带 `-D warnings` 的 clippy —— `--all-features` 与 `--no-default-features`。
- macOS（Apple 芯片与 Intel）和 Windows（x64 与 ARM64 原生 MSVC）均在默认特性和无默认特性下运行 Clippy 与完整 Rust 测试。三个系统都运行离线安装测试。
- `aur-packaging`：用隔离的本地 Git 远端检查 AUR 配方（见下文「AUR 打包维护」）。

对应的本地命令（按 job 分组）：

```bash
# build-and-test：在 rust-toolchain.toml 选中的 stable 上运行默认特性与 --no-default-features 两组。
cargo check --workspace --locked --all-targets
cargo test --workspace --locked --all-targets
cargo check --workspace --locked --all-targets --no-default-features
cargo test --workspace --locked --all-targets --no-default-features

# quality（仅 stable）
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --all-targets --no-default-features -- -D warnings
```

随手一条 `cargo clippy` 不等同于门禁：`quality` 额外要求 `-D warnings` 并覆盖两种特性组合，因此本地单独跑通并不代表该 job 会通过。

版本号调整不属于普通 PR。`develop` 上的发版工作流或安装器改动只演练构建，不发布。与 `Cargo.toml` 版本一致的 `v*` tag 会发布 Linux（`.tar.xz`）、macOS（`.tar.gz`，ad-hoc 签名）、Windows（`.zip`）各自的 amd64/aarch64 包、两个安装器与 `SHA256SUMS`。发布前核对全部六个压缩包及其平铺内容。AUR 同步与回合并跟随正式发版；手动 `sync_aur` 复用已有 Release，不重新编译二进制。演练旧标签请从该标签运行相应版本的工作流。重跑发布时只补传缺失的资产，摘要相同则跳过。遇到摘要不符或尚未公开的发布会停止，交由维护者核实，不覆盖已有资产。

### 发版后回合并

`v*` tag 推送完成构建、发版测试、GitHub 发布和 AUR 同步后，`release.yml` 从 `release-backmerge/<tag>` 向 `develop` 创建 PR。分支固定在本次发布提交，不跟随移动中的 `main`。若 `develop` 已包含该提交，则不作修改。手动空跑与补同步 AUR 不触发回合并。

专用私有 GitHub App 仅安装到本仓库。配置仓库变量 `RELEASE_BACKMERGE_APP_ID` 和 secret `RELEASE_BACKMERGE_APP_PRIVATE_KEY`；App 授予 Contents、Pull requests、Workflows 读写权限，Metadata 只读为隐含权限。Workflows 权限用于同步包含工作流文件改动的发布提交。不要授予 Administration 权限，也不要将 App 加入任何规则的 bypass 名单。安装令牌限制在本仓库，job 结束后撤销。缺少凭据时回合并 job 明确失败，不静默跳过。

仓库需开启 auto-merge。`develop-ci-protect` 规则要求 PR 及四项 GitHub Actions 检查：`stable / default`、`stable / no-default-features`、`fmt and clippy`、`AUR packaging integration`。管理员保留 bypass，以兼容维护者直接推送版本号或文档；App 不可绕过。功能 PR 仍可 squash，但发版回合并只启用原生 merge-commit auto-merge，不绕过检查。此路径不要启用 merge queue。必需检查不要求 head 更新至最新 base：发布 head 保持不变，PR CI 检查与当前 base 的合并结果。

若 job 检查 PR 时必需检查已全部通过，则使用预期 head SHA 请求正常 merge commit，不对已经可合并的 PR 再启用 auto-merge。GitHub 仍执行相同门禁，App 没有 bypass 权限。

tag/SHA 不符、调度前 `main` 已前进、回合并 head 被改动、必需检查缺失、冲突或合并性迟迟未确定，都会停止自动化并交维护者处理。已有匹配 PR 会复用；关闭的 PR 不会被静默重开或替换。发版 job 不强推、不删分支。`release-backmerge/<tag>` PR 合并进 `develop` 后，`backmerge-cleanup.yml` 仅在该分支仍指向合并时的 head SHA 时删除它；分支已被改动则保留并令清理 job 失败，交维护者检查。未合并或已关闭的 PR 保留分支。冲突应通过另一条经审查的 PR 解决，不修改固定 head；发布提交已被包含后重跑即可跳过。`develop → main` 发版仍须维护者在网页手动确认 PR。仅包含本工作流的新 tag 支持自动回合并，重跑旧发布不会补装该功能。

### AUR 打包维护

统一维护 `packaging/aur/` 下的三个包配方；AUR 仓库是发布出口，不是另一份独立维护的配方来源。不要在这里加入嵌套 Git 仓库或生成的 `.SRCINFO`。

- `cnmplayer/PKGBUILD.in` 与 `cnmplayer-bin/PKGBUILD.in` 从 release tag 渲染。同步时下载源码归档和两种架构的二进制归档，计算实际 SHA-256，再生成完整的 `PKGBUILD` 与 `.SRCINFO`。CI 不将发布元数据回写主仓库。
- `release.yml` 的打包与编译均 checkout 对应 release tag。引入模板之前的旧 tag 不含这套打包配置。正常发版仅在发布成功后同步稳定包；`workflow_dispatch` 的 `sync_aur=true` 要求 release 资产已经存在。
- `aur-git.yml` 在每次推送 `develop` 时触发，将仓库中的 `cnmplayer-git/PKGBUILD` 和新生成的 `.SRCINFO` 与 AUR 比较，仅在任一文件不同时提交和推送。普通源码提交不会导致只更新 VCS 版本号的 AUR 提交。
- `cnmplayer-git` 以 `_basever` 作为 AUR 展示与版本排序基准；发布新 tag 时同步递增。
- 新上游版本通常使用 `pkgrel=1`；修复已经发布版本的打包问题时，应先递增对应模板或配方的 `pkgrel` 再发布。AUR 端的紧急配方修正也必须带回主仓库。
- 发布 job 使用仓库 secret `AUR_SSH_KEY`。PR 的打包检查不需要密钥，使用隔离的本地 Git 远端，不访问 AUR 或下载 release 资产。

在具有 `git`、`python` 和 `makepkg` 的 Arch Linux 环境中执行离线检查：

```bash
python .github/scripts/test_aur_sync.py -v
```

检查已有 release 的稳定版生成结果但不发布：`bash .github/scripts/aur_sync.sh render v0.7.1 /tmp/cnmplayer-aur-preview`。仅比较而不提交、推送：`bash .github/scripts/aur_sync.sh release v0.7.1 true` 或 `bash .github/scripts/aur_sync.sh git true`。这些命令仅渲染配方与元数据，不编译或安装 CNMPlayer；实际构建仍需隔离的 Arch 构建环境验证。


## TUI 专属要求

终端界面不能只满足于「在我机器上是好的」。

- **键盘是主要交互方式。** 设计以键盘操作优先：任何功能都必须仅靠键盘就能到达并操作，两者冲突时以键盘路径为准。鼠标交互只是叠加在上层的附加功能，用于非必要功能，绝不能成为到达某个功能的唯一途径。
- **基本功能必须能在纯 TTY 下可用。** 以 `KMSCON` 为基准环境：没有模拟器专属转义序列，鼠标上报甚至可能完全不可用；必须安装 Nerd Font 才能正确显示图标。登录、浏览、播放控制与退出都必须在那里保持可用。
- **渲染类改动要附渲染证据。** 任何改变「画出来的东西」的改动 —— 布局、动画、封面、可视化、配色 —— 都要在 PR 里附截图或简短录屏。
- **说明你的运行环境**：终端模拟器（名称与版本）、字体、终端尺寸与 `TERM` 值。图标集固定使用 Nerd Font，不提供运行时字体能力探测；涉及输入时还要尝试 `KMSCON` 风格的纯 TTY。
- **覆盖小窗口阈值。** 主程序内容页低于 README「小窗口模式」一节给出的阈值时会切换为扁平布局；请在边界尺寸上验证，包括 `Terminal too small` 的情况。
- **改动到的控件要实测键盘路径，有鼠标目标的一并实测鼠标路径**：折叠播放栏的上一首 / 播放暂停 / 下一首、收藏与循环模式按钮，以及进度条都可点击；侧边栏支持滚轮、单击与双击（400 ms 判定窗口）。
- **新增或修改界面文案时，中英两种界面语言都要检查**（`language = "zh"` / `"en"`）。
- **可视化全部为内部实现。** `bars` 是 Cava 算法的 Rust 移植，不需要外部 `cava` 可执行文件；改动频谱或示波器时，请在播放、暂停与切歌后都实测一遍。
