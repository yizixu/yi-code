use crate::{
    command::{command, executable, run, text},
    i18n::t,
};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex, mpsc};
use std::time::{Duration, Instant};
use url::{Host, Url};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

fn git(dir: &Path) -> Result<Command> {
    let mut cmd = command(&executable("git.exe")?);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(key);
    }
    cmd.args([
        "--no-pager",
        "--literal-pathspecs",
        "-c",
        "core.quotepath=false",
        "-C",
    ])
    .arg(dir);
    Ok(cmd)
}

fn read<const N: usize>(dir: &Path, args: [&str; N]) -> Result<String> {
    Ok(text(run(git(dir)?.args(args), None, &[0])?))
}

pub fn root(dir: &Path) -> Result<PathBuf> {
    let path = read(dir, ["rev-parse", "--show-toplevel"])?;
    Ok(PathBuf::from(
        path.replace('/', std::path::MAIN_SEPARATOR_STR),
    ))
}

const PROJECT_KEY_TTL: Duration = Duration::from_secs(60);

struct CachedProjectKey {
    key: Option<String>,
    // None 表示这个路径已经有一次后台探测在排队或运行。
    refresh_after: Option<Instant>,
}

struct ProjectKeyProbe {
    dir: PathBuf,
    done: Option<mpsc::Sender<()>>,
}

static PROJECT_KEYS: LazyLock<Mutex<HashMap<PathBuf, CachedProjectKey>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static PROJECT_KEY_PROBES: LazyLock<Option<mpsc::Sender<ProjectKeyProbe>>> = LazyLock::new(|| {
    let (send, receive) = mpsc::channel::<ProjectKeyProbe>();
    std::thread::Builder::new()
        .name("git-project-keys".into())
        .spawn(move || {
            for ProjectKeyProbe { dir, done } in receive {
                let key = read_project_key(&dir);
                PROJECT_KEYS.lock().unwrap().insert(
                    dir,
                    CachedProjectKey {
                        key,
                        refresh_after: Some(Instant::now() + PROJECT_KEY_TTL),
                    },
                );
                if let Some(done) = done {
                    let _ = done.send(());
                }
            }
        })
        .ok()?;
    Some(send)
});

pub(crate) fn project_key(dir: &Path) -> Option<String> {
    let now = Instant::now();
    let mut keys = PROJECT_KEYS.lock().unwrap();
    let entry = keys.entry(dir.to_owned()).or_insert(CachedProjectKey {
        key: None,
        refresh_after: Some(now),
    });
    if entry.refresh_after.is_some_and(|at| at <= now) {
        let queued = PROJECT_KEY_PROBES.as_ref().is_some_and(|send| {
            send.send(ProjectKeyProbe {
                dir: dir.to_owned(),
                done: None,
            })
            .is_ok()
        });
        entry.refresh_after = (!queued).then_some(now + PROJECT_KEY_TTL);
    }
    entry.key.clone()
}

// 添加项目已在宿主命令线程执行，等待探测可让添加回执直接带上项目键。
pub(crate) fn prime_project_key(dir: &Path) {
    if let Some(send) = PROJECT_KEY_PROBES.as_ref() {
        let (done, completion) = mpsc::channel();
        if send
            .send(ProjectKeyProbe {
                dir: dir.to_owned(),
                done: Some(done),
            })
            .is_ok()
        {
            let _ = completion.recv();
        }
    }
}

fn read_project_key(dir: &Path) -> Option<String> {
    // 只识别项目自身的仓库，普通目录不能继承外层仓库的 origin。
    if !dir.join(".git").exists() {
        return None;
    }
    let mut cmd = git(dir).ok()?;
    let bytes = run(
        cmd.args([
            "config",
            "--local",
            "--null",
            "--get-all",
            "remote.origin.url",
        ]),
        None,
        &[0],
    )
    .ok()?;
    let origin = bytes.split(|&byte| byte == 0).next()?;
    remote_project_key(std::str::from_utf8(origin).ok()?)
}

fn remote_project_key(origin: &str) -> Option<String> {
    let origin = origin.trim();
    if origin.contains('\\') || origin.chars().any(char::is_control) {
        return None;
    }
    let url = if origin.contains("://") {
        Url::parse(origin).ok()?
    } else {
        // Git 也接受 [user@]host:path，包括带方括号的 IPv6 地址。
        let (authority, path) = origin
            .split_once("]:")
            .filter(|(prefix, _)| prefix.contains('['))
            .map(|(prefix, path)| (&origin[..=prefix.len()], path))
            .or_else(|| origin.split_once(':'))?;
        if authority.contains(['/', '?', '#'])
            || (authority.len() == 1 && authority.as_bytes()[0].is_ascii_alphabetic())
            || path.starts_with(':')
        {
            return None;
        }
        Url::parse(&format!(
            "ssh://{authority}/{}",
            path.trim_start_matches('/')
        ))
        .ok()?
    };
    let default_port = match url.scheme() {
        "http" => 80,
        "https" => 443,
        "ssh" => 22,
        "git" => 9418,
        _ => return None,
    };
    let host = Host::parse(url.host_str()?.trim_end_matches('.')).ok()?;
    match &host {
        Host::Domain(name) if name == "localhost" || name.ends_with(".localhost") => return None,
        Host::Ipv4(ip) if ip.is_loopback() || ip.is_unspecified() => return None,
        Host::Ipv6(ip) if ip.is_loopback() || ip.is_unspecified() => return None,
        _ => {}
    }
    let path = url.path().trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.is_empty() {
        return None;
    }
    let path = if matches!(&host, Host::Domain(name) if name == "github.com") {
        path.to_ascii_lowercase().into()
    } else {
        std::borrow::Cow::Borrowed(path)
    };
    let port = url
        .port()
        .filter(|&port| port != default_port)
        .map_or_else(String::new, |port| format!(":{port}"));
    // 只散列仓库地址中的主机、非默认端口和路径。URL 的认证、查询和片段不参与。
    let identity = format!("{host}{port}/{path}");
    Some(format!("git-{:x}", Sha256::digest(identity.as_bytes())))
}

pub fn branch(dir: &Path) -> Result<String> {
    let name = read(dir, ["branch", "--show-current"])?;
    if name.is_empty() {
        read(dir, ["rev-parse", "--short", "HEAD"])
    } else {
        Ok(name)
    }
}

pub fn worktree(project: &Path, dir: &Path, branch: &str) -> Result<()> {
    run(
        git(project)?
            .args(["worktree", "add", "-b", branch, "--"])
            .arg(dir)
            .arg("HEAD"),
        None,
        &[0],
    )?;
    Ok(())
}

