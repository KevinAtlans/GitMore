# Git 多仓库管理工具

> 版本 1.0 | 技术栈：Rust + egui + git2 + auth-git2 + keyring + threeway_merge
> 目标平台：Windows / macOS / Linux


## 1. 项目概述

### 1.1 背景

开发者通常维护多个 Git 仓库，分散在不同目录层级和不同托管平台（GitHub、GitLab、Gitee 等）。日常操作需要逐个进入目录执行 `status`、`pull`、`push`，存在切换上下文开销大、遗漏仓库、冲突时需切换终端或外部编辑器等问题。

### 1.2 目标

构建一个跨平台桌面工具，实现：

- 单界面总览所有仓库的同步状态
- 批量串行拉取/推送
- 自动三路合并，冲突时提供类 IDEA 的可视化逐块对比界面
- 认证凭证按域名预置、系统密钥环加密存储、缺失时弹窗输入
- AI 根据 staged diff 生成 Conventional Commits 风格的 commit message，失败降级到模板
- 配置文件驱动，换电脑只改一行 `root_path` 即可重建目录结构并拉取全部仓库

### 1.3 非目标

- 不实现 Git 协议本身（复用本机 libgit2 / 系统 credential helper）
- 不做代码托管平台的 Web UI 替代
- 不管理 Git 以外的版本控制系统


## 2. 技术选型与依据

```toml
[dependencies]
eframe = "0.31"                 # egui 框架（立即模式，状态刷新直接）
git2 = "0.21"                   # libgit2 绑定，进程内认证回调可控
auth-git2 = "0.5"               # 认证优先级链 + 可自定义 Prompter
keyring = "3"                   # 三平台系统密钥环统一 API
threeway_merge = "0.1"          # 三路文本合并，底层复用 libgit2/xdiff
serde = { version = "1", features = ["derive"] }
toml = "0.8"                    # 配置读写
crossbeam-channel = "0.5"       # UI 线程与工作线程通信
ureq = { version = "2", features = ["json"] }  # 轻量同步 HTTP（AI 请求）
serde_json = "1"
```

**关键取舍**：

| 决策 | 理由 |
|---|---|
| `git2` + `auth-git2` 而非命令行 `git` | 命令行凭证提示走终端或 `GIT_ASKPASS`，进程内难以截获；`git2` 的认证通过回调在进程内同步触发，可直接桥接 egui 弹窗 |
| 单工作线程串行而非并发 | libgit2 多数数据结构不保证并发安全；`Prompter::prompt_username_password(&mut self)` 签名本身不支持并发回调 |
| `ureq` 而非 `tokio` + `reqwest` | AI 请求在批量场景本就低并发，同步 HTTP 足够，省去 async runtime 复杂度和二进制体积 |
| `keyring` 而非自研加密文件 | 密钥由操作系统管理，避免“密钥存哪里”的自举难题；三平台统一 API |


## 3. 功能需求与痛点分析

### 功能一：多仓库统一列表与状态总览

**需求**：单界面查看所有仓库的 ahead/behind 状态、当前分支、变更文件数。

**痛点**：手动逐个 `cd` + `git status` 的上下文切换开销；某仓库落后远程多个提交却忘记拉取。

**技术**：工作线程定期用 `Repository::statuses()` 采集状态快照，通过 channel 推送给 UI。egui 立即模式每帧重绘，无需手动同步 UI 与数据。

### 功能二：批量拉取与推送（串行）

**需求**：对选中仓库批量执行 pull/push，进度可见，单仓库失败不影响后续。

**痛点**：重复点击或写脚本的维护成本；并发带来的凭证竞争和线程安全问题。

**技术**：单工作线程按顺序处理仓库队列。`is_working` 标志防止重复触发。每个仓库的结果（成功/失败/待认证/冲突）独立记录。

### 功能三：认证弹窗与域名级凭证预置

**需求**：同一域名的仓库只输入一次凭证；配置文件中声明域名对应用户名；keyring 有记录时静默通过。

**痛点**：批量操作被反复弹窗打断；手动输入信息量大。

**技术**：`auth-git2` 认证优先级链为 SSH agent → SSH key → credential helper → 预置明文凭证 → Prompter。配置文件中的域名-用户名映射通过 `add_username` 注入，keyring 中的密码通过 `add_plaintext_credentials` 注入。仅当前序全部失败时才触发自定义 `EguiPrompter` 弹窗。

### 功能四：跨平台加密凭证存储

