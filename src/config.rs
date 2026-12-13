//! 配置文件读写与校验：TOML 持久化，只保存非敏感信息。
//! V2 要求在加载与保存两端都校验，且保存必须原子替换 + 保留有限备份。

use crate::models::{AppConfig, AuthProfile, CONFIG_VERSION};
use std::path::{Component, Path, PathBuf};

/// 默认配置文件名。
pub const CONFIG_FILE: &str = "config.toml";
const BACKUP_COUNT: usize = 3;

/// 校验结果：errors 阻止加载/保存，warnings 仅提示（如引用了不存在的 profile）。
#[derive(Debug, Default)]
pub struct Validation {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl Validation {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }

    #[allow(dead_code)] // 预留给调用方一次性获取失败列表的场景
    pub fn into_result(self) -> Result<Vec<String>, String> {
        if self.ok() {
            Ok(self.warnings)
        } else {
            Err(self.errors.join("；"))
        }
    }
}

/// 配置文件查找顺序：
/// 1. 可执行文件同目录（便于绿色版随程序分发）
/// 2. 当前工作目录
/// 若都不存在，返回可执行目录下的路径，由调用方决定新建。
pub fn config_path() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()));
    if let Some(dir) = &exe_dir {
        let candidate = dir.join(CONFIG_FILE);
        if candidate.exists() {
            return candidate;
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let candidate = cwd.join(CONFIG_FILE);
    if candidate.exists() {
        return candidate;
    }
    exe_dir
        .map(|d| d.join(CONFIG_FILE))
        .unwrap_or_else(|| PathBuf::from(CONFIG_FILE))
}

pub fn load(path: &Path) -> Result<AppConfig, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取配置 {} 失败: {}", path.display(), e))?;
    let mut config: AppConfig =
        toml::from_str(&text).map_err(|e| format!("解析配置 {} 失败: {}", path.display(), e))?;

    let validation = validate(&config);
    if !validation.ok() {
        // 未知版本等错误：绝不写回，避免覆盖用户原配置。
        return Err(format!("配置校验失败: {}", validation.errors.join("；")));
    }
    // V1 配置缺少 config_version：在内存中迁移到 V2，落盘由显式保存触发。
    if config.config_version < CONFIG_VERSION {
        config.config_version = CONFIG_VERSION;
    }
    Ok(config)
}

/// 保存配置：先写临时文件并 sync，备份旧文件，最后原子替换。
pub fn save(path: &Path, config: &AppConfig) -> Result<(), String> {
    if !validate(config).ok() {
        return Err("配置未通过校验，已拒绝保存".into());
    }
    let text = toml::to_string_pretty(config).map_err(|e| format!("序列化配置失败: {}", e))?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {}", e))?;
    }

    // 临时文件与目标同目录，保证 rename 是同一文件系统内的原子操作。
    let tmp = path.with_extension("toml.tmp");
    {
        let mut file =
            std::fs::File::create(&tmp).map_err(|e| format!("创建临时配置失败: {}", e))?;
        use std::io::Write;
        file.write_all(text.as_bytes())
            .map_err(|e| format!("写入临时配置失败: {}", e))?;
        file.sync_all()
            .map_err(|e| format!("同步临时配置失败: {}", e))?;
    }

    rotate_backups(path)?;
    // Windows 的 rename 不能覆盖已存在文件；旧文件此时已转存为 bak.1。
    if path.exists() {
        std::fs::remove_file(path).map_err(|e| format!("移除旧配置失败: {}", e))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("替换配置失败: {}", e)
    })
}

/// 备份轮转：保留最近 BACKUP_COUNT 份，编号越大越旧。
fn rotate_backups(path: &Path) -> Result<(), String> {
    let backup = |n: usize| -> PathBuf {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".bak.{}", n));
        path.with_file_name(name)
    };
    let oldest = backup(BACKUP_COUNT);
    if oldest.exists() {
        std::fs::remove_file(&oldest).map_err(|e| format!("清理旧备份失败: {}", e))?;
    }
    for n in (1..BACKUP_COUNT).rev() {
        let src = backup(n);
        if src.exists() {
            std::fs::rename(&src, backup(n + 1)).map_err(|e| format!("轮转备份失败: {}", e))?;
        }
    }
    if path.exists() {
        std::fs::rename(path, backup(1)).map_err(|e| format!("备份当前配置失败: {}", e))?;
    }
    Ok(())
}

