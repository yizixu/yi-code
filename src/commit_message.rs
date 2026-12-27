use crate::{agent::Agent, antigravity, command, git};
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::path::Path;
use yi_session::{
    i18n::{is_zh, t},
    tf,
};

pub struct GeneratedCommit {
    pub message: String,
    pub agent: Agent,
    pub scope_label: &'static str,
}

pub fn build_prompt(ctx: &git::CommitContext) -> String {
    let mut prompt = String::new();
    if is_zh() {
        prompt.push_str(
            "请根据以下 Git 变更生成一条清晰、准确的中文提交说明（Commit Message）。\n\
要求：\n\
1. 使用 Conventional Commits 格式（如 feat: / fix: / refactor: / style: / docs: / test: / chore:）。\n\
2. 第一行标题简明扼要（不超过 50 个汉字或 72 个字符），末尾不加句号。\n\
3. 若改动包含多个独立点，可在空一行后补充 2~4 条简洁的 `- ` 列表说明；单一改动只需一行标题。\n\
4. 不要调用任何工具，不要输出代码块围栏、引号、前缀或任何解释，只输出最终提交说明正文。\n",
        );
    } else {
        prompt.push_str(
            "Generate a clear, accurate Git commit message in English based on the following changes.\n\
Requirements:\n\
1. Use Conventional Commits format (e.g., feat: / fix: / refactor: / style: / docs: / test: / chore:).\n\
2. Keep the first subject line concise (at most 72 characters) with no trailing period.\n\
3. If the changes include multiple independent points, add a blank line followed by 2-4 brief `- ` bullet items; for a single change, output only the subject line.\n\
4. Do not invoke any tools, and do not output code fences, quotes, prefixes, or explanations—output only the final commit message body.\n",
        );
    }
    if !ctx.branch.is_empty() {
        prompt.push_str(&tf!(
            "\nCurrent branch: {}\n",
            "\n当前分支：{}\n",
            ctx.branch
        ));
    }
    prompt.push_str(&tf!("Scope: {}\n", "变更范围：{}\n", ctx.scope_label));
    if !ctx.recent_subjects.is_empty() {
        prompt.push_str(t(
            "\nRecent commit style references:\n",
            "\n最近提交风格参考：\n",
        ));
        for subject in &ctx.recent_subjects {
            prompt.push_str("- ");
            prompt.push_str(subject);
            prompt.push('\n');
        }
    }
    if !ctx.status.is_empty() {
        prompt.push_str(t("\nFile summary:\n", "\n文件统计：\n"));
        prompt.push_str(&ctx.status);
        prompt.push('\n');
    }
    if !ctx.diff.is_empty() {
        prompt.push_str(t("\nDiff:\n", "\n差异内容：\n"));
        prompt.push_str(&ctx.diff);
        prompt.push('\n');
    }
    prompt
}

pub fn sanitize_commit_message(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n");
    let mut text = normalized.trim();
    if let Some(rest) = text.strip_prefix("```") {
        let after_lang = rest.find('\n').map_or(rest, |idx| &rest[idx + 1..]);
        if let Some(inner) = after_lang.trim_end().strip_suffix("```") {
            text = inner.trim();
        }
    }
    for prefix in [
        "Commit Message:",
        "Commit message:",
        "commit message:",
        "提交说明：",
        "提交说明:",
        "提交信息：",
        "提交信息:",
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim();
        }
    }
    if ((text.starts_with('"') && text.ends_with('"'))
        || (text.starts_with('\'') && text.ends_with('\''))
        || (text.starts_with('`') && text.ends_with('`')))
        && text.len() >= 2
    {
        text = text[1..text.len() - 1].trim();
    }
    let mut cleaned = Vec::new();
    let mut blank_run = 0usize;
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !cleaned.is_empty() {
                cleaned.push("");
            }
        } else {
            blank_run = 0;
            cleaned.push(trimmed);
        }
    }
    while cleaned.last() == Some(&"") {
        cleaned.pop();
    }
    cleaned.join("\n")
}

fn run_codex(dir: &Path, prompt: &str) -> Result<String> {
    let output_file = tempfile::Builder::new()
        .prefix("yi-commit-msg-")
        .suffix(".txt")
        .tempfile()
        .context(t(
            "Failed to create temporary output file",
            "无法创建临时输出文件",
        ))?;
    let output_path = output_file.path().to_path_buf();
    let mut cmd = command::codex_command()?;
    cmd.args([
        "exec",
        "--ephemeral",
        "--sandbox",
        "read-only",
        "--skip-git-repo-check",
        "-c",
        "model_reasoning_effort=low",
        "--color",
        "never",
        "-o",
    ])
    .arg(&output_path)
    .arg("-C")
    .arg(dir)
    .arg("-");
    let stdout = command::text(command::run(&mut cmd, Some(prompt.as_bytes()), &[0])?);
    let file_text = std::fs::read_to_string(&output_path).unwrap_or_default();
    let raw = if !file_text.trim().is_empty() {
        file_text
    } else {
        stdout
    };
    let message = sanitize_commit_message(&raw);
    ensure!(
        !message.is_empty(),
        t(
            "Codex returned an empty commit message",
            "Codex 返回了空的提交说明"
        )
    );
    Ok(message)
}