**需求**：密码不落盘明文，不引入自研加密的密钥管理负担。

**痛点**：明文配置泄露风险；自研加密的密钥存放和跨机迁移难题。

**技术**：`keyring` 3.x 底层调用 Windows Credential Manager / macOS Keychain / Linux Secret Service（DBus）。**必须显式启用后端 feature**（`windows-native`、`apple-native`、`linux-native` 或 `sync-secret-service`），否则默认回退内存 mock，重启后凭证丢失。Linux 无 DBus 时降级为内存缓存 + 每次弹窗。

### 功能五：自动三路合并与手动冲突处理

**需求**：能自动合并的静默完成；冲突时提供逐块“接受左/右/手动编辑”的可视化界面。

**痛点**：冲突时切换终端或外部编辑器的中断；手动删除冲突标记易出错。

**技术**：`threeway_merge::merge_strings(base, ours, theirs)` 返回合并结果与冲突计数，行为与 `git merge-file` 一致。`base` 通过 `Repository::merge_base()` 获取共同祖先 commit 后取其 tree 中文件内容。冲突标记为标准 `<<<<<<<` / `=======` / `>>>>>>>`，解析为 `ConflictBlock` 列表映射到 egui 编辑器。

### 功能六：AI 生成 Commit Message（含降级）

**需求**：根据 staged diff 自动生成 Conventional Commits 风格 message；AI 不可用时不阻塞。

**痛点**：手写 message 的认知负担；批量场景风格不一致。

**技术**：`ureq` 同步 POST 到 OpenAI 兼容 API，8 秒超时。diff 超过 `max_diff_bytes` 截断。超时/失败回退模板：`"chore: update N files"` 或按路径生成 `"feat: modify src/..."`。用户可在推送前编辑确认。

### 功能七：配置文件驱动的仓库恢复

**需求**：换电脑后修改 `root_path` 一行，自动创建目录层级并 clone 全部仓库。

**痛点**：手动创建多层目录、逐个 clone 的重复劳动。

**技术**：TOML 记录 `root_path` 与每个仓库的 `remote`、`subpath`、`branch`。恢复时 `std::fs::create_dir_all` 建父目录，复用同一认证器执行 clone，已预置凭证的静默完成。

### 功能八：工作线程与 UI 线程职责隔离

**需求**：Git 操作不冻结界面；避免 libgit2 并发访问。

**痛点**：UI 线程执行耗时操作导致卡死；多线程共享 Git 对象引入未定义行为。

**技术**：单工作线程 + `crossbeam-channel`。`git2::Repository`、`GitAuthenticator`、`EguiPrompter` 全部只存在于工作线程内。冲突处理时工作线程阻塞等待 UI 回传结果，UI 期间正常渲染。

### 功能九：二进制文件冲突降级

**需求**：二进制文件不做文本合并，明确标记需外部工具处理。

**痛点**：二进制内容在文本编辑器中乱码或崩溃；阻塞其他文件合并。

**技术**：检测内容含 `\0` 字节（或扩展名白名单）判定二进制，标记 `BinaryConflict`，不进入三路合并流程，UI 显示文件路径提示手动处理。

### 功能十：AI API Key 存储

**需求**：API Key 不明文写入配置文件。

**痛点**：与 Git 密码同理的泄露风险。

**技术**：与 Git 凭证共用 `keyring`，`Entry::new(SERVICE, "ai:api_key")` 存取。配置文件仅含 endpoint 和 model。


## 4. 架构设计

### 4.1 整体架构

```
┌─────────────────────────────────────────────────────┐
│  UI 线程 (egui / eframe)                             │
│  - 仓库列表渲染、认证弹窗、冲突编辑器                  │
│  - 维护：待认证队列、进度状态、冲突数据                │
│  - 通过 channel 收发事件，不直接触碰 git2 对象         │
└──────────────────────┬──────────────────────────────┘
                       │ event_rx / cmd_tx (crossbeam-channel)
┌──────────────────────▼──────────────────────────────┐
│  工作线程（单线程，串行）                              │
│  - 按队列顺序处理仓库：fetch → merge → diff →        │
│    AI commit → commit → push                        │
│  - 认证：EguiPrompter 阻塞等待 UI 回传                │
│  - 冲突：发送 ConflictData 后阻塞等待解决结果          │
│  - 独占持有 Repository / GitAuthenticator 实例        │
└─────────────────────────────────────────────────────┘
```