pub fn remove_worktree(project: &Path, dir: &Path, branch: Option<&str>) -> Result<()> {
    if dir.is_dir() {
        ensure!(
            changes(dir)?.is_empty(),
            "{}",
            t(
                "Worktree has uncommitted changes; automatic cleanup cancelled",
                "工作树存在未提交改动，已取消自动清理"
            )
        );
    }
    run(
        git(project)?.args(["worktree", "remove", "--"]).arg(dir),
        None,
        &[0],
    )?;
    if let Some(branch) = branch.map(str::trim).filter(|b| !b.is_empty())
        && main_branch(project).as_deref() != Some(branch)
        && !branch.starts_with('-')
    {
        let deleted = git(project)
            .and_then(|mut cmd| {
                cmd.args(["branch", "-d", "--", branch]);
                run(&mut cmd, None, &[0])
            })
            .is_ok();
        if !deleted && branch.starts_with("yi/") {
            let _ = git(project).and_then(|mut cmd| {
                cmd.args(["branch", "-D", "--", branch]);
                run(&mut cmd, None, &[0])
            });
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct Worktree {
    pub dir: PathBuf,
    pub branch: String,
}

pub fn worktrees(project: &Path) -> Result<Vec<Worktree>> {
    let bytes = run(
        git(project)?.args(["worktree", "list", "--porcelain", "-z"]),
        None,
        &[0],
    )?;
    let text = std::str::from_utf8(&bytes)?;
    Ok(text
        .split("\0\0")
        .filter_map(|record| {
            let mut fields = record.split('\0');
            let dir = Path::new(fields.next()?.strip_prefix("worktree ")?)
                .canonicalize()
                .ok()?;
            let mut branch = String::new();
            for field in fields {
                if field == "bare" || field.starts_with("prunable") {
                    return None;
                }
                if let Some(name) = field.strip_prefix("branch refs/heads/") {
                    branch = name.into();
                } else if branch.is_empty()
                    && let Some(head) = field.strip_prefix("HEAD ")
                {
                    branch = head.chars().take(8).collect();
                }
            }
            Some(Worktree { dir, branch })
        })
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Area {
    Staged,
    Working,
    Untracked,
}
impl Area {
    pub fn title(self) -> &'static str {
        match self {
            Self::Staged => t("Staged", "已暂存"),
            Self::Working => t("Unstaged", "未暂存"),
            Self::Untracked => t("Untracked", "未跟踪"),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Change {
    pub path: String,
    pub area: Area,
    pub status: char,
}

pub fn changes(dir: &Path) -> Result<Vec<Change>> {
    let bytes = run(
        git(dir)?.args([
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ]),
        None,
        &[0],
    )?;
    let mut files = Vec::new();
    for row in bytes.split(|c| *c == 0).filter(|s| !s.is_empty()) {
        ensure!(
            row.len() >= 4 && row[2] == b' ',
            "{}",
            t("Invalid Git status line", "Git 状态行无效")
        );
        let path = std::str::from_utf8(&row[3..])?;
        let mut push = |area, status: u8| {
            files.push(Change {
                path: path.into(),
                area,
                status: status.into(),
            })
        };
        if &row[..2] == b"??" {
            push(Area::Untracked, b'?');
        } else if matches!(
            &row[..2],
            b"DD" | b"AU" | b"UD" | b"UA" | b"DU" | b"AA" | b"UU"
        ) {
            push(Area::Working, b'U');
        } else {
            if row[0] != b' ' {
                push(Area::Staged, row[0]);
            }
            if row[1] != b' ' {
                push(Area::Working, row[1]);
            }
        }
    }
    Ok(files)
}

pub fn change_stats(dir: &Path, files: &[Change]) -> HashMap<Change, (usize, usize)> {
    let mut stats = HashMap::new();
    let collect_numstat = |cached: bool| -> HashMap<String, (usize, usize)> {
        let mut map = HashMap::new();
        let Ok(mut cmd) = git(dir) else {
            return map;
        };
        cmd.args([
            "diff",
            "--numstat",
            "-z",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
        ]);
        if cached {
            cmd.arg("--cached");
        }
        let Ok(bytes) = run(&mut cmd, None, &[0]) else {
            return map;
        };
        for record in bytes.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            let Ok(text) = std::str::from_utf8(record) else {
                continue;
            };
            let mut parts = text.splitn(3, '\t');
            let (Some(added), Some(deleted), Some(path)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if let (Ok(a), Ok(d)) = (added.parse::<usize>(), deleted.parse::<usize>()) {
                map.insert(path.to_owned(), (a, d));
            }
        }
        map
    };
    let staged = files
        .iter()
        .any(|f| f.area == Area::Staged)
        .then(|| collect_numstat(true));
    let working = files
        .iter()
        .any(|f| f.area == Area::Working)
        .then(|| collect_numstat(false));
    for file in files {
        match file.area {
            Area::Staged => {
                if let Some(pair) = staged.as_ref().and_then(|m| m.get(&file.path)).copied() {
                    stats.insert(file.clone(), pair);
                }
            }
            Area::Working => {
                if let Some(pair) = working.as_ref().and_then(|m| m.get(&file.path)).copied() {
                    stats.insert(file.clone(), pair);
                }
            }
            Area::Untracked => {
                if let Some(lines) = untracked_line_count(dir, &file.path) {
                    stats.insert(file.clone(), (lines, 0));
                }
            }
        }
    }
    stats
}

fn untracked_line_count(dir: &Path, path: &str) -> Option<usize> {
    use std::io::Read;
    let mut file = std::fs::File::open(dir.join(path)).ok()?;
    let mut buf = Vec::new();
    file.by_ref().take(256 * 1024).read_to_end(&mut buf).ok()?;
    if buf.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).lines().count())
}

pub fn diff(dir: &Path, file: &Change) -> Result<String> {
    if file.area == Area::Untracked {
        return untracked_diff(dir, &file.path);
    }
    let mut cmd = git(dir)?;
    cmd.args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-renames",
    ]);
    match file.area {
        Area::Staged => {
            cmd.args(["--cached", "--"]);
        }
        Area::Working => {
            cmd.arg("--");
        }
        Area::Untracked => unreachable!(),
    }
    Ok(text(run(cmd.arg(&file.path), None, &[0])?))
}

pub const DIFF_LIMIT_NOTICE: &str = "… 已显示前 800 行";

pub fn diff_limit_notice() -> &'static str {
    t("… Showing first 800 lines", DIFF_LIMIT_NOTICE)
}

fn untracked_diff(dir: &Path, path: &str) -> Result<String> {
    use std::io::Read;
    let full = dir.join(path);
    let mut file = std::fs::File::open(&full).with_context(|| {
        crate::tf!(
            "Failed to read untracked file {}",
            "无法读取未跟踪文件 {}",
            full.display()
        )
    })?;
    const MAX_BYTES: usize = 256 * 1024;
    let mut buf = Vec::new();
    file.by_ref()
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut buf)?;
    let truncated_bytes = buf.len() > MAX_BYTES;
    if truncated_bytes {
        buf.truncate(MAX_BYTES);
    }
    if buf.contains(&0) {
        return Ok(format!(
            "diff --git a/{path} b/{path}\nnew file mode 100644\nBinary file {path}\n"
        ));
    }
    let content = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = content.lines().take(801).collect();
    let truncated_lines = lines.len() > 800 || truncated_bytes;
    if lines.len() > 800 {
        lines.truncate(800);
    }
    let mut out = format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
        lines.len()
    );
    for line in lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if truncated_lines {
        out.push_str(diff_limit_notice());
        out.push('\n');
    }
    Ok(out)
}

pub fn toggle_stage(dir: &Path, file: &Change) -> Result<()> {
    ensure!(
        changes(dir)?.contains(file),
        "{}",
        t(
            "File status has changed, please select again",
            "文件状态已变化，请重新选择"
        )
    );
    if file.area == Area::Staged {
        unstage_files(dir, std::slice::from_ref(&file.path))
    } else {
        stage_files(dir, std::slice::from_ref(&file.path))
    }
}

pub fn stage_files(dir: &Path, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut cmd = git(dir)?;
    cmd.args(["add", "--"]);
    for path in paths {
        cmd.arg(path);
    }
    run(&mut cmd, None, &[0])?;
    Ok(())
}

pub fn unstage_files(dir: &Path, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    // A path reset uses the empty tree when HEAD is unborn.
    run(
        git(dir)?.args(["reset", "-q", "--"]).args(paths),
        None,
        &[0],
    )?;
    Ok(())
}

fn check_discard_parent(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir.join(".git")) {
        Ok(_) => anyhow::bail!(
            "{}",
            crate::tf!(
                "Cannot discard files inside a nested Git repository {}",
                "不能丢弃嵌套 Git 仓库中的文件 {}",
                dir.display()
            )
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).context(t(
                "Failed to check for nested Git repository",
                "无法检查嵌套 Git 仓库",
            ));
        }
    }
    // Git status can list files inside a bare repository individually.
    if dir.join("HEAD").try_exists()? {
        let git_dir = run(
            git(dir)?.args(["--git-dir=.", "rev-parse", "--resolve-git-dir", "."]),
            None,
            &[0, 128],
        )?;
        ensure!(
            git_dir.is_empty(),
            "{}",
            crate::tf!(
                "Cannot discard files inside a nested Git repository {}",
                "不能丢弃嵌套 Git 仓库中的文件 {}",
                dir.display()
            )
        );
    }
    Ok(())
}

fn plain_file(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    return metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0;
    #[cfg(unix)]
    !metadata.is_symlink()
}

fn discard_target(base: &Path, file: &Change) -> Result<PathBuf> {
    let path = &file.path;
    ensure!(
        !path.contains(['\\', ':', '\0'])
            && path
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..") && !part.eq_ignore_ascii_case(".git")),
        "{}",
        crate::tf!(
            "Cannot discard directory or invalid path {path}",
            "不能丢弃目录或无效路径 {path}"
        )
    );
    let mut target = base.to_path_buf();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        target.push(part);
        let metadata = match fs::symlink_metadata(&target) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound && file.area == Area::Working => {
                return Ok(base.join(path));
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    crate::tf!("Failed to inspect file {path}", "无法检查文件 {path}")
                });
            }
        };
        ensure!(
            plain_file(&metadata),
            "{}",
            crate::tf!(
                "Cannot discard a symlink/reparse point or a file accessed through one: {path}",
                "不能丢弃重解析链接或经由链接访问的文件 {path}"
            )
        );
        if parts.peek().is_some() {
            ensure!(
                metadata.is_dir(),
                "{}",
                crate::tf!(
                    "Parent path is not a directory: {path}",
                    "文件的上级路径不是目录 {path}"
                )
            );
            check_discard_parent(&target)?;
        } else {
            ensure!(
                metadata.is_file(),
                "{}",
                crate::tf!(
                    "Can only discard regular files: {path}",
                    "只能丢弃普通文件 {path}"
                )
            );
        }
    }
    Ok(target)
}

pub fn discard_files(dir: &Path, files: &[Change]) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let current = changes(dir)?;
    let root = root(dir)?;
    let base = root
        .canonicalize()
        .context(t("Workspace directory does not exist", "工作区目录不存在"))?;
    let mut working = Vec::new();
    let mut untracked = Vec::new();
    let mut seen = HashSet::new();
    for file in files {
        ensure!(
            file.area != Area::Staged,
            "{}",
            t(
                "Please unstage before discarding changes",
                "请先取消暂存再丢弃改动"
            )
        );
        ensure!(
            current.contains(file),
            "{}",
            crate::tf!(
                "File status has changed ({}), please select again",
                "文件状态已变化（{}），请重新选择",
                file.path
            )
        );
        discard_target(&base, file)?;
        if !seen.insert(&file.path) {
            continue;
        }
        if file.area == Area::Untracked {
            untracked.push(file);
        } else {
            working.push(&file.path);
        }
    }
    if !working.is_empty() {
        // Checkout can recreate a symlink or submodule even if its worktree path is missing.
        let entries = run(
            git(&root)?
                .args(["ls-files", "--stage", "-z", "--error-unmatch", "--"])
                .args(&working),
            None,
            &[0],
        )?;
        for entry in std::str::from_utf8(&entries)?.split_terminator('\0') {
            let (mode, path) = entry
                .split_once('\t')
                .context(t("Invalid staged index entry", "暂存区记录无效"))?;
            ensure!(
                (mode.starts_with("100644 ") || mode.starts_with("100755 "))
                    && mode.ends_with(" 0"),
                "{}",
                crate::tf!(
                    "Can only restore regular files from the index: {path}",
                    "只能还原暂存区的普通文件 {path}"
                )
            );
        }
        run(
            git(&root)?.args(["checkout", "--"]).args(working),
            None,
            &[0],
        )?;
    }
    for file in untracked {
        let target = discard_target(&base, file)?;
        fs::remove_file(target).with_context(|| {
            crate::tf!(
                "Failed to delete untracked file {}",
                "无法删除未跟踪文件 {}",
                file.path
            )
        })?;
    }
    Ok(())
}

