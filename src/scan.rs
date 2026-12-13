//! 根目录扫描：把用户「已有的」仓库目录一次性纳入配置。
//!
//! 为什么需要它：新用户手上已经有一堆 clone 好的仓库，让他在管理界面里逐个
//! 手填地址、分支、子目录，既容易填错，也违背「根目录 + 子目录」的设计初衷。
//! 这里只做**只读探测**：扫目录、读本地 `.git/config`，不联网、不改工作区。
//!
//! 三条硬规则（都是为了避免污染配置）：
//! 1. 只认 `.git` 的存在，不猜「看起来像仓库」的目录；
//! 2. 识别到仓库立刻停止下钻——子模块与 worktree 都在父仓库内部，继续扫只会
//!    得到互相嵌套的路径，而 `config::validate` 明确禁止嵌套；
//! 3. 判不准的一律不进配置，只带原因回报给界面，绝不静默丢弃。

use crate::config;
use crate::models::{self, AppConfig, RepoConfig};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// 默认扫描深度（root 的直接子目录记为第 1 层）。
/// 4 层足够覆盖 `团队/分组/项目` 这类组织方式，再深基本是仓库内部结构。
pub const DEFAULT_MAX_DEPTH: usize = 4;

/// 不进入的目录名（大小写不敏感）。这些目录里的 `.git` 通常是依赖包自带的，
/// 纳入管理只会让配置表被 npm / cargo 的依赖淹没。
const EXCLUDED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "vendor",
    "dist",
    "build",
    "obj",
    "coverage",
    "__pycache__",
    "venv",
    "pods",
    "deriveddata",
    // 默认根目录是用户目录时，AppData 里有大量工具自带的 .git，扫进来毫无意义。
    "appdata",
];

/// 单个扫描结果的状态。顺序即 UI 展示优先级：可导入的在最前。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemStatus {
    Importable,
    /// 同一路径已在配置中，重复导入会被 validate 拒绝。
    Existing,
    /// 没有配置任何 remote：本工具所有网络操作都依赖 remote，无法管理。
    NoRemote,
    /// remote 存在但格式不受支持（如本地裸库路径、file:// 之外的私有协议）。
    UnsupportedRemote,
    /// 裸仓库没有工作区，无法 pull / commit / 检查改动。
    Bare,
    /// libgit2 打不开（权限、损坏、版本过新），原因写进 `detail`。
    Unreadable,
    /// 扫描根自身就是仓库：继续扫下去得到的都是嵌套路径。
    RootItself,
}

impl ItemStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Importable => "可导入",
            Self::Existing => "已在配置中",
            Self::NoRemote => "无远程地址",
            Self::UnsupportedRemote => "远程地址不支持",
            Self::Bare => "裸仓库（无工作区）",
            Self::Unreadable => "无法读取",
            Self::RootItself => "根目录本身是仓库",
        }
    }

    pub fn can_import(self) -> bool {
        matches!(self, Self::Importable)
    }
}

#[derive(Debug, Clone)]
pub struct ScanItem {
    /// 仓库所在的绝对路径。
    pub abs_path: PathBuf,
    /// 相对扫描根的 `/` 分隔子路径，直接写进 `RepoConfig::subpath`。
    pub subpath: String,
    pub remote_url: Option<String>,
    pub remote_name: String,
    pub branch: Option<String>,
    pub status: ItemStatus,
    /// 判不准时的补充说明（例如 libgit2 的原始错误）。
    pub detail: String,
}