### 4.2 线程约束

- 工作线程为**单线程**，所有 Git 操作串行执行
- `git2::Repository`、`GitAuthenticator`、`EguiPrompter` 不跨线程传递
- UI 线程不做任何 Git 操作，包括 `repo.status()`
- `Prompter` 的 `&mut self` 签名与串行模型天然一致，无并发认证问题

### 4.3 事件流

| 方向 | 事件 | 载荷 |
|---|---|---|
| 工作→UI | `RepoStatus` | 仓库 id、分支、ahead/behind、变更数 |
| 工作→UI | `AuthRequired` | 仓库 id、url、domain、认证类型 |
| 工作→UI | `ConflictData` | 文件路径、冲突块列表、三份内容 |
| 工作→UI | `Progress` | 当前仓库、阶段、总体进度 |
| 工作→UI | `RepoResult` | 成功/失败/待认证/冲突、错误信息 |
| UI→工作 | `AuthResponse` | 凭证或取消 |
| UI→工作 | `ConflictResolved` | 合并后文本或标记为手动处理 |
| UI→工作 | `Command` | 拉取/推送/恢复/重试指定仓库 |

### 4.4 界面结构

主题为炭黑（`src/theme.rs` 集中管理色板与 `Visuals`，语义色以「需要用户做什么」为准：绿=已同步、琥珀=有差异、红=需处理、紫=被阻塞），界面代码只引用语义常量，不写字面色。

两个顶层页面：

| 页面 | 内容 |
|---|---|
| 概览 | 工具栏（主操作「本地状态」蓝底，次级操作描边，推送描红）、状态汇总、筛选、仓库表（斑马纹 + 状态徽章 + 路径副行）、底部脱敏日志（按 `[ok]/[warn]/[err]` 上色） |
| 设置中心 | 左侧分区导航 + 右侧内容：仓库 / 常规设置 / 认证 Profile / 高级 · TOML |

仓库管理（独立页面，不再是 TOML 文本框）：

- 列表：启用开关、名称与地址、分支、本地文件夹、标签、编辑 / 删除。
- 新增 / 编辑表单：名称、仓库地址、本地文件夹、默认分支、远程名、认证 Profile、标签、启用。
- **本地文件夹一个输入框承担两种语义**：相对路径（如 `team/api`）解析为 `root_path` 下的多级子目录并写入 `subpath`；绝对路径（如 `D:/repos/api`）写入 `local_path`，优先于 `root_path + subpath`。保存时 `config::ensure_repo_dir` 自动创建缺失目录（多级一起建），路径已被普通文件占位则报错并不落盘。
- 保存顺序：校验 → 建目录 → 原子落盘 → 通知工作线程重载；任一步失败都回滚内存并就地报错。
- 删除只移除配置项，磁盘目录不动，需二次确认。


## 5. 核心模块实现

### 5.1 配置文件

```toml
root_path = "/home/user/Code"

[[repos]]
id = "project-a"
remote = "git@github.com:user/project-a.git"
subpath = "work/project-a"
branch = "main"

[[repos]]
id = "lib-b"
remote = "https://gitlab.com/user/lib-b.git"
subpath = "oss/lib-b"
branch = "develop"

[auth.domains]
"github.com" = "your-username"
"gitlab.com" = "your-username"

[ai]
endpoint = "https://api.openai.com/v1/chat/completions"
model = "gpt-4o-mini"
max_diff_bytes = 8192
```

密码和 API Key 不出现于配置文件，全部存 keyring。

### 5.2 凭证存储（keyring）

```rust
use keyring::Entry;

const SERVICE: &str = "git-multi-manager";

fn save_credential(domain: &str, username: &str, password: &str) -> Result<(), keyring::Error> {
    Entry::new(SERVICE, &format!("{}:{}", domain, username))?.set_password(password)
}

fn load_credential(domain: &str, username: &str) -> Option<String> {
    Entry::new(SERVICE, &format!("{}:{}", domain, username))
        .ok()?.get_password().ok()
}

fn save_ai_key(key: &str) -> Result<(), keyring::Error> {
    Entry::new(SERVICE, "ai:api_key")?.set_password(key)
}
```

### 5.3 认证器构建