fn run_antigravity(dir: &Path, prompt: &str) -> Result<String> {
    let installed = antigravity::installed()?;
    // Keep within Windows CreateProcess 32K command-line limit when passing --print directly.
    let prompt_arg: String = prompt.chars().take(12_000).collect();
    let mut cmd = command::command(&installed.path);
    cmd.current_dir(dir)
        .args([
            "--output-format",
            "text",
            "--disable-slash-commands",
            "--effort",
            "low",
            "--print-timeout",
            "45s",
            "--print",
        ])
        .arg(&prompt_arg);
    let stdout = command::text(command::run(&mut cmd, None, &[0])?);
    let message = sanitize_commit_message(&stdout);
    ensure!(
        !message.is_empty(),
        t(
            "Antigravity returned an empty commit message",
            "Antigravity 返回了空的提交说明",
        )
    );
    Ok(message)
}

fn run_opencode(dir: &Path, prompt: &str) -> Result<String> {
    let prompt_arg: String = prompt.chars().take(12_000).collect();
    let mut cmd = command::opencode_command()?;
    cmd.current_dir(dir)
        .args(["run", "--auto"])
        .arg(&prompt_arg);
    let stdout = command::text(command::run(&mut cmd, None, &[0])?);
    let message = sanitize_commit_message(&stdout);
    ensure!(
        !message.is_empty(),
        t(
            "OpenCode returned an empty commit message",
            "OpenCode 返回了空的提交说明",
        )
    );
    Ok(message)
}

fn run_codebuddy(dir: &Path, prompt: &str) -> Result<String> {
    let prompt_arg: String = prompt.chars().take(12_000).collect();
    let mut cmd = command::codebuddy_command()?;
    cmd.current_dir(dir)
        .args(["--permission-mode", "plan", "-p"])
        .arg(&prompt_arg);
    let stdout = command::text(command::run(&mut cmd, None, &[0])?);
    let message = sanitize_commit_message(&stdout);
    ensure!(
        !message.is_empty(),
        t(
            "CodeBuddy returned an empty commit message",
            "CodeBuddy 返回了空的提交说明",
        )
    );
    Ok(message)
}

fn run_pi(dir: &Path, prompt: &str) -> Result<String> {
    let prompt_arg: String = prompt.chars().take(12_000).collect();
    let mut cmd = command::pi_command()?;
    cmd.current_dir(dir)
        .args(["--no-session", "--no-tools", "-p"])
        .arg(&prompt_arg);
    let stdout = command::text(command::run(&mut cmd, None, &[0])?);
    let message = sanitize_commit_message(&stdout);
    ensure!(
        !message.is_empty(),
        t(
            "Pi returned an empty commit message",
            "Pi 返回了空的提交说明"
        )
    );
    Ok(message)
}

pub fn generate(dir: &Path, agents: &[Agent]) -> Result<GeneratedCommit> {
    ensure!(
        !agents.is_empty(),
        t(
            "Enable at least one available AI provider in Settings first",
            "请先在设置中启用至少一个可用的 AI 供应商",
        )
    );
    let ctx = git::commit_context(dir)?;
    let prompt = build_prompt(&ctx);
    let mut errors = Vec::new();
    for &agent in agents {
        let attempt = match agent {
            Agent::CodexChat => run_codex(dir, &prompt),
            Agent::AntigravityChat => run_antigravity(dir, &prompt),
            Agent::OpenCodeChat => run_opencode(dir, &prompt),
            Agent::CodeBuddyChat => run_codebuddy(dir, &prompt),
            Agent::PiChat => run_pi(dir, &prompt),
        };
        match attempt {
            Ok(message) => {
                return Ok(GeneratedCommit {
                    message,
                    agent,
                    scope_label: ctx.scope_label,
                });
            }
            Err(err) => errors.push(tf!("{}: {err:#}", "{}：{err:#}", agent.name())),
        }
    }
    if errors.len() == 1 {
        bail!("{}", errors.remove(0));
    }
    Err(anyhow!(tf!(
        "Failed to generate commit message ({})",
        "无法生成提交说明（{}）",
        errors.join(t("; ", "；"))
    )))
}

#[cfg(test)]
mod tests {
    use super::{build_prompt, sanitize_commit_message};
    use crate::git::CommitContext;

    #[test]
    fn sanitizes_fences_prefixes_quotes_and_blank_lines() {
        assert_eq!(
            sanitize_commit_message("```text\nfeat: 新增批量暂存\n\n\n- 支持多选\n```"),
            "feat: 新增批量暂存\n\n- 支持多选"
        );
        assert_eq!(
            sanitize_commit_message("提交说明：\"fix: 修复路径规范化问题\""),
            "fix: 修复路径规范化问题"
        );
        assert_eq!(
            sanitize_commit_message("Commit message: `chore: 清理无用导入`"),
            "chore: 清理无用导入"
        );
    }

    #[test]
    fn builds_prompt_with_branch_scope_history_and_diff() {
        let prompt = build_prompt(&CommitContext {
            scope_label: "已暂存变更",
            branch: "main".into(),
            status: "src/ui.rs | 12 ++++++------".into(),
            diff: "+fn demo() {}".into(),
            recent_subjects: vec!["feat: 添加通知菜单".into()],
        });
        assert!(prompt.contains("Current branch: main"));
        assert!(prompt.contains("Scope: 已暂存变更"));
        assert!(prompt.contains("feat: 添加通知菜单"));
        assert!(prompt.contains("+fn demo() {}"));
    }
}