impl ScanItem {
    /// 目录名作为展示名：用户认的是「这个文件夹叫什么」，不是 id。
    pub fn display_name(&self) -> String {
        self.abs_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| self.subpath.clone())
    }

    /// 转成配置项。仅 `Importable` 有结果——其余状态转出来的配置必然过不了校验。
    pub fn to_repo_config(&self, repos: &[RepoConfig]) -> Option<RepoConfig> {
        if !self.status.can_import() {
            return None;
        }
        let url = self.remote_url.clone()?;
        let name = self.display_name();
        Some(RepoConfig {
            id: models::unique_id(&models::slug_id(&name), repos),
            remote_url: url,
            display_name: Some(name),
            subpath: self.subpath.clone(),
            // 扫描只在根目录内部进行，因此一律用相对路径：换电脑/换盘符时
            // 只改 root_path 一行就够，不会留下一堆写死的绝对路径。
            local_path: None,
            default_branch: self.branch.clone(),
            remote_name: if self.remote_name.trim().is_empty() {
                "origin".into()
            } else {
                self.remote_name.clone()
            },
            auth_profile_id: None,
            tags: Vec::new(),
            enabled: true,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ScanReport {
    pub root: PathBuf,
    pub items: Vec<ScanItem>,
    /// 目录读不动、层级截断等非致命问题；不阻断导入，但要让用户看见。
    pub warnings: Vec<String>,
}

impl ScanReport {
    /// 可直接导入的条目数。
    pub fn importable_count(&self) -> usize {
        self.items.iter().filter(|i| i.status.can_import()).count()
    }

    /// 除「可导入」外还有多少条需要用户知道的结果。
    pub fn skipped_count(&self) -> usize {
        self.items.len() - self.importable_count()
    }
}

/// 扫描根目录下的 Git 仓库。`existing` 只用于判断「已在配置中」。
pub fn scan(root: &Path, existing: &AppConfig, max_depth: usize) -> Result<ScanReport, String> {
    let root = config::normalize_for_check(root);
    let meta = std::fs::metadata(&root)
        .map_err(|e| format!("无法访问根目录 {}: {}", root.display(), e))?;
    if !meta.is_dir() {
        return Err(format!("根目录不是文件夹: {}", root.display()));
    }

    let mut report = ScanReport {
        root: root.clone(),
        items: Vec::new(),
        warnings: Vec::new(),
    };

    let existing_paths: BTreeSet<PathBuf> = existing
        .repos
        .iter()
        .map(|r| config::normalize_for_check(&existing.repo_path(r)))
        .collect();

    // 根目录自身是仓库：不能再往下走，否则每个子目录都会成为嵌套路径。
    if is_git_dir(&root) {
        report.items.push(ScanItem {
            abs_path: root.clone(),
            subpath: String::new(),
            remote_url: None,
            remote_name: String::new(),
            branch: None,
            status: ItemStatus::RootItself,
            detail: "根目录本身是一个 Git 仓库；若它内部还有多个仓库，请把根目录设为它的父目录".into(),
        });
        report.warnings.push(
            "根目录本身是一个 Git 仓库，已跳过其全部子目录。建议把根目录改为存放这些仓库的上级文件夹。"
                .into(),
        );
        return Ok(report);
    }

    // 显式栈代替递归：目录层级再深也不会栈溢出，且便于统计深度。
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.clone(), 1)];
    while let Some((dir, depth)) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            // 单个目录权限不足不该中断整次扫描：跳过并记录。
            Err(e) => {
                report
                    .warnings
                    .push(format!("无法读取目录 {}: {}", dir.display(), e));
                continue;
            }
        };

        let mut found: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            // 不跟随符号链接 / junction：既防目录环，也防扫描跑出根目录。
            let file_type = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if file_type.is_symlink() || !file_type.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // 以 '.' 开头的一律不进（.git、.github、.venv、.idea …）。
            if name.starts_with('.') {
                continue;
            }
            if EXCLUDED_DIRS
                .iter()
                .any(|ex| ex.eq_ignore_ascii_case(&name))
            {
                continue;
            }
            if is_git_dir(&path) {
                found.push(path);
            } else if depth < max_depth {
                stack.push((path, depth + 1));
            } else {
                // 到达深度上限：记录而非静默丢弃，用户可据此调大上限。
                report.warnings.push(format!(
                    "已到深度上限 {}，未继续进入: {}",
                    max_depth,
                    path.display()
                ));
            }
        }

        found.sort();
        for path in found {
            report.items.push(inspect_repo(&path, &root, &existing_paths));
        }
    }

    // 遍历顺序取决于文件系统，结果顺序必须稳定，否则同一目录扫两次报告不一致。
    report
        .items
        .sort_by(|a, b| a.subpath.to_lowercase().cmp(&b.subpath.to_lowercase()));
    Ok(report)
}