```rust
use auth_git2::GitAuthenticator;

fn build_authenticator(config: &AppConfig, request_tx: Sender<AuthRequest>, response_rx: Receiver<AuthResponse>) -> GitAuthenticator {
    let mut auth = GitAuthenticator::new_empty()
        .try_ssh_agent(true)
        .add_default_ssh_keys()
        .try_credential_helper(true);

    for (domain, username) in &config.auth.domains {
        auth = auth.add_username(domain, username);
        if let Some(password) = load_credential(domain, username) {
            auth = auth.add_plaintext_credentials(domain, username, &password);
        }
    }

    auth.prompt_username_password(true)
        .set_prompter(Box::new(EguiPrompter { request_tx, response_rx }))
}
```

认证顺序：SSH agent → SSH key → credential helper → keyring 注入的明文凭证 → egui 弹窗。keyring 有记录即静默通过。

### 5.4 Prompter（仅必要时弹窗）

```rust
struct EguiPrompter {
    request_tx: Sender<AuthRequest>,
    response_rx: Receiver<AuthResponse>,
}

impl auth_git2::Prompter for EguiPrompter {
    fn prompt_username_password(&mut self, url: &str, _: &git2::Config) -> Option<(String, String)> {
        let domain = extract_domain(url);
        self.request_tx.send(AuthRequest { domain: domain.clone(), url: url.into() }).ok()?;
        match self.response_rx.recv() {
            Ok(AuthResponse::Credentials { username, password }) => {
                let _ = save_credential(&domain, &username, &password); // 自动持久化
                Some((username, password))
            }
            _ => None,
        }
    }
}
```

`&mut self` 签名保证同一时刻只有一个认证请求，与串行工作线程一致。

### 5.5 三路合并与 base 获取

```rust
use threeway_merge::{merge_strings, MergeOptions};

enum MergeOutcome {
    AutoMerged,
    Conflicts(Vec<ConflictBlock>),
    Binary,
}

fn try_merge_file(repo: &git2::Repository, file_path: &str,
                  ours_commit: &git2::Commit, theirs_commit: &git2::Commit)
    -> Result<MergeOutcome, git2::Error> {
    let ours_blob = get_blob_at(repo, ours_commit, file_path)?;
    if ours_blob.content().contains(&0) {
        return Ok(MergeOutcome::Binary);
    }
    let ours = read_blob_text(&ours_blob);
    let theirs = read_blob_text(&get_blob_at(repo, theirs_commit, file_path)?);
    let base = {
        let base_oid = repo.merge_base(ours_commit.id(), theirs_commit.id())?;
        let base_commit = repo.find_commit(base_oid)?;
        match base_commit.tree()?.get_path(std::path::Path::new(file_path)) {
            Ok(entry) => read_blob_text(&repo.find_blob(entry.id())?),
            Err(_) => String::new(), // 新增文件
        }
    };

    let result = merge_strings(&base, &ours, &theirs, &MergeOptions::default());
    if result.conflicts == 0 {
        write_and_stage(repo, file_path, &result.content)?;
        Ok(MergeOutcome::AutoMerged)
    } else {
        Ok(MergeOutcome::Conflicts(parse_conflict_blocks(&result.content)))
    }
}
```

`parse_conflict_blocks` 解析标准冲突标记，产出每块的 `ours_text` / `theirs_text` / 位置，送入 egui 编辑器。

### 5.6 AI Commit（超时 + 降级）

```rust
fn generate_commit_message(diff: &str, config: &AiConfig) -> Option<String> {
    if diff.len() > config.max_diff_bytes { return None; }
    let body = serde_json::json!({
        "model": config.model,
        "messages": [
            {"role": "system", "content": "Generate a conventional commit message. Reply only with the message."},
            {"role": "user", "content": diff}
        ]
    });
    let resp = ureq::post(&config.endpoint)
        .set("Authorization", &format!("Bearer {}", load_ai_key()?))
        .timeout(Duration::from_secs(8))
        .send_json(body).ok()?;
    resp.into_json::<serde_json::Value>().ok()
        .and_then(|v| v["choices"][0]["message"]["content"].as_str().map(String::from))
}

fn fallback_message(changed: &[String]) -> String {
    format!("chore: update {} files", changed.len())
}
```

### 5.7 冲突编辑器 UI