pub fn stage_all(dir: &Path) -> Result<()> {
    run(git(dir)?.args(["add", "-A"]), None, &[0])?;
    Ok(())
}

pub fn unstage_all(dir: &Path) -> Result<()> {
    unstage_files(dir, &[".".into()])
}

pub fn discard(dir: &Path, file: &Change) -> Result<()> {
    discard_files(dir, std::slice::from_ref(file))
}

pub fn branches(dir: &Path) -> Result<Vec<String>> {
    let output = read(
        dir,
        [
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:short)",
            "refs/heads",
        ],
    )?;
    Ok(output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteBranch {
    /// Full remote-tracking name without `refs/remotes/`, e.g. `origin/fyjl-scene4.6`.
    pub full_name: String,
    /// Remote name, e.g. `origin`.
    pub remote: String,
    /// Local branch name without the remote prefix, e.g. `fyjl-scene4.6`.
    pub name: String,
}

fn remote_names(dir: &Path) -> Vec<String> {
    let mut remotes: Vec<String> = read(dir, ["remote"])
        .ok()
        .map(|out| {
            out.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    remotes.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    remotes
}

fn parse_remote_branch(raw: &str, remotes: &[String]) -> Option<RemoteBranch> {
    let trimmed = raw.trim();
    let full = trimmed.strip_prefix("refs/remotes/").unwrap_or(trimmed);
    if full.is_empty() {
        return None;
    }
    let (remote, name) = remotes
        .iter()
        .find_map(|r| {
            full.strip_prefix(r.as_str())
                .and_then(|rest| rest.strip_prefix('/'))
                .map(|branch| (r.as_str(), branch))
        })
        .or_else(|| full.split_once('/'))?;
    if remote.is_empty() || name.is_empty() || name == "HEAD" || name.starts_with('-') {
        return None;
    }
    Some(RemoteBranch {
        full_name: full.to_owned(),
        remote: remote.to_owned(),
        name: name.to_owned(),
    })
}

fn parse_remote_branches_output(output: &str, remotes: &[String]) -> Vec<RemoteBranch> {
    let mut seen = HashSet::new();
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                return None;
            }
            let (refname, symref) = line.split_once('\x1f').unwrap_or((line, ""));
            if !symref.trim().is_empty() {
                return None;
            }
            let parsed = parse_remote_branch(refname, remotes)?;
            seen.insert(parsed.full_name.clone()).then_some(parsed)
        })
        .collect()
}

pub fn remote_branches(dir: &Path) -> Result<Vec<RemoteBranch>> {
    let output = read(
        dir,
        [
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)\x1f%(symref)",
            "refs/remotes",
        ],
    )?;
    let remotes = remote_names(dir);
    Ok(parse_remote_branches_output(&output, &remotes))
}

fn format_checkout_error(target: &str, err: anyhow::Error) -> anyhow::Error {
    let detail = format!("{err:#}");
    let lower = detail.to_ascii_lowercase();
    if lower.contains("would be overwritten by checkout")
        || lower.contains("would be overwritten by merge")
        || lower.contains("overwritten by switching")
        || lower.contains("untracked working tree files would be overwritten")
        || lower.contains("local changes to the following files")
    {
        anyhow::anyhow!(
            "{}",
            crate::tf!(
                "Cannot switch to branch {target}: uncommitted local changes or conflicting files exist, so current changes were preserved. Please commit, stash, or resolve them before switching.\n{detail}",
                "无法切换到分支 {target}：本地存在未提交变更或冲突文件，已保留当前改动。请先提交、暂存或处理变更后再切换。\n{detail}"
            )
        )
    } else {
        err.context(crate::tf!(
            "Failed to switch to branch {target}",
            "切换到分支 {target} 失败"
        ))
    }
}

pub fn checkout_branch(dir: &Path, branch: &str, create: bool) -> Result<()> {
    let branch = branch.trim();
    ensure!(
        !branch.is_empty(),
        "{}",
        t("Please enter a branch name", "请输入分支名称")
    );
    let mut cmd = git(dir)?;
    if create {
        cmd.args(["checkout", "-b", branch]);
    } else {
        cmd.args(["checkout", branch]);
    }
    run(&mut cmd, None, &[0]).map_err(|err| format_checkout_error(branch, err))?;
    Ok(())
}