/// 配置校验：版本、ID 唯一性、路径安全、路径冲突、URL、Profile 引用与 AI endpoint。
pub fn validate(config: &AppConfig) -> Validation {
    let mut v = Validation::default();

    if config.config_version == 0 || config.config_version > CONFIG_VERSION {
        v.errors.push(format!(
            "不支持的 config_version={}（当前支持 1..{}），已拒绝覆盖原配置",
            config.config_version, CONFIG_VERSION
        ));
    }

    if config.root_path.trim().is_empty() {
        v.errors.push("root_path 不能为空".into());
    }

    // 外观值写错不该拦住保存（退化成黑夜即可），但要给出提示，避免用户
    // 在配置文件里改半天却看不出为什么没生效。
    let theme = config.ui.theme.trim().to_ascii_lowercase();
    if theme != "dark" && theme != "light" {
        v.warnings.push(format!(
            "[ui] theme = \"{}\" 无法识别，按黑夜处理（可选 dark / light）",
            config.ui.theme
        ));
    }

    let mut ids = std::collections::BTreeSet::new();
    let mut paths: Vec<(String, PathBuf)> = Vec::new();

    for repo in &config.repos {
        if repo.id.trim().is_empty() {
            v.errors.push("存在空的仓库 id".into());
        } else if !ids.insert(repo.id.clone()) {
            v.errors.push(format!("仓库 id 重复: {}", repo.id));
        }

        // 路径来源二选一：local_path（绝对）优先，否则 root_path + subpath。
        let local = repo.local_path.as_deref().map(str::trim).unwrap_or("");
        let resolved: Option<PathBuf> = if !local.is_empty() {
            let raw = Path::new(local);
            if !raw.is_absolute() {
                v.errors.push(format!(
                    "仓库 {} 的 local_path 必须是绝对路径: {}",
                    repo.id, local
                ));
                None
            } else {
                Some(normalize_lexical(raw))
            }
        } else {
            match safe_subpath(&repo.subpath) {
                Ok(rel) => Some(normalize_lexical(
                    &PathBuf::from(&config.root_path).join(rel),
                )),
                Err(e) => {
                    v.errors
                        .push(format!("仓库 {} 的 subpath 不安全: {}", repo.id, e));
                    None
                }
            }
        };

        if let Some(full) = resolved {
            // 重复路径与互相嵌套都会导致两个任务争用同一工作区。
            for (other_id, other) in &paths {
                if full == *other {
                    v.errors
                        .push(format!("仓库 {} 与 {} 指向同一路径", repo.id, other_id));
                } else if is_ancestor(&full, other) || is_ancestor(other, &full) {
                    v.errors
                        .push(format!("仓库 {} 与 {} 路径互相嵌套", repo.id, other_id));
                }
            }
            paths.push((repo.id.clone(), full));
        }

        if repo.remote_url.trim().is_empty() {
            v.errors
                .push(format!("仓库 {} 的 remote_url 为空", repo.id));
        } else if parse_remote(&repo.remote_url).is_none() {
            v.errors.push(format!(
                "仓库 {} 的 remote_url 格式不受支持: {}",
                repo.id, repo.remote_url
            ));
        }
        if repo.remote_name.trim().is_empty()
            || repo.remote_name.contains(|c: char| c.is_whitespace())
            || repo.remote_name == ".."
            || repo.remote_name == "."
        {
            v.errors
                .push(format!("仓库 {} 的 remote_name 非法", repo.id));
        }
        if let Some(profile_id) = &repo.auth_profile_id {
            if config.find_profile(profile_id).is_none() {
                v.warnings.push(format!(
                    "仓库 {} 引用了不存在的认证 Profile: {}（将显示为待配置认证）",
                    repo.id, profile_id
                ));
            }
        }
    }

    let mut profile_ids = std::collections::BTreeSet::new();
    for profile in &config.auth.profiles {
        validate_profile(profile, &mut v);
        if profile.id.trim().is_empty() {
            v.errors.push("存在空的认证 Profile id".into());
        } else if !profile_ids.insert(profile.id.clone()) {
            v.errors
                .push(format!("认证 Profile id 重复: {}", profile.id));
        }
    }

    validate_ai_endpoint(&config.ai.endpoint, &mut v);

    if config.git.operation_timeout_seconds == 0 {
        v.errors.push("operation_timeout_seconds 必须大于 0".into());
    }
    match config.git.default_pull_strategy.as_str() {
        "ff_only" | "merge" => {}
        other => v
            .errors
            .push(format!("未知的 default_pull_strategy: {}", other)),
    }
    // 危险开关即使被手工写入配置也不生效，只给出明确提示。
    if config.git.allow_force_push {
        v.warnings
            .push("allow_force_push 已配置但 V2 永远不执行 Force Push".into());
    }
    if config.git.auto_stash {
        v.warnings
            .push("auto_stash 已配置但 V2 永不自动 Stash".into());
    }

    v
}