```
┌──────────────────────────────────────────────────┐
│ 冲突 1/5: src/lib.rs  [<] [>]                     │
├──────────────────────────────────────────────────┤
│ 本地版本 (ours)        │ 远程版本 (theirs)         │
│ ┌────────────────────┐ │ ┌──────────────────────┐ │
│ │ fn foo() {         │ │ │ fn foo() {           │ │
│ │   let x = 1;       │ │ │   let x = 2;         │ │
│ │ }                  │ │ │ }                    │ │
│ └────────────────────┘ │ └──────────────────────┘ │
├──────────────────────────────────────────────────┤
│ 合并结果（可编辑）                                 │
│ ┌──────────────────────────────────────────────┐ │
│ │ fn foo() {                                   │ │
│ │   let x = /* 选择 */;                        │ │
│ │ }                                            │ │
│ └──────────────────────────────────────────────┘ │
│ [接受左侧] [接受右侧] [手动编辑完成]               │
└──────────────────────────────────────────────────┘
```

用户点击“接受左侧/右侧”替换对应块；“手动编辑完成”接受当前文本。全部块处理后写回文件并 `git add`。


## 6. 平台适配

| 平台 | 注意点 |
|---|---|
| **Windows** | `keyring` 需启用 `windows-native` feature；使用 Windows Credential Manager |
| **macOS** | 需启用 `apple-native`；Keychain 自动可用，未签名 app 开发阶段可能每次询问 |
| **Linux** | 需启用 `linux-native` 或 `sync-secret-service`；依赖 GNOME Keyring / KWallet（DBus）；无桌面环境时 `keyring` 返回错误，降级内存缓存 + 每次弹窗；编译需 `libxcb-render0-dev libxkbcommon-dev libssl-dev` |


## 7. 开发阶段与验收标准

| 阶段 | 内容 | 验收标准 |
|---|---|---|
| **P0** | 配置读写 + keyring 存取 + 仓库列表 UI | 域名凭证存入 keyring 后 clone 私有仓库不弹窗 |
| **P1** | 单仓库 pull/push + 认证弹窗 | keyring 为空时弹窗，输入一次后自动保存，第二次静默通过 |
| **P2** | 批量串行操作 + 进度 + 换电脑恢复 | 改 `root_path` 后一键创建目录并 clone 全部仓库；单仓库失败不中断队列 |
| **P3** | 冲突检测 + 三路合并 + 冲突编辑器 | 文本冲突可逐块选择左/右/手动编辑，写回后 merge commit 成功；二进制文件标记为需手动处理 |
| **P4** | AI commit + 降级 | AI 不可用时回退模板 message，不阻塞批量流程；用户可编辑确认 |


## 8. 风险与规避清单

| 风险 | 规避 |
|---|---|
| 在 UI 线程做 Git 操作导致卡死 | 所有 Git 调用走工作线程，含 `status()` |
| 跨线程共享 `git2::Repository` | 对象仅存在于工作线程，用完即弃 |
| 在 `Prompter` 回调里调用 egui API | 回调只发 channel，egui 非线程安全 |
| 对二进制文件做 `merge_strings` | 检测 `\0` 字节，标记 `BinaryConflict` 跳过 |
| 认证弹窗密码明文显示 | `TextEdit::password(true)` |
| 批量操作重复触发 | `is_working` 标志 + 按钮禁用 |
| 密码写入配置文件或日志 | 仅存 keyring，配置文件不含密码/Key |
| `keyring` 默认 feature 为空导致凭证丢失 | 显式启用三平台后端 feature |
| AI 请求无超时阻塞批量 | 8 秒超时 + 模板降级 + 用户可跳过 |
| 大文件文本编辑卡顿 | 限制同时渲染行数，超大文件折叠显示 |


## 9. 完整认证流程（端到端）

```
工作线程处理仓库 A（私有仓库）：
  → 构建认证器：SSH agent 失败 → SSH key 失败 → credential helper 失败
  → keyring 无记录（首次）
  → 触发 EguiPrompter：发送 AuthRequired 事件，阻塞等待
UI 线程：
  → 弹出认证框，用户输入用户名+密码
  → 发送 AuthResponse，关闭弹窗
工作线程：
  → 收到凭证，存入 keyring，认证继续，操作完成
下次同一域名仓库 B：
  → keyring 有记录 → add_plaintext_credentials 注入
  → 认证静默通过，不弹窗
```

## 10. 构建与打包

### 10.1 前置条件

| 平台 | 需要 |
|---|---|
| Windows | Rust（rustup）+ **Visual Studio 2022 Build Tools 或 VS，勾选「使用 C++ 的桌面开发」**（提供 `link.exe`）。MinGW 不适用 MSVC 目标 |
| Linux | Rust + `libxkbcommon-dev libxcb-render0-dev libssl-dev` |
| macOS | Rust + Xcode Command Line Tools |