pub fn checkout_remote_branch(dir: &Path, remote_branch: &str) -> Result<String> {
    let remote_branch = remote_branch.trim();
    ensure!(
        !remote_branch.is_empty(),
        "{}",
        t("Please select a remote branch", "请选择远程分支")
    );
    let remotes = remote_names(dir);
    let parsed = parse_remote_branch(remote_branch, &remotes).with_context(|| {
        crate::tf!(
            "Invalid remote branch name: {remote_branch}",
            "无效的远程分支名称：{remote_branch}"
        )
    })?;
    let full_ref = format!("refs/remotes/{}", parsed.full_name);
    let exists = read(dir, ["show-ref", "--verify", "--quiet", &full_ref]).is_ok();
    ensure!(
        exists,
        "{}",
        crate::tf!(
            "Remote branch {} does not exist; please fetch from remote first",
            "远程分支 {} 不存在，请先刷新远端信息",
            parsed.full_name
        )
    );

    let local_ref = format!("refs/heads/{}", parsed.name);
    if read(dir, ["show-ref", "--verify", "--quiet", &local_ref]).is_ok() {
        let upstream = read(dir, ["for-each-ref", "--format=%(upstream)", &local_ref])
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if upstream.as_deref() == Some(full_ref.as_str()) {
            let mut cmd = git(dir)?;
            cmd.args(["switch", &parsed.name]);
            run(&mut cmd, None, &[0])
                .map_err(|err| format_checkout_error(&parsed.full_name, err))?;
            return Ok(parsed.name);
        }
        anyhow::bail!(
            "{}",
            crate::tf!(
                "A local branch named {} already exists; please switch to it or resolve the name conflict before checking out {}",
                "本地已存在同名分支 {}，请先切换该本地分支或处理重名后再检出 {}",
                parsed.name,
                parsed.full_name
            )
        );
    }

    let mut cmd = git(dir)?;
    cmd.args(["switch", "-c", &parsed.name, "--track", &full_ref]);
    run(&mut cmd, None, &[0]).map_err(|err| format_checkout_error(&parsed.full_name, err))?;
    Ok(parsed.name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedBranchInfo {
    /// Current branch checked out in the workspace.
    pub branch: String,
    /// Detected main/default branch name (e.g. `main` or `master`).
    pub base_branch: String,
    /// True when the workspace working tree has no staged, modified, or untracked files.
    pub clean: bool,
}

fn ref_exists(dir: &Path, full_ref: &str) -> bool {
    read(dir, ["show-ref", "--verify", "--quiet", full_ref]).is_ok()
}

fn branch_or_origin_exists(dir: &Path, name: &str) -> bool {
    ref_exists(dir, &format!("refs/heads/{name}"))
        || ref_exists(dir, &format!("refs/remotes/origin/{name}"))
}

pub fn main_branch(dir: &Path) -> Option<String> {
    if let Ok(symref) = read(dir, ["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"])
        && let Some(name) = symref.trim().strip_prefix("refs/remotes/origin/")
        && !name.is_empty()
        && name != "HEAD"
        && branch_or_origin_exists(dir, name)
    {
        return Some(name.to_owned());
    }

    let mut candidates: Vec<String> = vec!["main".into(), "master".into()];
    if let Ok(default_branch) = read(dir, ["config", "--get", "init.defaultBranch"]) {
        let name = default_branch.trim();
        if !name.is_empty() && !candidates.iter().any(|c| c == name) {
            candidates.push(name.to_owned());
        }
    }

    candidates
        .into_iter()
        .find(|name| branch_or_origin_exists(dir, name))
}

fn is_ancestor(dir: &Path, ancestor: &str, descendant: &str) -> bool {
    git(dir)
        .and_then(|mut cmd| {
            cmd.args(["merge-base", "--is-ancestor", ancestor, descendant]);
            run(&mut cmd, None, &[0])
        })
        .is_ok()
}

fn is_on_first_parent_chain(dir: &Path, ancestor: &str, descendant: &str) -> bool {
    if ancestor == descendant {
        return true;
    }
    let range = format!("{ancestor}..{descendant}");
    let Ok(out) = read(dir, ["rev-list", "--first-parent", "--parents", &range]) else {
        return true;
    };
    let Some(last_line) = out.lines().rev().find(|line| !line.trim().is_empty()) else {
        return true;
    };
    last_line.split_whitespace().nth(1) == Some(ancestor)
}

fn branch_created_commit(dir: &Path, branch: &str, head_oid: &str) -> bool {
    let ref_name = format!("refs/heads/{branch}");
    let Ok(out) = read(dir, ["reflog", "show", "--format=%H %gs", &ref_name]) else {
        return false;
    };
    // 仅从主分支快进同步也会改变分支指针，不能据此认定工作区已合入主线。
    out.lines().any(|line| {
        let Some((oid, action)) = line.split_once(' ') else {
            return false;
        };
        oid == head_oid
            && (action.starts_with("commit:")
                || action.starts_with("commit (")
                || action.starts_with("cherry-pick:")
                || action.starts_with("rebase (finish):"))
    })
}

fn is_cherry_merged(dir: &Path, base_oid: &str, head_oid: &str) -> bool {
    let Ok(out) = read(dir, ["cherry", base_oid, head_oid]) else {
        return false;
    };
    let mut has_equivalent = false;
    for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.starts_with('+') {
            return false;
        }
        if line.starts_with('-') {
            has_equivalent = true;
        }
    }
    has_equivalent
}

fn is_squash_merged(dir: &Path, base_oid: &str, head_oid: &str) -> bool {
    let Ok(mb) = read(dir, ["merge-base", base_oid, head_oid]) else {
        return false;
    };
    let mb = mb.trim();
    if mb.is_empty() || mb == head_oid {
        return false;
    }
    let Ok(changed_bytes) = git(dir).and_then(|mut cmd| {
        cmd.args(["diff", "--name-only", "-z", mb, head_oid]);
        run(&mut cmd, None, &[0])
    }) else {
        return false;
    };
    let changed_paths: Vec<&str> = changed_bytes
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .filter_map(|slice| std::str::from_utf8(slice).ok())
        .collect();
    if changed_paths.is_empty() {
        return false;
    }
    for chunk in changed_paths.chunks(64) {
        let same = git(dir)
            .and_then(|mut cmd| {
                cmd.args(["diff", "--quiet", base_oid, head_oid, "--"])
                    .args(chunk);
                run(&mut cmd, None, &[0])
            })
            .is_ok();
        if !same {
            return false;
        }
    }
    true
}

fn is_branch_merged_into_base(dir: &Path, branch: &str, head_oid: &str, base_oid: &str) -> bool {
    if is_ancestor(dir, head_oid, base_oid) {
        if head_oid != base_oid && !is_on_first_parent_chain(dir, head_oid, base_oid) {
            return true;
        }
        return branch_created_commit(dir, branch, head_oid);
    }
    is_cherry_merged(dir, base_oid, head_oid) || is_squash_merged(dir, base_oid, head_oid)
}

pub fn merged_branch_info(dir: &Path) -> Option<MergedBranchInfo> {
    let current = read(dir, ["branch", "--show-current"]).ok()?;
    let current = current.trim();
    if current.is_empty() {
        return None;
    }
    let base_branch = main_branch(dir)?;
    if current == base_branch {
        return None;
    }
    let head_oid = read(dir, ["rev-parse", "--verify", "--quiet", "HEAD"]).ok()?;
    let head_oid = head_oid.trim();
    if head_oid.is_empty() {
        return None;
    }
    let base_branch = [
        (format!("refs/heads/{base_branch}"), base_branch.clone()),
        (
            format!("refs/remotes/origin/{base_branch}"),
            format!("origin/{base_branch}"),
        ),
    ]
    .into_iter()
    .find_map(|(reference, name)| {
        let oid = read(dir, ["rev-parse", "--verify", "--quiet", &reference]).ok()?;
        is_branch_merged_into_base(dir, current, head_oid, oid.trim()).then_some(name)
    })?;
    let clean = changes(dir).is_ok_and(|list| list.is_empty());
    Some(MergedBranchInfo {
        branch: current.to_owned(),
        base_branch,
        clean,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncStatus {
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
}

pub fn sync_status(dir: &Path) -> SyncStatus {
    let upstream = read(
        dir,
        [
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    )
    .ok()
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty());

    if let Some(upstream) = upstream {
        let (ahead, behind) = read(
            dir,
            ["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
        )
        .ok()
        .map(|out| parse_ahead_behind(&out))
        .unwrap_or((0, 0));
        return SyncStatus {
            upstream: Some(upstream),
            ahead,
            behind,
        };
    }

    // Branch has no configured upstream yet: if any remote exists, count local
    // commits not yet reachable from any remote-tracking ref.
    let has_remote = read(dir, ["remote"]).is_ok_and(|out| !out.trim().is_empty());
    if !has_remote {
        return SyncStatus::default();
    }
    let ahead = read(dir, ["rev-list", "--count", "HEAD", "--not", "--remotes"])
        .ok()
        .and_then(|out| out.trim().parse().ok())
        .unwrap_or(0);
    SyncStatus {
        upstream: None,
        ahead,
        behind: 0,
    }
}

fn head_is_unpushed_with_sync(dir: &Path, sync: &SyncStatus) -> bool {
    if sync.upstream.is_some() {
        return sync.ahead > 0;
    }
    if sync.ahead > 0 {
        return true;
    }
    let has_remote = read(dir, ["remote"]).is_ok_and(|out| !out.trim().is_empty());
    !has_remote
}

fn has_commit(dir: &Path, rev: &str) -> bool {
    git(dir)
        .and_then(|mut cmd| {
            cmd.args(["rev-parse", "--verify", "--quiet", rev]);
            run(&mut cmd, None, &[0, 1])
        })
        .ok()
        .is_some_and(|out| !text(out).is_empty())
}

fn can_reset_head(dir: &Path) -> bool {
    if !has_commit(dir, "HEAD") {
        return false;
    }
    if has_commit(dir, "HEAD~1") {
        return true;
    }
    git(dir)
        .and_then(|mut cmd| {
            cmd.args(["symbolic-ref", "--quiet", "HEAD"]);
            run(&mut cmd, None, &[0, 1])
        })
        .ok()
        .is_some_and(|out| !text(out).is_empty())
}

pub fn can_undo_commit_with_sync(dir: &Path, sync: &SyncStatus) -> bool {
    head_is_unpushed_with_sync(dir, sync) && can_reset_head(dir)
}

#[cfg(test)]
pub fn can_undo_commit(dir: &Path) -> bool {
    let sync = sync_status(dir);
    can_undo_commit_with_sync(dir, &sync)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoneCommit {
    pub summary: String,
    pub message: String,
}

pub fn undo_last_commit(dir: &Path) -> Result<UndoneCommit> {
    let head_oid = text(run(
        git(dir)?.args(["rev-parse", "--verify", "--quiet", "HEAD"]),
        None,
        &[0, 1],
    )?);
    ensure!(
        !head_oid.is_empty(),
        "{}",
        t(
            "Current branch has no commits to undo",
            "当前分支还没有可撤销的提交"
        )
    );
    let sync = sync_status(dir);
    ensure!(
        head_is_unpushed_with_sync(dir, &sync),
        "{}",
        t(
            "Latest commit has already been pushed to remote and cannot be undone",
            "最新提交已推送到远端，无法撤销"
        )
    );
    let commit_summary = summary(dir, "HEAD")?;
    let message = read(
        dir,
        [
            "show",
            "-s",
            "--no-show-signature",
            "--format=%B",
            "HEAD",
            "--",
        ],
    )?;
    if has_commit(dir, "HEAD~1") {
        run(git(dir)?.args(["reset", "--soft", "HEAD~1"]), None, &[0])?;
    } else {
        let symbolic = text(run(
            git(dir)?.args(["symbolic-ref", "--quiet", "HEAD"]),
            None,
            &[0, 1],
        )?);
        ensure!(
            !symbolic.is_empty(),
            "{}",
            t(
                "Cannot undo root commit in detached HEAD state",
                "分离头指针的根提交无法撤销"
            )
        );
        run(
            git(dir)?.args(["update-ref", "-d", "HEAD", &head_oid]),
            None,
            &[0],
        )?;
    }
    Ok(UndoneCommit {
        summary: commit_summary,
        message,
    })
}

fn parse_ahead_behind(output: &str) -> (usize, usize) {
    let mut parts = output.split_whitespace();
    let ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (ahead, behind)
}

pub fn fetch(dir: &Path) -> Result<String> {
    let mut cmd = git(dir)?;
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.args(["fetch", "--prune"]);
    let output = text(run(&mut cmd, None, &[0])?);
    Ok(output
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_owned())
        .unwrap_or_else(|| t("Remote info updated", "远端信息已更新").into()))
}

pub fn pull(dir: &Path) -> Result<String> {
    let output = text(run(git(dir)?.args(["pull", "--ff-only"]), None, &[0])?);
    Ok(output
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_owned())
        .unwrap_or_else(|| t("Pull complete", "拉取完成").into()))
}

pub fn push(dir: &Path) -> Result<String> {
    let output = text(run(git(dir)?.args(["push"]), None, &[0])?);
    Ok(output
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_owned())
        .unwrap_or_else(|| t("Push complete", "推送完成").into()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitSummary {
    pub hash: String,
    pub time: String,
    pub subject: String,
}

pub fn recent_commits(dir: &Path, limit: usize) -> Result<Vec<CommitSummary>> {
    let count = format!("-{limit}");
    let output = read(
        dir,
        [
            "log",
            &count,
            "--ignore-missing",
            "--no-show-signature",
            "--format=%h\x1f%ar\x1f%s",
        ],
    )?;
    Ok(output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\x1f');
            let hash = parts.next()?.trim().to_owned();
            let time = parts.next()?.trim().to_owned();
            let subject = parts.next()?.trim().to_owned();
            (!hash.is_empty()).then_some(CommitSummary {
                hash,
                time,
                subject,
            })
        })
        .collect())
}

#[derive(Clone, Debug)]
pub struct CommitContext {
    pub scope_label: &'static str,
    pub branch: String,
    pub status: String,
    pub diff: String,
    pub recent_subjects: Vec<String>,
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str(t(
        "\n… (diff too long, truncated)",
        "\n…（差异过长，已截断）",
    ));
    out
}

pub fn commit_context(dir: &Path) -> Result<CommitContext> {
    const MAX_DIFF_CHARS: usize = 16_000;
    let all = changes(dir)?;
    ensure!(
        !all.is_empty(),
        "{}",
        t(
            "No changes in the current workspace to generate a commit message",
            "当前工作区没有可生成提交说明的变更"
        )
    );
    let has_staged = all.iter().any(|c| c.area == Area::Staged);
    let branch = branch(dir).unwrap_or_default();
    let recent_subjects = recent_commits(dir, 5)
        .unwrap_or_default()
        .into_iter()
        .map(|c| c.subject)
        .collect();
    let (scope_label, status, raw_diff) = if has_staged {
        let stat = read(dir, ["diff", "--cached", "--no-color", "--stat"]).unwrap_or_default();
        let diff = text(run(
            git(dir)?.args(["diff", "--cached", "--no-color", "--unified=3"]),
            None,
            &[0],
        )?);
        (t("Staged changes", "已暂存变更"), stat, diff)
    } else {
        let stat = read(dir, ["status", "--short"]).unwrap_or_default();
        let mut diff = text(run(
            git(dir)?.args(["diff", "--no-color", "--unified=3"]),
            None,
            &[0],
        )?);
        for file in all.iter().filter(|c| c.area == Area::Untracked).take(5) {
            if let Ok(extra) = untracked_diff(dir, &file.path) {
                if !diff.is_empty() {
                    diff.push('\n');
                }
                diff.push_str(&extra);
            }
        }
        (t("Working tree changes", "工作区变更"), stat, diff)
    };
    Ok(CommitContext {
        scope_label,
        branch,
        status: truncate_chars(status.trim(), 2_000),
        diff: truncate_chars(raw_diff.trim(), MAX_DIFF_CHARS),
        recent_subjects,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    pub dir: PathBuf,
    pub branch: String,
    pub head: String,
    pub tree: String,
    pub files: Vec<String>,
}
pub fn review(dir: &Path) -> Result<Review> {
    let branch = read(dir, ["symbolic-ref", "HEAD"])?;
    let mut head = text(run(
        git(dir)?.args(["rev-parse", "--verify", "--quiet", "HEAD"]),
        None,
        &[0, 1],
    )?);
    let tree = read(dir, ["write-tree"])?;
    let mut cmd = git(dir)?;
    if head.is_empty() {
        // Reference transactions use the repository's null object ID for an unborn branch.
        head = "0".repeat(tree.len());
        cmd.args(["ls-tree", "--full-tree", "-r", "--name-only", "-z", &tree]);
    } else {
        cmd.args([
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &head,
            &tree,
            "--",
        ]);
    }
    let paths = run(&mut cmd, None, &[0])?;
    let files: Vec<_> = std::str::from_utf8(&paths)?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect();
    ensure!(
        !files.is_empty(),
        "{}",
        t(
            "No staged changes; please stage files first",
            "没有已暂存的改动，请先暂存文件"
        )
    );
    Ok(Review {
        dir: dir.into(),
        branch,
        head,
        tree,
        files,
    })
}

pub fn summary(dir: &Path, revision: &str) -> Result<String> {
    read(
        dir,
        [
            "show",
            "-s",
            "--no-show-signature",
            "--format=%h  %s",
            revision,
            "--",
        ],
    )
}

pub fn head_summary(dir: &Path) -> Result<String> {
    // A newly initialized worktree has a branch name but no HEAD commit yet.
    read(
        dir,
        [
            "log",
            "--no-walk",
            "--ignore-missing",
            "--no-show-signature",
            "--format=%h  %s",
            "HEAD",
            "--",
        ],
    )
}

pub fn commit(reviewed: &Review, message: &str) -> Result<String> {
    ensure!(
        !message.trim().is_empty(),
        "{}",
        t("Please enter a commit message", "请输入提交说明")
    );
    let dir = &reviewed.dir;
    ensure!(
        review(dir)? == *reviewed,
        "{}",
        t(
            "Staged changes or branch have changed, please review again",
            "暂存区或分支已变化，请重新核对"
        )
    );
    // Git invokes the guard with the candidate commit while holding its ref locks.
    // It composes with both repository hooks and hooks from Git configuration.
    let receipt = tempfile::NamedTempFile::new()?;
    let mut cmd = git(dir)?;
    let guard = format!(
        "hook.yi-code-review.command={}",
        include_str!("verify-commit.sh").trim_end()
    );
    let config = [
        "-c",
        guard.as_str(),
        "-c",
        "hook.yi-code-review.event=reference-transaction",
    ];
    cmd.args(config);
    let mut check = git(dir)?;
    check.args(config);
    let hooks = text(
        run(
            check.args(["hook", "list", "reference-transaction"]),
            None,
            &[0],
        )
        .context(t(
            "Commit verification requires Git 2.55 or newer with config-based hooks",
            "提交核对需要支持配置式 hook 的 Git 2.55 或更新版",
        ))?,
    );
    ensure!(
        hooks.lines().any(|line| line == "yi-code-review"),
        "{}",
        t(
            "Git has disabled the commit verification hook; please check reference-transaction configuration",
            "Git 已禁用提交核对 hook，请检查 reference-transaction 配置"
        )
    );
    cmd.env("YI_REVIEW_BRANCH", &reviewed.branch)
        .env("YI_REVIEW_HEAD", &reviewed.head)
        .env("YI_REVIEW_TREE", &reviewed.tree)
        .env("YI_REVIEW_RECEIPT", receipt.path());
    run(
        cmd.args(["commit", "-F", "-"]),
        Some(message.trim().as_bytes()),
        &[0],
    )?;
    let oid = std::fs::read_to_string(receipt.path())?;
    summary(dir, oid.trim())
}

pub fn check_worktree(path: &Path) -> Result<()> {
    let real = root(path)?;
    ensure!(
        real.canonicalize()?
            == path.canonicalize().with_context(|| crate::tf!(
                "Worktree not found: {}",
                "找不到工作树 {}",
                path.display()
            ))?,
        "{}",
        t("Worktree directory has moved", "工作树目录已移动")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_key_normalizes_remote_identity_and_ignores_credentials() {
        let key = remote_project_key("https://github.com/acme/demo").unwrap();
        assert_eq!(key.len(), 68);
        assert!(key[4..].bytes().all(|byte| byte.is_ascii_hexdigit()));
        for origin in [
            "https://fake-user:fake-token@GITHUB.COM.:443/Acme/Demo.git/?token=fake#fragment",
            "ssh://other-user@github.com:22/acme/demo.git",
            "git@GitHub.COM:acme/demo.git",
            "github.com:acme/demo.git?token=fake#fragment",
        ] {
            assert_eq!(remote_project_key(origin).as_deref(), Some(key.as_str()));
        }
        for origin in [
            "https://code.example.invalid/acme/demo.git",
            "https://github.com:8443/acme/demo.git",
            "https://github.com/other/demo.git",
        ] {
            assert!(remote_project_key(origin).is_some_and(|other| other != key));
        }
        assert_ne!(
            remote_project_key("https://code.example.invalid/acme/Demo.git"),
            remote_project_key("https://code.example.invalid/acme/demo.git")
        );
        for origin in [
            "",
            "../demo.git",
            "C:/code/demo.git",
            "file://server.example.invalid/repo.git",
            "ext::git-upload-pack /demo.git",
            "ssh://localhost/acme/demo.git",
            "https://github.com/?token=fake",
        ] {
            assert_eq!(remote_project_key(origin), None);
        }
    }

    #[test]
    fn catalog_uses_origin_for_project_and_workspace_keys() -> Result<()> {
        use crate::{
            session_commands,
            store::{Checkout, Store},
        };

        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path().join("data"))?;
        let mut project_keys = Vec::new();
        for (checkout, origin) in [
            (
                "first/demo",
                Some("https://code.example.invalid/team/demo.git"),
            ),
            ("other/checkout", Some("git@code.example.invalid:team/demo")),
            (
                "third/demo",
                Some("https://code.example.invalid/other/demo"),
            ),
            ("fourth/demo", None),
        ] {
            let dir = root.path().join(checkout);
            fs::create_dir_all(&dir)?;
            read(&dir, ["init", "-q"])?;
            if let Some(origin) = origin {
                read(&dir, ["config", "--local", "remote.origin.url", origin])?;
            }
            store.add_with_name(&dir, None)?;
            let project = store.library.selected.unwrap();
            store.create_workspace(project, "测试".into(), Checkout::Project)?;
            project_keys.push(
                session_commands::project_value(&store.library.projects[project])["project_key"]
                    .clone(),
            );
        }
        assert!(project_keys[0].is_string());
        assert_eq!(project_keys[0], project_keys[1]);
        assert_ne!(project_keys[0], project_keys[2]);
        assert!(project_keys[3].is_null());
        let value = session_commands::catalog(&store.library, false);
        let workspaces = value["workspaces"].as_array().unwrap();
        assert_eq!(workspaces.len(), 5);
        assert!(workspaces[0].get("project_key").unwrap().is_null());
        for (workspace, key) in workspaces[1..].iter().zip(project_keys) {
            assert_eq!(workspace.get("project_key"), Some(&key));
        }
        Ok(())
    }

    fn init_repo(dir: &Path, format: &str) -> Result<()> {
        read(dir, ["init", "-q", "-b", "main", format])?;
        for (key, value) in [
            ("user.name", "Audit Test"),
            ("user.email", "audit@example.invalid"),
            ("core.autocrlf", "false"),
            ("core.hooksPath", ".git/hooks"),
            ("commit.gpgsign", "false"),
        ] {
            read(dir, ["config", "--local", key, value])?;
        }
        fs::create_dir_all(dir.join(".git/hooks"))?;
        Ok(())
    }

    fn changed(dir: &Path, path: &str, area: Area) -> Result<Change> {
        changes(dir)?
            .into_iter()
            .find(|file| file.path == path && file.area == area)
            .with_context(|| format!("缺少 {area:?} {path}"))
    }

    #[test]
    fn discard_preflights_the_batch_before_restoring_or_deleting_files() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let dir = repo.path();
        init_repo(dir, "--object-format=sha1")?;
        fs::create_dir(dir.join("removed"))?;
        fs::write(dir.join("removed/deleted.txt"), "restore missing parent")?;
        fs::write(dir.join("working.txt"), "staged version")?;
        fs::write(dir.join("replaced.txt"), "staged file")?;
        stage_all(dir)?;
        fs::remove_file(dir.join("removed/deleted.txt"))?;
        fs::remove_dir(dir.join("removed"))?;
        fs::write(dir.join("working.txt"), "working version")?;
        fs::create_dir(dir.join("ordinary"))?;
        fs::write(dir.join("ordinary/new[1].txt"), "untracked")?;
        fs::remove_file(dir.join("replaced.txt"))?;
        fs::create_dir(dir.join("replaced.txt"))?;
        fs::write(dir.join("replaced.txt/keep.txt"), "keep directory contents")?;
        fs::create_dir(dir.join("nested"))?;
        read(&dir.join("nested"), ["init", "-q"])?;
        fs::write(dir.join("nested/data.txt"), "nested repository")?;
        read(dir, ["init", "-q", "--bare", "bare"])?;

        let working = changed(dir, "working.txt", Area::Working)?;
        let untracked = changed(dir, "ordinary/new[1].txt", Area::Untracked)?;
        for unsafe_file in [
            changed(dir, "nested/", Area::Untracked)?,
            changed(dir, "bare/HEAD", Area::Untracked)?,
            changed(dir, "replaced.txt", Area::Working)?,
        ] {
            assert!(discard(dir, &unsafe_file).is_err(), "{}", unsafe_file.path);
            assert!(
                discard_files(dir, &[untracked.clone(), working.clone(), unsafe_file]).is_err()
            );
            assert_eq!(
                fs::read_to_string(dir.join(&working.path))?,
                "working version"
            );
            assert_eq!(fs::read_to_string(dir.join(&untracked.path))?, "untracked");
        }
        assert_eq!(
            fs::read_to_string(dir.join("nested/data.txt"))?,
            "nested repository"
        );
        assert!(dir.join("bare/HEAD").is_file());
        assert!(dir.join("replaced.txt/keep.txt").is_file());

        let deleted = changed(dir, "removed/deleted.txt", Area::Working)?;
        discard_files(dir, &[working, untracked, deleted])?;
        assert_eq!(
            fs::read_to_string(dir.join("working.txt"))?,
            "staged version"
        );
        assert_eq!(
            fs::read_to_string(dir.join("removed/deleted.txt"))?,
            "restore missing parent"
        );
        assert!(!dir.join("ordinary/new[1].txt").exists());
        Ok(())
    }

    #[test]
    fn discard_rejects_a_junction_parent_and_an_index_symlink() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("repo");
        let outside = temp.path().join("outside");
        fs::create_dir_all(dir.join("linked"))?;
        fs::create_dir(&outside)?;
        init_repo(&dir, "--object-format=sha1")?;
        // 长度不同，即使写入时间相同，Git 也能识别联接目标的内容变化。
        fs::write(dir.join("linked/data.txt"), "original index contents")?;
        fs::write(outside.join("data.txt"), "outside target")?;
        stage_all(&dir)?;
        fs::remove_file(dir.join("linked/data.txt"))?;
        fs::remove_dir(dir.join("linked"))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, dir.join("linked"))?;
        #[cfg(windows)]
        run(
            command(&executable("powershell.exe")?)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "New-Item -ItemType Junction -Path $env:YI_TEST_LINK -Target $env:YI_TEST_TARGET -ErrorAction Stop | Out-Null",
                ])
                .env("YI_TEST_LINK", dir.join("linked"))
                .env("YI_TEST_TARGET", &outside),
            None,
            &[0],
        )?;
        let linked = changed(&dir, "linked/data.txt", Area::Working)?;
        let error = discard(&dir, &linked).unwrap_err();
        assert!(
            error.to_string().contains("symlink/reparse point"),
            "{error}"
        );
        assert_eq!(
            fs::read_to_string(outside.join("data.txt"))?,
            "outside target"
        );

        let oid = text(run(
            git(&dir)?.args(["hash-object", "-w", "--stdin"]),
            Some(b"linked/data.txt"),
            &[0],
        )?);
        read(
            &dir,
            [
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{oid},missing-link"),
            ],
        )?;
        let linked = changed(&dir, "missing-link", Area::Working)?;
        let error = discard(&dir, &linked).unwrap_err();
        assert!(
            error.to_string().contains("regular files from the index"),
            "{error}"
        );
        assert!(!dir.join("missing-link").exists());
        Ok(())
    }

    #[test]
    fn unborn_head_supports_unstaging_review_and_a_guarded_first_commit() -> Result<()> {
        for (format, oid_len) in [("--object-format=sha1", 40), ("--object-format=sha256", 64)] {
            let repo = tempfile::tempdir()?;
            let dir = repo.path();
            init_repo(dir, format)?;
            let a = "说明 [1].txt".to_string();
            let b = "pending.txt".to_string();
            fs::write(dir.join(&a), "initial A")?;
            fs::write(dir.join(&b), "initial B")?;
            stage_all(dir)?;

            fs::write(dir.join(&a), "edited A")?;
            toggle_stage(dir, &changed(dir, &a, Area::Staged)?)?;
            changed(dir, &a, Area::Untracked)?;
            changed(dir, &b, Area::Staged)?;
            stage_files(dir, std::slice::from_ref(&a))?;
            fs::write(dir.join(&b), "edited B")?;
            unstage_files(dir, &[a.clone(), b.clone()])?;
            assert_eq!(fs::read_to_string(dir.join(&a))?, "edited A");
            assert_eq!(fs::read_to_string(dir.join(&b))?, "edited B");
            assert!(
                changes(dir)?
                    .iter()
                    .all(|file| file.area == Area::Untracked)
            );
            stage_all(dir)?;
            unstage_all(dir)?;
            assert!(
                review(dir)
                    .unwrap_err()
                    .to_string()
                    .contains("No staged changes")
            );

            stage_files(dir, std::slice::from_ref(&a))?;
            let reviewed = review(dir)?;
            assert_eq!(reviewed.head, "0".repeat(oid_len));
            assert_eq!(reviewed.files.as_slice(), std::slice::from_ref(&a));
            stage_files(dir, std::slice::from_ref(&b))?;
            assert!(commit(&reviewed, "test: 过期的首次核对").is_err());
            unstage_files(dir, std::slice::from_ref(&b))?;

            let hook = dir.join(".git/hooks/pre-commit");
            fs::write(&hook, "#!/bin/sh\ngit add -- pending.txt\n")?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
            }
            let error = commit(&reviewed, "test: 拒绝提交期间的暂存变化").unwrap_err();
            assert!(error.to_string().contains("重新核对"), "{error}");
            assert!(read(dir, ["show-ref", "--verify", "refs/heads/main"]).is_err());
            unstage_files(dir, std::slice::from_ref(&b))?;

            fs::write(&hook, "#!/bin/sh\ngit symbolic-ref HEAD refs/heads/other\n")?;
            let error = commit(&reviewed, "test: 拒绝提交期间的分支变化").unwrap_err();
            assert!(error.to_string().contains("重新核对"), "{error}");
            assert!(read(dir, ["for-each-ref", "refs/heads/"])?.is_empty());
            read(dir, ["symbolic-ref", "HEAD", "refs/heads/main"])?;
            fs::remove_file(hook)?;

            let result = commit(&reviewed, "test: 首次提交")?;
            assert!(result.contains("test: 首次提交"), "{result}");
            let parents = read(dir, ["rev-list", "--parents", "-n", "1", "HEAD"])?;
            assert_eq!(parents, read(dir, ["rev-parse", "HEAD"])?);
            assert_eq!(read(dir, ["rev-parse", "HEAD^{tree}"])?, reviewed.tree);
            changed(dir, &b, Area::Untracked)?;
        }
        Ok(())
    }

    #[test]
    fn parse_remote_branches_filters_symrefs_head_and_splits_remotes() {
        let remotes = vec!["origin/mirror".to_owned(), "origin".to_owned()];
        let output = concat!(
            "refs/remotes/origin/HEAD\x1frefs/remotes/origin/main\n",
            "refs/remotes/origin/HEAD\x1f\n",
            "refs/remotes/origin/fyjl-scene4.6\x1f\n",
            "refs/remotes/origin/feature/deep/topic\x1f\n",
            "refs/remotes/origin/mirror/release-1\x1f\n",
            "refs/remotes/origin/fyjl-scene4.6\x1f\n",
            "refs/remotes/origin\x1f\n",
        );
        let parsed = parse_remote_branches_output(output, &remotes);
        assert_eq!(
            parsed,
            vec![
                RemoteBranch {
                    full_name: "origin/fyjl-scene4.6".into(),
                    remote: "origin".into(),
                    name: "fyjl-scene4.6".into(),
                },
                RemoteBranch {
                    full_name: "origin/feature/deep/topic".into(),
                    remote: "origin".into(),
                    name: "feature/deep/topic".into(),
                },
                RemoteBranch {
                    full_name: "origin/mirror/release-1".into(),
                    remote: "origin/mirror".into(),
                    name: "release-1".into(),
                },
            ]
        );
    }

    #[test]
    fn remote_branches_and_checkout_remote_branch_tracks_and_preserves_conflicts() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bare = temp.path().join("remote.git");
        let local = temp.path().join("local");
        let peer = temp.path().join("peer");
        fs::create_dir(&bare)?;
        fs::create_dir(&local)?;

        run(
            git(&bare)?.args(["init", "--bare", "-b", "main"]),
            None,
            &[0],
        )?;
        init_repo(&local, "--object-format=sha1")?;
        fs::write(local.join("shared.txt"), "base\n")?;
        run(git(&local)?.args(["add", "."]), None, &[0])?;
        run(git(&local)?.args(["commit", "-m", "initial"]), None, &[0])?;

        let bare_str = bare.to_str().unwrap();
        run(
            git(&local)?.args(["remote", "add", "origin", bare_str]),
            None,
            &[0],
        )?;
        run(
            git(&local)?.args(["push", "-u", "origin", "main"]),
            None,
            &[0],
        )?;

        // Peer creates and pushes two remote branches: one flat, one nested.
        run(
            git(temp.path())?.args(["clone", bare_str, peer.to_str().unwrap()]),
            None,
            &[0],
        )?;
        run(
            git(&peer)?.args(["config", "user.name", "Peer"]),
            None,
            &[0],
        )?;
        run(
            git(&peer)?.args(["config", "user.email", "peer@example.invalid"]),
            None,
            &[0],
        )?;
        run(
            git(&peer)?.args(["checkout", "-b", "fyjl-scene4.6"]),
            None,
            &[0],
        )?;
        fs::write(peer.join("shared.txt"), "remote scene4.6\n")?;
        run(git(&peer)?.args(["commit", "-am", "scene4.6"]), None, &[0])?;
        run(
            git(&peer)?.args(["push", "-u", "origin", "fyjl-scene4.6"]),
            None,
            &[0],
        )?;

        run(
            git(&peer)?.args(["checkout", "-b", "feature/nested", "main"]),
            None,
            &[0],
        )?;
        fs::write(peer.join("nested.txt"), "nested\n")?;
        run(git(&peer)?.args(["add", "."]), None, &[0])?;
        run(git(&peer)?.args(["commit", "-m", "nested"]), None, &[0])?;
        run(
            git(&peer)?.args(["push", "-u", "origin", "feature/nested"]),
            None,
            &[0],
        )?;

        // Fetch into local and ensure origin/HEAD symref exists and is filtered out.
        fetch(&local)?;
        run(
            git(&local)?.args(["remote", "set-head", "origin", "-a"]),
            None,
            &[0],
        )?;

        let remotes = remote_branches(&local)?;
        let remote_full_names: Vec<&str> = remotes.iter().map(|b| b.full_name.as_str()).collect();
        assert!(!remote_full_names.contains(&"origin/HEAD"));
        assert!(remote_full_names.contains(&"origin/main"));
        assert!(remote_full_names.contains(&"origin/fyjl-scene4.6"));
        assert!(remote_full_names.contains(&"origin/feature/nested"));

        // Dirty conflicting local edit must block checkout cleanly and preserve the local edit.
        fs::write(local.join("shared.txt"), "uncommitted local edit\n")?;
        let conflict_err = checkout_remote_branch(&local, "origin/fyjl-scene4.6").unwrap_err();
        assert!(
            conflict_err
                .to_string()
                .contains("uncommitted local changes or conflicting files"),
            "unexpected conflict error: {conflict_err:#}"
        );
        assert_eq!(branch(&local)?, "main");
        assert!(!branches(&local)?.contains(&"fyjl-scene4.6".to_owned()));
        assert_eq!(
            fs::read_to_string(local.join("shared.txt"))?,
            "uncommitted local edit\n"
        );

        // Discard local edit, then checkout remote branch -> creates tracking local branch.
        fs::write(local.join("shared.txt"), "base\n")?;
        let switched = checkout_remote_branch(&local, "origin/fyjl-scene4.6")?;
        assert_eq!(switched, "fyjl-scene4.6");
        assert_eq!(branch(&local)?, "fyjl-scene4.6");
        assert_eq!(
            sync_status(&local).upstream.as_deref(),
            Some("origin/fyjl-scene4.6")
        );
        assert_eq!(
            fs::read_to_string(local.join("shared.txt"))?,
            "remote scene4.6\n"
        );

        // Nested remote branch checkout also tracks properly.
        let switched_nested = checkout_remote_branch(&local, "origin/feature/nested")?;
        assert_eq!(switched_nested, "feature/nested");
        assert_eq!(branch(&local)?, "feature/nested");
        assert_eq!(
            sync_status(&local).upstream.as_deref(),
            Some("origin/feature/nested")
        );
        assert_eq!(fs::read_to_string(local.join("nested.txt"))?, "nested\n");

        // Re-checking out a remote branch whose local branch already tracks it switches cleanly.
        let reswitched = checkout_remote_branch(&local, "origin/fyjl-scene4.6")?;
        assert_eq!(reswitched, "fyjl-scene4.6");
        assert_eq!(branch(&local)?, "fyjl-scene4.6");

        // Existing unrelated local branch with the same name fails with a clear error.
        run(
            git(&local)?.args(["branch", "--unset-upstream", "feature/nested"]),
            None,
            &[0],
        )?;
        let dup_err = checkout_remote_branch(&local, "origin/feature/nested").unwrap_err();
        assert!(
            dup_err.to_string().contains("already exists"),
            "unexpected dup error: {dup_err:#}"
        );
        assert_eq!(branch(&local)?, "fyjl-scene4.6");

        // Non-existent remote branch fails clearly.
        let missing_err = checkout_remote_branch(&local, "origin/does-not-exist").unwrap_err();
        assert!(
            missing_err.to_string().contains("does not exist"),
            "unexpected missing error: {missing_err:#}"
        );
        Ok(())
    }

    #[test]
    fn merged_branch_info_handles_fresh_merge_ff_rebase_squash_and_dirty() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bare = temp.path().join("remote.git");
        let main_dir = temp.path().join("repo");
        fs::create_dir(&bare)?;
        fs::create_dir(&main_dir)?;

        run(
            git(&bare)?.args(["init", "--bare", "-b", "main"]),
            None,
            &[0],
        )?;
        init_repo(&main_dir, "--object-format=sha1")?;
        fs::write(main_dir.join("base.txt"), "v1\n")?;
        run(git(&main_dir)?.args(["add", "."]), None, &[0])?;
        run(
            git(&main_dir)?.args(["commit", "-m", "initial"]),
            None,
            &[0],
        )?;
        run(
            git(&main_dir)?.args(["remote", "add", "origin", bare.to_str().unwrap()]),
            None,
            &[0],
        )?;
        run(
            git(&main_dir)?.args(["push", "-u", "origin", "main"]),
            None,
            &[0],
        )?;

        // Main branch itself is never reported as merged.
        assert_eq!(merged_branch_info(&main_dir), None);

        // 1. Freshly created worktree with 0 commits is NOT merged, even after main advances.
        let wt_fresh = temp.path().join("wt-fresh");
        worktree(&main_dir, &wt_fresh, "yi/fresh123456")?;
        assert_eq!(merged_branch_info(&wt_fresh), None);

        fs::write(main_dir.join("base.txt"), "v2\n")?;
        run(
            git(&main_dir)?.args(["commit", "-am", "main advance"]),
            None,
            &[0],
        )?;
        assert_eq!(merged_branch_info(&wt_fresh), None);
        run(
            git(&wt_fresh)?.args(["merge", "--ff-only", "main"]),
            None,
            &[0],
        )?;
        assert_eq!(merged_branch_info(&wt_fresh), None);
        fs::write(wt_fresh.join("pending.txt"), "local only\n")?;
        assert_eq!(merged_branch_info(&wt_fresh), None);

        // 2. Standard merge commit (--no-ff) is detected as merged, and dirty state blocks remove_worktree.
        let wt_merge = temp.path().join("wt-merge");
        worktree(&main_dir, &wt_merge, "yi/merge123456")?;
        fs::write(wt_merge.join("merge.txt"), "from merge\n")?;
        run(git(&wt_merge)?.args(["add", "."]), None, &[0])?;
        run(
            git(&wt_merge)?.args(["commit", "-m", "merge feat"]),
            None,
            &[0],
        )?;
        assert_eq!(merged_branch_info(&wt_merge), None);

        run(
            git(&main_dir)?.args(["merge", "--no-ff", "yi/merge123456", "-m", "merge branch"]),
            None,
            &[0],
        )?;
        assert_eq!(
            merged_branch_info(&wt_merge),
            Some(MergedBranchInfo {
                branch: "yi/merge123456".into(),
                base_branch: "main".into(),
                clean: true,
            })
        );

        // Dirty file marks clean=false and remove_worktree refuses.
        fs::write(wt_merge.join("dirty.txt"), "keep me\n")?;
        assert_eq!(
            merged_branch_info(&wt_merge),
            Some(MergedBranchInfo {
                branch: "yi/merge123456".into(),
                base_branch: "main".into(),
                clean: false,
            })
        );
        assert!(remove_worktree(&main_dir, &wt_merge, Some("yi/merge123456")).is_err());
        fs::remove_file(wt_merge.join("dirty.txt"))?;
        remove_worktree(&main_dir, &wt_merge, Some("yi/merge123456"))?;
        assert!(!wt_merge.exists());
        assert!(!branches(&main_dir)?.contains(&"yi/merge123456".to_owned()));

        // 3. Fast-forward merge is detected via branch advancement reflog.
        let wt_ff = temp.path().join("wt-ff");
        worktree(&main_dir, &wt_ff, "yi/ff123456789")?;
        fs::write(wt_ff.join("ff.txt"), "ff commit\n")?;
        run(git(&wt_ff)?.args(["add", "."]), None, &[0])?;
        run(git(&wt_ff)?.args(["commit", "-m", "ff feat"]), None, &[0])?;
        assert_eq!(merged_branch_info(&wt_ff), None);

        run(
            git(&main_dir)?.args(["merge", "--ff-only", "yi/ff123456789"]),
            None,
            &[0],
        )?;
        assert_eq!(
            merged_branch_info(&wt_ff),
            Some(MergedBranchInfo {
                branch: "yi/ff123456789".into(),
                base_branch: "main".into(),
                clean: true,
            })
        );

        // 4. Squash merge is detected as merged even though commit SHA is not an ancestor.
        let wt_squash = temp.path().join("wt-squash");
        worktree(&main_dir, &wt_squash, "yi/squash12345")?;
        fs::write(wt_squash.join("squash.txt"), "part 1\n")?;
        run(git(&wt_squash)?.args(["add", "."]), None, &[0])?;
        run(
            git(&wt_squash)?.args(["commit", "-m", "squash 1"]),
            None,
            &[0],
        )?;
        fs::write(wt_squash.join("squash.txt"), "part 1 + 2\n")?;
        run(
            git(&wt_squash)?.args(["commit", "-am", "squash 2"]),
            None,
            &[0],
        )?;
        assert_eq!(merged_branch_info(&wt_squash), None);

        run(
            git(&main_dir)?.args(["merge", "--squash", "yi/squash12345"]),
            None,
            &[0],
        )?;
        run(
            git(&main_dir)?.args(["commit", "-m", "squashed"]),
            None,
            &[0],
        )?;
        assert_eq!(
            merged_branch_info(&wt_squash),
            Some(MergedBranchInfo {
                branch: "yi/squash12345".into(),
                base_branch: "main".into(),
                clean: true,
            })
        );
        // remove_worktree cleans up squash-merged yi/* branch too.
        remove_worktree(&main_dir, &wt_squash, Some("yi/squash12345"))?;
        assert!(!wt_squash.exists());
        assert!(!branches(&main_dir)?.contains(&"yi/squash12345".to_owned()));

        // 5. Remote merge on origin/main (fetched without updating local main) is detected too.
        run(git(&main_dir)?.args(["push", "origin", "main"]), None, &[0])?;
        let wt_remote = temp.path().join("wt-remote");
        worktree(&main_dir, &wt_remote, "feat/remote-pr")?;
        fs::write(wt_remote.join("pr.txt"), "pr change\n")?;
        run(git(&wt_remote)?.args(["add", "."]), None, &[0])?;
        run(
            git(&wt_remote)?.args(["commit", "-m", "pr commit"]),
            None,
            &[0],
        )?;
        run(
            git(&wt_remote)?.args(["push", "origin", "feat/remote-pr"]),
            None,
            &[0],
        )?;
        assert_eq!(merged_branch_info(&wt_remote), None);

        let peer = temp.path().join("peer");
        run(
            git(temp.path())?.args(["clone", bare.to_str().unwrap(), peer.to_str().unwrap()]),
            None,
            &[0],
        )?;
        run(
            git(&peer)?.args(["config", "user.name", "Peer"]),
            None,
            &[0],
        )?;
        run(
            git(&peer)?.args(["config", "user.email", "peer@example.invalid"]),
            None,
            &[0],
        )?;
        run(
            git(&peer)?.args(["merge", "--no-ff", "origin/feat/remote-pr", "-m", "PR #1"]),
            None,
            &[0],
        )?;
        run(git(&peer)?.args(["push", "origin", "main"]), None, &[0])?;
        // Local main is NOT pulled; only fetch updates origin/main.
        fetch(&main_dir)?;
        assert_eq!(
            merged_branch_info(&wt_remote),
            Some(MergedBranchInfo {
                branch: "feat/remote-pr".into(),
                base_branch: "origin/main".into(),
                clean: true,
            })
        );
        Ok(())
    }

    #[test]
    fn undo_last_commit_handles_unpushed_root_and_rejects_pushed() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bare = temp.path().join("remote.git");
        let local = temp.path().join("local");
        fs::create_dir(&bare)?;
        fs::create_dir(&local)?;

        run(
            git(&bare)?.args(["init", "--bare", "-b", "main"]),
            None,
            &[0],
        )?;
        init_repo(&local, "--object-format=sha1")?;

        // Unborn HEAD: nothing to undo.
        assert!(!can_undo_commit(&local));
        assert!(undo_last_commit(&local).is_err());

        // Local-only root commit with multiline message can be undone back to unborn HEAD.
        fs::write(local.join("a.txt"), "first\n")?;
        stage_all(&local)?;
        let root_msg = "feat: 首次提交\n\n详细说明第一行\n详细说明第二行";
        run(
            git(&local)?.args(["commit", "-F", "-"]),
            Some(root_msg.as_bytes()),
            &[0],
        )?;
        assert!(can_undo_commit(&local));
        let undone_root = undo_last_commit(&local)?;
        assert_eq!(undone_root.message, root_msg);
        assert!(undone_root.summary.contains("feat: 首次提交"));
        assert!(!can_undo_commit(&local));
        assert!(head_summary(&local)?.is_empty());
        assert_eq!(branch(&local)?, "main");
        changed(&local, "a.txt", Area::Staged)?;
        assert_eq!(fs::read_to_string(local.join("a.txt"))?, "first\n");

        // Re-commit and push to origin/main: pushed HEAD cannot be undone.
        run(
            git(&local)?.args(["commit", "-m", "chore: initial"]),
            None,
            &[0],
        )?;
        run(
            git(&local)?.args(["remote", "add", "origin", bare.to_str().unwrap()]),
            None,
            &[0],
        )?;
        run(
            git(&local)?.args(["push", "-u", "origin", "main"]),
            None,
            &[0],
        )?;
        assert!(!can_undo_commit(&local));
        let pushed_err = undo_last_commit(&local).unwrap_err();
        assert!(
            pushed_err.to_string().contains("already been pushed"),
            "unexpected error: {pushed_err:#}"
        );

        // Two unpushed commits: undo rolls back one by one, restoring each message and keeping changes staged.
        fs::write(local.join("a.txt"), "second\n")?;
        stage_all(&local)?;
        run(
            git(&local)?.args(["commit", "-m", "feat: 第一笔未推送"]),
            None,
            &[0],
        )?;
        fs::write(local.join("b.txt"), "third\n")?;
        stage_all(&local)?;
        let second_msg = "fix: 第二笔未推送\n\n补充测试与说明";
        run(
            git(&local)?.args(["commit", "-F", "-"]),
            Some(second_msg.as_bytes()),
            &[0],
        )?;
        assert!(can_undo_commit(&local));
        assert_eq!(sync_status(&local).ahead, 2);

        let undone_2 = undo_last_commit(&local)?;
        assert_eq!(undone_2.message, second_msg);
        assert_eq!(sync_status(&local).ahead, 1);
        assert!(can_undo_commit(&local));
        changed(&local, "b.txt", Area::Staged)?;

        let undone_1 = undo_last_commit(&local)?;
        assert_eq!(undone_1.message, "feat: 第一笔未推送");
        assert_eq!(sync_status(&local).ahead, 0);
        assert!(!can_undo_commit(&local));
        changed(&local, "a.txt", Area::Staged)?;
        changed(&local, "b.txt", Area::Staged)?;
        assert!(undo_last_commit(&local).is_err());

        // New branch without upstream: cannot undo at origin/main, can undo after local commit.
        unstage_all(&local)?;
        fs::remove_file(local.join("b.txt"))?;
        fs::write(local.join("a.txt"), "first\n")?;
        checkout_branch(&local, "feat/local-only", true)?;
        assert!(!can_undo_commit(&local));
        fs::write(local.join("c.txt"), "branch file\n")?;
        stage_all(&local)?;
        run(
            git(&local)?.args(["commit", "-m", "feat: 新分支提交"]),
            None,
            &[0],
        )?;
        assert!(can_undo_commit(&local));
        let undone_branch = undo_last_commit(&local)?;
        assert_eq!(undone_branch.message, "feat: 新分支提交");
        assert!(!can_undo_commit(&local));
        changed(&local, "c.txt", Area::Staged)?;
        Ok(())
    }
}