fn validate_profile(profile: &AuthProfile, v: &mut Validation) {
    match profile.credential_kind.as_str() {
        "ssh_agent" | "ssh_key" | "pat" | "username_password" | "credential_helper" => {}
        other => v.errors.push(format!(
            "认证 Profile {} 的 credential_kind 未知: {}",
            profile.id, other
        )),
    }
    match profile.protocol.as_str() {
        "ssh" | "https" => {}
        other => v.errors.push(format!(
            "认证 Profile {} 的 protocol 未知: {}",
            profile.id, other
        )),
    }
    if profile.host.trim().is_empty() {
        v.errors
            .push(format!("认证 Profile {} 的 host 为空", profile.id));
    }
    if profile.credential_kind == "pat" && profile.username.is_none() {
        v.warnings.push(format!(
            "认证 Profile {} 使用 PAT 但未配置 username",
            profile.id
        ));
    }
}

/// AI endpoint 必须是 HTTPS；仅本地回环允许显式使用 HTTP。
fn validate_ai_endpoint(endpoint: &str, v: &mut Validation) {
    if endpoint.trim().is_empty() {
        v.errors.push("AI endpoint 不能为空".into());
        return;
    }
    let Some((scheme, rest)) = endpoint.split_once("://") else {
        v.errors.push("AI endpoint 缺少协议".into());
        return;
    };
    let host_port = rest.split('/').next().unwrap_or(rest);
    let host = host_port
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(host_port)
        .split(':')
        .next()
        .unwrap_or("")
        .trim_matches(['[', ']']);
    let local = matches!(host, "localhost" | "127.0.0.1" | "::1");
    match scheme.to_ascii_lowercase().as_str() {
        "https" => {}
        "http" if local => v
            .warnings
            .push("AI endpoint 使用本地回环 HTTP，已按例外允许".into()),
        _ => v
            .errors
            .push("AI endpoint 必须使用 HTTPS（仅本地回环可用 HTTP）".into()),
    }
}

/// 运行期二次校验 AI endpoint（不产生警告，只回答是否允许使用）。
pub fn validate_ai_endpoint_for_use(endpoint: &str) -> bool {
    let mut v = Validation::default();
    validate_ai_endpoint(endpoint, &mut v);
    v.errors.is_empty()
}

/// subpath 必须是相对路径：拒绝绝对路径、盘符、UNC 与 `..` 穿越。
pub fn safe_subpath(subpath: &str) -> Result<PathBuf, String> {
    if subpath.trim().is_empty() {
        return Err("不能为空".into());
    }
    let path = Path::new(subpath);
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir => return Err("禁止 .. 目录穿越".into()),
            Component::RootDir | Component::Prefix(_) => {
                return Err("必须是相对路径（禁止绝对路径/盘符/UNC）".into())
            }
        }
    }
    let normalized = normalize_lexical(path);
    if normalized.as_os_str().is_empty() || normalized == Path::new(".") {
        return Err("未指向有效子目录".into());
    }
    Ok(normalized)
}

/// 供其他模块（如 Preflight）做路径一致性比较的词法规范化入口。
pub fn normalize_for_check(path: &Path) -> PathBuf {
    normalize_lexical(path)
}

/// 确保仓库本地目录存在（含多级父目录）。表单保存与 Clone 前共用。
///
/// 为什么在这里而不是 worker：用户在管理界面保存仓库后要立即看到「文件夹已就绪」，
/// 不能等到第一次 Clone 才发现路径不可写。已存在的路径若不是目录，直接报错而不是
/// 让后续 `create_dir_all` 抛一句看不懂的系统错误。
pub fn ensure_repo_dir(config: &AppConfig, repo: &crate::models::RepoConfig) -> Result<PathBuf, String> {
    let path = normalize_lexical(&config.repo_path(repo));
    if path.as_os_str().is_empty() {
        return Err(format!("仓库 {} 的本地路径为空", repo.id));
    }
    if path.exists() {
        if !path.is_dir() {
            return Err(format!(
                "{} 的本地路径已存在但不是目录，拒绝占用: {}",
                repo.id,
                path.display()
            ));
        }
        return Ok(path);
    }
    std::fs::create_dir_all(&path)
        .map_err(|e| format!("创建目录 {} 失败: {}", path.display(), e))?;
    Ok(path)
}