### 10.2 一键打包

**Windows** —— 双击项目根目录的 `build.bat`，或在终端执行：

```bat
build.bat                        :: release + 单元测试 + zip
build.bat -Profile debug -SkipTests -NoZip
build.bat -CheckOnly             :: 只检查工具链与链接器，不编译
```

**Linux / macOS** ——

```bash
./scripts/build.sh               # release + 单元测试 + tar.gz
./scripts/build.sh debug
NO_TESTS=1 NO_ARCHIVE=1 ./scripts/build.sh
```

脚本做四件事：定位 cargo → 准备链接器环境（Windows 上自动用 `vswhere` + DevShell 导入 MSVC 环境，失败回退 `vsdevcmd.bat`）→ 编译并跑测试 → 整理产物并压缩。

### 10.3 参数

| 参数（PowerShell） | 环境变量（sh） | 说明 |
|---|---|---|
| `-Profile release\|debug` | 第 1 个位置参数 | 默认 `release` |
| `-Target <triple>` | — | 交叉编译目标，默认 `rustc -vV` 的 host |
| `-Clean` | — | 编译前 `cargo clean` |
| `-SkipTests` | `NO_TESTS=1` | 跳过 `cargo test` |
| `-NoZip` | `NO_ARCHIVE=1` | 只整理目录，不压缩 |
| `-CheckOnly` | — | 仅自检环境，退出码 0 表示可编译 |
| `-Open` | — | 结束后打开 `dist` 目录 |
| `-StaticCrt` | — | 静态链接 C 运行时，产物不再依赖 `VCRUNTIME140.dll`（代价：下次构建全量重编） |

### 10.4 产物

```
dist/
├── git-multi-manager-1.0.0-windows-x64/
│   ├── git-multi-manager.exe      # strip + LTO 的 release 二进制
│   ├── config.toml.example        # 首次运行改 root_path 即可
│   ├── README.md
│   └── VERSION.txt                # 版本 / commit / target / rustc / 构建时间
└── git-multi-manager-1.0.0-windows-x64.zip
```

脚本结束会打印 exe 体积、commit（含 `-dirty` 标记）与 zip 的 SHA256，便于分发核对。

### 10.5 运行时依赖

默认构建导入的是系统 DLL 加 `VCRUNTIME140.dll`（VC++ 2015-2022 运行时，常见但非系统自带）。

- 目标机器已装 VC++ Redistributable 或本身装有 Visual Studio：直接运行即可。
- 需要真正做到单文件免安装：用 `build.bat -StaticCrt` 重新打包，产物的导入表不再包含 `VCRUNTIME140.dll`。

### 10.6 常见失败

| 现象 | 原因 / 处理 |
|---|---|
| `link.exe not found` / 大量 `LNK2019` | 未装 C++ 工作负载，或当前终端没有 MSVC 环境。跑 `build.bat -CheckOnly` 确认；按提示安装 Build Tools |
| `cargo not found` | 终端 PATH 未刷新。脚本会自动尝试 `%USERPROFILE%\.cargo\bin`；仍失败请重开终端 |
| `keyring` 相关 `dbus` / `secret-service` 错误（Linux） | 缺 `libssl-dev` 或桌面密钥环。无桌面环境时降级为内存缓存 + 每次弹窗 |
| `error: the lock file needs to be updated` | 依赖有变动。先执行 `cargo update` 并提交 `Cargo.lock`，再打包（脚本带 `--locked`） |

### 10.7 界面字体（中文显示）

egui 内置字体不含汉字，不注入则界面全是方框。程序**编译期内置**
`assets/fonts/PingFang-Regular.ttf`（PingFang SC Regular，约 10.5MB），与 exe 一起分发，
目标机器无需安装中文字体；只有内置数据不可用时才回退读取系统字体
（Windows：`msyh.ttc` → `Deng.ttf` → `simhei.ttf` → `simsun.ttc`；macOS：PingFang；
Linux：Noto CJK / 文泉驿）。

- 体积：exe 约 19MB（代码 8.7MB + 字体 10.5MB）。sfnt 是已压缩的字形数据，zip 省不下多少。
- 想瘦身：换更小的子集字体，或删掉 `src/fonts.rs` 里的 `include_bytes!` 只走系统字体
  （此时目标机器必须自带中文字体）。
- 许可：PingFang 是苹果的系统字体，对外分发前请自行确认授权。