/// 判断目录是否为一个 Git 仓库根：`.git` 是目录（普通仓库）或文件（worktree / 子模块）。
fn is_git_dir(path: &Path) -> bool {
    let dot_git = path.join(".git");
    dot_git.is_dir() || dot_git.is_file()
}

/// 读取单个仓库的 remote / 分支并归类。任何失败都降级成状态，不向上抛错。
fn inspect_repo(path: &Path, root: &Path, existing: &BTreeSet<PathBuf>) -> ScanItem {
    let subpath = path
        .strip_prefix(root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"));

    let mut item = ScanItem {
        abs_path: path.to_path_buf(),
        subpath,
        remote_url: None,
        remote_name: "origin".into(),
        branch: None,
        status: ItemStatus::Unreadable,
        detail: String::new(),
    };

    if existing.contains(&config::normalize_for_check(path)) {
        item.status = ItemStatus::Existing;
        item.detail = "该路径已有一条配置，重复导入会被校验拒绝".into();
    }

    let repo = match git2::Repository::open(path) {
        Ok(repo) => repo,
        Err(e) => {
            item.status = ItemStatus::Unreadable;
            item.detail = e.message().to_string();
            return item;
        }
    };

    if repo.is_bare() {
        item.status = ItemStatus::Bare;
        item.detail = "裸仓库没有工作区，无法拉取、提交或检查改动".into();
        return item;
    }

    let (remote_name, remote_url) = pick_remote(&repo);
    item.remote_name = remote_name;
    item.remote_url = remote_url;
    // HEAD 可能是 unborn（新建的空仓库）或 detached，两种情况都不写分支，
    // 让 `RepoConfig::branch()` 回退默认值，而不是把一个假的 "(detached)" 存进配置。
    item.branch = repo
        .head()
        .ok()
        .filter(|h| h.is_branch())
        .and_then(|h| h.shorthand().map(str::to_string).ok());

    if item.status == ItemStatus::Existing {
        return item;
    }

    item.status = match item.remote_url.as_deref() {
        None => {
            item.detail = "仓库没有配置任何 remote；手工加 remote 后重新扫描即可导入".into();
            ItemStatus::NoRemote
        }
        Some(url) if config::parse_remote(url).is_none() => {
            item.detail = format!("无法识别的 remote 地址: {}", url);
            ItemStatus::UnsupportedRemote
        }
        Some(_) => ItemStatus::Importable,
    };
    item
}

/// 取 remote：优先 origin（本工具与绝大多数工具链的默认名），否则取第一个已配置的。
/// 返回原始名字而不是统一改写，因为非 origin 仓库后续 fetch/push 也要用这个名。
fn pick_remote(repo: &git2::Repository) -> (String, Option<String>) {
    if let Ok(remote) = repo.find_remote("origin") {
        if let Ok(url) = remote.url() {
            if !url.trim().is_empty() {
                return ("origin".to_string(), Some(url.to_string()));
            }
        }
    }
    if let Ok(names) = repo.remotes() {
        for index in 0..names.len() {
            if let Ok(Some(name)) = names.get(index) {
                if let Ok(remote) = repo.find_remote(name) {
                    if let Ok(url) = remote.url() {
                        if !url.trim().is_empty() {
                            return (name.to_string(), Some(url.to_string()));
                        }
                    }
                }
            }
        }
    }
    ("origin".to_string(), None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    /// 每个测试用独立临时目录，避免并行执行互相干扰。
    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gmm-scan-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("create temp root");
        dir
    }

    fn init_repo(path: &Path, url: Option<&str>) -> git2::Repository {
        fs::create_dir_all(path).expect("create repo dir");
        let repo = git2::Repository::init(path).expect("git init");
        if let Some(url) = url {
            repo.remote("origin", url).expect("add remote");
        }
        repo
    }

    #[test]
    fn finds_nested_repos_and_stops_at_repo_boundary() {
        let root = temp_root("nested");
        init_repo(&root.join("team/api"), Some("git@github.com:org/api.git"));
        // 无 remote 的仓库：必须被识别出来但不允许导入。
        init_repo(&root.join("group/sub/web"), None);
        // 仓库内部的嵌套目录不应当被当成第二个仓库。
        init_repo(
            &root.join("team/api/vendor/inner"),
            Some("git@github.com:org/inner.git"),
        );

        let config = AppConfig::default();
        let report = scan(&root, &config, DEFAULT_MAX_DEPTH).expect("scan");
        let paths: Vec<&str> = report.items.iter().map(|i| i.subpath.as_str()).collect();
        assert_eq!(paths, vec!["group/sub/web", "team/api"]);

        let api = report
            .items
            .iter()
            .find(|i| i.subpath == "team/api")
            .expect("api found");
        assert_eq!(api.status, ItemStatus::Importable);
        assert_eq!(api.remote_name, "origin");
        assert_eq!(
            api.remote_url.as_deref(),
            Some("git@github.com:org/api.git")
        );

        let web = report
            .items
            .iter()
            .find(|i| i.subpath == "group/sub/web")
            .expect("web found");
        assert_eq!(web.status, ItemStatus::NoRemote);
        assert_eq!(report.importable_count(), 1);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn marks_already_configured_path() {
        let root = temp_root("existing");
        init_repo(&root.join("api"), Some("https://github.com/org/api.git"));

        let mut config = AppConfig::default();
        config.root_path = root.to_string_lossy().to_string();
        config.repos.push(RepoConfig {
            id: "api".into(),
            remote_url: "https://github.com/org/api.git".into(),
            display_name: Some("api".into()),
            subpath: "api".into(),
            ..RepoConfig::default()
        });

        let report = scan(&root, &config, DEFAULT_MAX_DEPTH).expect("scan");
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].status, ItemStatus::Existing);
        assert_eq!(report.importable_count(), 0);
        // 已存在的路径不能再被转成配置，否则 validate 会报路径重复。
        assert!(report.items[0].to_repo_config(&config.repos).is_none());

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn respects_depth_limit_and_excluded_dirs() {
        let root = temp_root("depth");
        init_repo(&root.join("a/b"), Some("git@github.com:org/b.git"));
        init_repo(
            &root.join("a/b/c/d/e"),
            Some("git@github.com:org/e.git"),
        );
        init_repo(
            &root.join("node_modules/pkg"),
            Some("git@github.com:org/pkg.git"),
        );

        let config = AppConfig::default();
        let report = scan(&root, &config, 2).expect("scan");
        let paths: Vec<&str> = report.items.iter().map(|i| i.subpath.as_str()).collect();
        // a/b 在第 2 层，被发现；a/b/c/d/e 更深的仓库因识别到 a/b 后不再下钻而不出现。
        assert_eq!(paths, vec!["a/b"]);
        // node_modules 被排除。
        assert!(report
            .items
            .iter()
            .all(|i| !i.subpath.contains("node_modules")));

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rejects_missing_root_and_flags_root_itself() {
        let missing = temp_root("missing").join("nope");
        assert!(scan(&missing, &AppConfig::default(), DEFAULT_MAX_DEPTH).is_err());

        let root = temp_root("self");
        init_repo(&root, Some("git@github.com:org/self.git"));
        init_repo(&root.join("child"), Some("git@github.com:org/child.git"));
        let report = scan(&root, &AppConfig::default(), DEFAULT_MAX_DEPTH).expect("scan");
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].status, ItemStatus::RootItself);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn id_is_derived_from_folder_name_and_kept_unique() {
        let root = temp_root("ids");
        init_repo(&root.join("x/api"), Some("git@github.com:org/api.git"));
        let config = AppConfig::default();
        let report = scan(&root, &config, DEFAULT_MAX_DEPTH).expect("scan");
        let item = &report.items[0];
        assert_eq!(item.display_name(), "api");

        let mut repos = vec![RepoConfig {
            id: "api".into(),
            ..RepoConfig::default()
        }];
        let cfg = item.to_repo_config(&repos).expect("importable");
        assert_eq!(cfg.id, "api-2");
        assert_eq!(cfg.subpath, "x/api");

        repos.clear();
        assert_eq!(item.to_repo_config(&repos).expect("importable").id, "api");

        fs::remove_dir_all(&root).ok();
    }
}
