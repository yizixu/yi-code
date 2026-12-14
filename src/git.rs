use crate::command::{command, executable, run, text};
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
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
    Ok(PathBuf::from(path.replace('/', "\\")))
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
            Self::Staged => "已暂存",
            Self::Working => "未暂存",
            Self::Untracked => "未跟踪",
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
        ensure!(row.len() >= 4 && row[2] == b' ', "Git 状态行无效");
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

pub(crate) const DIFF_LIMIT_NOTICE: &str = "… 已显示前 800 行";

fn untracked_diff(dir: &Path, path: &str) -> Result<String> {
    use std::io::Read;
    let full = dir.join(path);
    let mut file = std::fs::File::open(&full)
        .with_context(|| format!("无法读取未跟踪文件 {}", full.display()))?;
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
        out.push_str(DIFF_LIMIT_NOTICE);
        out.push('\n');
    }
    Ok(out)
}

pub fn toggle_stage(dir: &Path, file: &Change) -> Result<()> {
    ensure!(changes(dir)?.contains(file), "文件状态已变化，请重新选择");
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
        Ok(_) => anyhow::bail!("不能丢弃嵌套 Git 仓库中的文件 {}", dir.display()),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("无法检查嵌套 Git 仓库"),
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
            "不能丢弃嵌套 Git 仓库中的文件 {}",
            dir.display()
        );
    }
    Ok(())
}

fn discard_target(base: &Path, file: &Change) -> Result<PathBuf> {
    let path = &file.path;
    ensure!(
        !path.contains(['\\', ':', '\0'])
            && path
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..") && !part.eq_ignore_ascii_case(".git")),
        "不能丢弃目录或无效路径 {path}"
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
            Err(error) => return Err(error).with_context(|| format!("无法检查文件 {path}")),
        };
        ensure!(
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "不能丢弃重解析链接或经由链接访问的文件 {path}"
        );
        if parts.peek().is_some() {
            ensure!(metadata.is_dir(), "文件的上级路径不是目录 {path}");
            check_discard_parent(&target)?;
        } else {
            ensure!(metadata.is_file(), "只能丢弃普通文件 {path}");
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
    let base = root.canonicalize().context("工作区目录不存在")?;
    let mut working = Vec::new();
    let mut untracked = Vec::new();
    let mut seen = HashSet::new();
    for file in files {
        ensure!(file.area != Area::Staged, "请先取消暂存再丢弃改动");
        ensure!(
            current.contains(file),
            "文件状态已变化（{}），请重新选择",
            file.path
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
            let (mode, path) = entry.split_once('\t').context("暂存区记录无效")?;
            ensure!(
                (mode.starts_with("100644 ") || mode.starts_with("100755 "))
                    && mode.ends_with(" 0"),
                "只能还原暂存区的普通文件 {path}"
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
        fs::remove_file(target).with_context(|| format!("无法删除未跟踪文件 {}", file.path))?;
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

pub fn checkout_branch(dir: &Path, branch: &str, create: bool) -> Result<()> {
    let branch = branch.trim();
    ensure!(!branch.is_empty(), "请输入分支名称");
    let mut cmd = git(dir)?;
    if create {
        cmd.args(["checkout", "-b", branch]);
    } else {
        cmd.args(["checkout", branch]);
    }
    run(&mut cmd, None, &[0])?;
    Ok(())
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
        .unwrap_or_else(|| "远端信息已更新".into()))
}

pub fn pull(dir: &Path) -> Result<String> {
    let output = text(run(git(dir)?.args(["pull", "--ff-only"]), None, &[0])?);
    Ok(output
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_owned())
        .unwrap_or_else(|| "拉取完成".into()))
}

pub fn push(dir: &Path) -> Result<String> {
    let output = text(run(git(dir)?.args(["push"]), None, &[0])?);
    Ok(output
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_owned())
        .unwrap_or_else(|| "推送完成".into()))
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
    out.push_str("\n…（差异过长，已截断）");
    out
}

pub fn commit_context(dir: &Path) -> Result<CommitContext> {
    const MAX_DIFF_CHARS: usize = 16_000;
    let all = changes(dir)?;
    ensure!(!all.is_empty(), "当前工作区没有可生成提交说明的变更");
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
        ("已暂存变更", stat, diff)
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
        ("工作区变更", stat, diff)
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
    ensure!(!files.is_empty(), "没有已暂存的改动，请先暂存文件");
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
    ensure!(!message.trim().is_empty(), "请输入提交说明");
    let dir = &reviewed.dir;
    ensure!(review(dir)? == *reviewed, "暂存区或分支已变化，请重新核对");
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
        .context("提交核对需要支持配置式 hook 的 Git for Windows 2.55 或更新版")?,
    );
    ensure!(
        hooks.lines().any(|line| line == "yi-code-review"),
        "Git 已禁用提交核对 hook，请检查 reference-transaction 配置"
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
            == path
                .canonicalize()
                .with_context(|| format!("找不到工作树 {}", path.display()))?,
        "工作树目录已移动"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        fs::write(dir.join("linked/data.txt"), "index contents")?;
        fs::write(outside.join("data.txt"), "outside target")?;
        stage_all(&dir)?;
        fs::remove_file(dir.join("linked/data.txt"))?;
        fs::remove_dir(dir.join("linked"))?;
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
        assert!(error.to_string().contains("重解析链接"), "{error}");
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
        assert!(error.to_string().contains("暂存区的普通文件"), "{error}");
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
            assert!(review(dir).unwrap_err().to_string().contains("没有已暂存"));

            stage_files(dir, std::slice::from_ref(&a))?;
            let reviewed = review(dir)?;
            assert_eq!(reviewed.head, "0".repeat(oid_len));
            assert_eq!(reviewed.files.as_slice(), std::slice::from_ref(&a));
            stage_files(dir, std::slice::from_ref(&b))?;
            assert!(commit(&reviewed, "test: 过期的首次核对").is_err());
            unstage_files(dir, std::slice::from_ref(&b))?;

            let hook = dir.join(".git/hooks/pre-commit");
            fs::write(&hook, "#!/bin/sh\ngit add -- pending.txt\n")?;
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
}