/// 纯词法规范化：不访问文件系统，避免对尚未 Clone 的路径产生副作用。
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_ancestor(ancestor: &Path, child: &Path) -> bool {
    child.starts_with(ancestor) && child != ancestor
}

/// 生成一份带注释的 V2 示例配置文本（新建配置时使用）。
pub fn example_text() -> String {
    r#"# Git 多仓库管理工具配置（V2）
# 换电脑后只需修改 root_path，然后在界面点击「恢复全部仓库」。
# 密码 / PAT / 私钥 / API Key 一律不写在这里，存入系统密钥环。
config_version = 2
root_path = "C:/Code"
status_refresh_seconds = 60

[[repos]]
id = "company-backend"
display_name = "Company Backend"
remote_url = "git@github.com:company/backend.git"
subpath = "Company/backend"
# local_path（可选）：填绝对路径时优先于 subpath，目录不存在会由界面自动创建。
# 适合「不同内容放不同盘/不同父目录」：local_path = "D:/repos/backend"
default_branch = "main"
remote_name = "origin"
auth_profile_id = "github-company"
tags = ["company", "backend"]
enabled = true

[[repos]]
id = "personal-tools"
remote_url = "https://github.com/example/tools.git"
subpath = "Personal/tools"
default_branch = "main"
enabled = true

[[auth.profiles]]
id = "github-company"
host = "github.com"
protocol = "ssh"
username = "git"
credential_kind = "ssh_agent"

[[auth.profiles]]
id = "github-personal"
host = "github.com"
protocol = "https"
username = "example"
credential_kind = "pat"

# V1 的 [auth.domains] 仍可继续使用，但推荐 V2 Profile 以支持同 host 多账号。
[auth.domains]
"gitlab.com" = "your-username"

[git]
default_pull_strategy = "ff_only"
fetch_prune = false
auto_stash = false
allow_force_push = false
operation_timeout_seconds = 300

[ai]
enabled = false
endpoint = "https://api.openai.com/v1/chat/completions"
model = "gpt-4o-mini"
max_diff_bytes = 8192
require_send_confirmation = true
redact_secrets = true

[ui]
# 外观：dark（黑夜，默认）/ light（白天）。界面右上角按钮可直接切换并写回这里。
theme = "dark"
"#
    .to_string()
}

/// 从 URL 提取域名，供 keyring / auth-git2 使用。
/// 支持 `git@host:path`、`https://user@host:port/path`、`ssh://git@host/path`。
pub fn extract_domain(url: &str) -> String {
    parse_remote(url).map(|(host, _)| host).unwrap_or_default()
}

