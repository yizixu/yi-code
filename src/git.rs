use crate::command::{command, executable, run, text};
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use std::process::Command;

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
    let mut cmd = git(dir)?;
    if file.area == Area::Staged {
        cmd.args(["restore", "--staged", "--"]);
    } else {
        cmd.args(["add", "--"]);
    }
    run(cmd.arg(&file.path), None, &[0])?;
    Ok(())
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
    let head = read(dir, ["rev-parse", "HEAD"])?;
    let tree = read(dir, ["write-tree"])?;
    let paths = run(
        git(dir)?.args([
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &head,
            &tree,
            "--",
        ]),
        None,
        &[0],
    )?;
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