/// 解析 remote URL 为 (host, protocol)。不支持的协议返回 None。
pub fn parse_remote(url: &str) -> Option<(String, String)> {
    let s = url.trim();
    if let Some(idx) = s.find("://") {
        let protocol = s[..idx].to_ascii_lowercase();
        if protocol != "https" && protocol != "http" && protocol != "ssh" {
            return None;
        }
        let rest = &s[idx + 3..];
        let host_port = rest.rsplit_once('@').map(|(_, h)| h).unwrap_or(rest);
        let end = host_port.find('/').unwrap_or(host_port.len());
        let host = host_port[..end].to_string();
        if host.is_empty() {
            return None;
        }
        Some((host, protocol))
    } else {
        // scp 风格：git@host:path
        let (user_host, path) = s.split_once(':')?;
        if path.is_empty() {
            return None;
        }
        let host = user_host
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(user_host);
        if host.is_empty() || host.contains('/') {
            return None;
        }
        Some((host.to_string(), "ssh".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_subpaths() {
        assert!(safe_subpath("a/b").is_ok());
        assert!(safe_subpath("../escape").is_err());
        assert!(safe_subpath("a/../../b").is_err());
        assert!(safe_subpath("/abs").is_err());
        assert!(safe_subpath("C:/abs").is_err());
        assert!(safe_subpath(r"\\server\share").is_err());
    }

    #[test]
    fn parses_remote_urls() {
        assert_eq!(
            parse_remote("git@github.com:company/backend.git"),
            Some(("github.com".into(), "ssh".into()))
        );
        // 端口必须保留：auth-git2 的 domain_from_url 也返回 "host:port"，
        // 去掉端口会导致 keyring 凭证与认证链的 domain 对不上。
        assert_eq!(
            parse_remote("https://user@gitlab.com:8443/a/b.git"),
            Some(("gitlab.com:8443".into(), "https".into()))
        );
        assert!(parse_remote("garbage").is_none());
    }

    fn repo(id: &str, subpath: &str) -> crate::models::RepoConfig {
        crate::models::RepoConfig {
            id: id.into(),
            remote_url: "git@h:a.git".into(),
            subpath: subpath.into(),
            ..Default::default()
        }
    }

    /// 示例配置必须能被解析，且外观默认黑夜；改成白天后经序列化往返仍是白天。
    #[test]
    fn example_config_roundtrips_with_theme() {
        let mut config: AppConfig =
            toml::from_str(&example_text()).expect("示例配置必须能解析");
        assert_eq!(config.ui.theme, "dark", "示例配置应默认黑夜");
        assert!(validate(&config).ok(), "示例配置应当通过校验");

        config.ui.theme = "light".into();
        let text = toml::to_string_pretty(&config).expect("序列化配置");
        let back: AppConfig = toml::from_str(&text).expect("回读配置");
        assert_eq!(back.ui.theme, "light");
    }

    /// 外观值写错只警告不拦保存，否则用户为了换个配色得先修好别的字段。
    #[test]
    fn unknown_theme_warns_but_keeps_config_valid() {
        let mut config = AppConfig::default();
        config.root_path = "/code".into();
        config.ui.theme = "dusk".into();
        let v = validate(&config);
        assert!(v.ok(), "外观值非法不应阻断保存");
        assert!(
            v.warnings.iter().any(|w| w.contains("theme")),
            "缺少外观警告: {:?}",
            v.warnings
        );
    }

    #[test]
    fn rejects_duplicate_and_nested_paths() {
        let mut config = AppConfig::default();
        config.root_path = "/code".into();
        config.repos = vec![repo("a", "x"), repo("b", "x")];
        assert!(validate(&config)
            .errors
            .iter()
            .any(|e| e.contains("同一路径")));

        config.repos = vec![repo("a", "x"), repo("b", "x/y")];
        assert!(validate(&config).errors.iter().any(|e| e.contains("嵌套")));
    }

    #[test]
    fn local_path_takes_precedence_and_must_be_absolute() {
        let mut config = AppConfig::default();
        config.root_path = "/code".into();

        // 相对路径进 local_path 属于配置错误：它会绕过 root_path 语义，必须拒绝。
        let mut relative = repo("a", "");
        relative.local_path = Some("repos/a".into());
        config.repos = vec![relative];
        let errors = validate(&config).errors.join("；");
        assert!(errors.contains("local_path 必须是绝对路径"), "{}", errors);

        let abs = std::env::temp_dir().join("gmm-precedence");
        let mut absolute = repo("a", "ignored/sub");
        absolute.local_path = Some(abs.to_string_lossy().to_string());
        config.repos = vec![absolute];
        let errors = validate(&config).errors.join("；");
        assert!(errors.is_empty(), "{}", errors);
        // local_path 生效后 subpath 不再参与拼接。
        assert_eq!(config.repo_path(&config.repos[0]), abs);
    }

    #[test]
    fn ensure_repo_dir_creates_nested_dirs_and_rejects_file_collision() {
        let base = std::env::temp_dir().join(format!("gmm-ensure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mut config = AppConfig::default();
        config.root_path = base.to_string_lossy().to_string();

        let created = ensure_repo_dir(&config, &repo("a", "team/sub/api")).expect("create dirs");
        assert!(created.is_dir());
        // 幂等：已存在的目录再调一次不报错
        assert!(ensure_repo_dir(&config, &repo("a", "team/sub/api")).is_ok());

        // 路径被普通文件占位时必须报错，而不是把它当目录继续用
        let blocker = base.join("team").join("blocker");
        std::fs::write(&blocker, b"x").expect("write blocker file");
        let mut blocked = config.clone();
        blocked.root_path = blocker.to_string_lossy().to_string();
        assert!(ensure_repo_dir(&blocked, &repo("b", "child")).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }
}
