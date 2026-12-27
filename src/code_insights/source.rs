use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CodeLanguage {
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    C,
    Cpp,
    Java,
    Kotlin,
    CSharp,
    Swift,
    Dart,
    Ruby,
    Php,
    Shell,
    Lua,
    Zig,
    Sql,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapabilityTier {
    /// 文本级：Token、阅读切片、精确重复、补丁歧义、Git 共变
    L1Text,
    /// 结构级：额外支持函数编辑窗口、测试区域识别
    L2Structure,
    /// 关联级：额外支持本地显式引用、符号级验证证据
    L3Linked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileRole {
    Production,
    Test,
    SmokeScript,
}

impl CodeLanguage {
    pub fn from_path(path: &Path) -> Option<Self> {
        let file_name = path.file_name()?.to_str()?.to_ascii_lowercase();
        for generated_suffix in [
            ".min.js",
            ".min.mjs",
            ".min.cjs",
            ".bundle.js",
            ".d.ts",
            ".d.mts",
            ".d.cts",
            ".g.dart",
            ".freezed.dart",
            ".pb.rs",
            ".pb.go",
            ".generated.ts",
            ".generated.rs",
        ] {
            if file_name.ends_with(generated_suffix) {
                return None;
            }
        }
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "ts" | "tsx" | "mts" | "cts" | "ets" => Some(Self::TypeScript),
            "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte" => Some(Self::JavaScript),
            "py" | "pyw" => Some(Self::Python),
            "go" => Some(Self::Go),
            "c" | "h" | "m" => Some(Self::C),
            "cc" | "cpp" | "cxx" | "hpp" | "hxx" | "mm" => Some(Self::Cpp),
            "java" => Some(Self::Java),
            "kt" | "kts" => Some(Self::Kotlin),
            "cs" => Some(Self::CSharp),
            "swift" => Some(Self::Swift),
            "dart" => Some(Self::Dart),
            "rb" => Some(Self::Ruby),
            "php" => Some(Self::Php),
            "sh" | "bash" | "zsh" | "ps1" => Some(Self::Shell),
            "lua" => Some(Self::Lua),
            "zig" => Some(Self::Zig),
            "sql" => Some(Self::Sql),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::TypeScript => "TypeScript",
            Self::JavaScript => "JavaScript",
            Self::Python => "Python",
            Self::Go => "Go",
            Self::C => "C / ObjC",
            Self::Cpp => "C++",
            Self::Java => "Java",
            Self::Kotlin => "Kotlin",
            Self::CSharp => "C#",
            Self::Swift => "Swift",
            Self::Dart => "Dart",
            Self::Ruby => "Ruby",
            Self::Php => "PHP",
            Self::Shell => "Shell",
            Self::Lua => "Lua",
            Self::Zig => "Zig",
            Self::Sql => "SQL",
        }
    }

    pub fn capability(self) -> CapabilityTier {
        match self {
            Self::Rust | Self::TypeScript | Self::JavaScript | Self::Python => {
                CapabilityTier::L3Linked
            }
            Self::Go => CapabilityTier::L2Structure,
            _ => CapabilityTier::L1Text,
        }
    }

    pub fn single_quote_is_string(self) -> bool {
        matches!(
            self,
            Self::TypeScript
                | Self::JavaScript
                | Self::Python
                | Self::Ruby
                | Self::Php
                | Self::Shell
                | Self::Lua
                | Self::Sql
                | Self::Dart
        )
    }

    pub fn hash_starts_comment(self) -> bool {
        matches!(self, Self::Python | Self::Ruby | Self::Shell | Self::Php)
    }

    pub fn uses_indentation_blocks(self) -> bool {
        matches!(self, Self::Python)
    }
}

/// 判断文件在工程中的角色：生产源码、测试代码或烟测/夹具脚本。
pub fn classify_file_role(rel_path: &str) -> FileRole {
    let lower = rel_path.to_ascii_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    let segments: Vec<&str> = lower.split('/').collect();

    if file_name.contains("smoke")
        || file_name.contains("fixture")
        || (segments.first() == Some(&"scripts")
            && (file_name.ends_with(".py") || file_name.ends_with(".mjs")))
    {
        return FileRole::SmokeScript;
    }

    let in_test_dir = segments
        .iter()
        .take(segments.len().saturating_sub(1))
        .any(|s| matches!(*s, "tests" | "__tests__" | "test" | "spec"));

    let is_test_name = file_name.contains(".test.")
        || file_name.contains(".spec.")
        || file_name.starts_with("test_")
        || file_name.ends_with("_test.rs")
        || file_name.ends_with("_tests.rs")
        || file_name.ends_with("_test.go")
        || file_name.ends_with("_test.py")
        || file_name == "tests.rs"
        || file_name == "test.rs";

    if in_test_dir || is_test_name {
        FileRole::Test
    } else {
        FileRole::Production
    }
}

/// 与 `src/ui/acp_chat/details.rs` 保持一致的启发式 Token 估算口径：
/// ASCII 约 0.25 Token，非 ASCII 约 0.7 Token，先统一换行符。
pub fn estimate_tokens(text: &str) -> u32 {
    let mut ascii = 0u64;
    let mut non_ascii = 0u64;
    let mut has_non_ws = false;
    let mut prev_cr = false;
    for ch in text.chars() {
        if ch == '\r' {
            prev_cr = true;
            continue;
        }
        if prev_cr && ch != '\n' {
            ascii += 1;
        }
        prev_cr = false;
        if !ch.is_whitespace() {
            has_non_ws = true;
        }
        if ch.is_ascii() {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    if prev_cr {
        ascii += 1;
    }
    let est = (ascii.div_ceil(4) + (non_ascii * 7).div_ceil(10)).max(u64::from(has_non_ws));
    est.min(u32::MAX as u64) as u32
}

/// 单行脱敏后的结构化信息，供重复块检测、补丁锚点歧义、测试符号索引共用。
#[derive(Clone, Debug)]
pub struct CleanLine {
    pub line_no: u32,
    pub normalized: String,
    pub is_test_region: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedFunction {
    pub name: String,
    pub start_line: u32,
    pub end_line: u32,
    pub tokens: u32,
    pub code_lines: u32,
    pub is_test: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ParsedSource {
    pub total_lines: u32,
    pub code_lines: u32,
    pub total_tokens: u32,
    pub prod_tokens: u32,
    pub functions: Vec<ParsedFunction>,
    pub clean_lines: Vec<CleanLine>,
    /// 测试区域内提取出的去重标识符集合（用于符号级直接验证匹配）。
    pub test_identifiers: HashSet<String>,
    /// 本文件提取出的原始本地引用线索（相对路径或 Rust crate/super 模块路径）。
    pub raw_imports: Vec<RawImport>,
    pub has_inline_tests: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RawImport {
    /// Rust `crate::a::b` / `super::foo` / `mod bar;`
    RustModulePath(String),
    /// TS / JS / Python 相对路径导入 `./foo`、`../bar`、`.sub`
    RelativeSpec(String),
    /// Python 绝对包路径 `from pkg.mod import x`
    PythonModule(String),
}

/// 对源码做 L1/L2/L3 扫描，精确统计每行 Token、函数编辑窗口、测试区域与本地引用线索。
pub fn parse_source(source: &str, language: CodeLanguage, role: FileRole) -> ParsedSource {
    let raw_lines: Vec<&str> = source.lines().collect();
    let total_lines = raw_lines.len() as u32;
    let total_tokens = estimate_tokens(source);

    // 预计算每行的 Token（加 1 个换行 ASCII 折算前先记录前缀和，精确估算函数区间 Token）
    let mut line_token_prefix: Vec<u32> = Vec::with_capacity(raw_lines.len() + 1);
    line_token_prefix.push(0);
    for line in &raw_lines {
        let mut t = estimate_tokens(line);
        if t == 0 && !line.is_empty() {
            t = 1;
        }
        let next = line_token_prefix
            .last()
            .copied()
            .unwrap_or(0)
            .saturating_add(t);
        line_token_prefix.push(next);
    }

    let range_tokens = |start_1: u32, end_1: u32| -> u32 {
        if raw_lines.is_empty() {
            return 0;
        }
        let s = (start_1.saturating_sub(1) as usize).min(raw_lines.len());
        let e = (end_1 as usize).min(raw_lines.len());
        if e <= s {
            return 0;
        }
        let slice = raw_lines[s..e].join("\n");
        estimate_tokens(&slice)
    };

    let whole_file_is_test = role != FileRole::Production;

    if language.uses_indentation_blocks() {
        return parse_python_source(
            &raw_lines,
            total_lines,
            total_tokens,
            whole_file_is_test,
            &range_tokens,
        );
    }

    parse_brace_source(
        &raw_lines,
        language,
        total_lines,
        total_tokens,
        whole_file_is_test,
        &range_tokens,
    )
}

struct PendingBraceFn {
    name: String,
    start_line: u32,
    base_brace_depth: i32,
    is_test: bool,
    saw_open_paren: bool,
    paren_depth: i32,
}

struct ActiveBraceFn {
    name: String,
    start_line: u32,
    base_depth: i32,
    code_lines: u32,
    is_test: bool,
}

fn parse_brace_source(
    raw_lines: &[&str],
    language: CodeLanguage,
    total_lines: u32,
    total_tokens: u32,
    whole_file_is_test: bool,
    range_tokens: &dyn Fn(u32, u32) -> u32,
) -> ParsedSource {
    let parse_structure = language.capability() != CapabilityTier::L1Text;

    let mut code_lines = 0u32;
    let mut clean_lines = Vec::with_capacity(raw_lines.len());
    let mut test_identifiers = HashSet::new();
    let mut raw_imports = Vec::new();
    let mut functions = Vec::new();
    let mut has_inline_tests = whole_file_is_test;

    let mut block_comment_depth = 0i32;
    let mut raw_string_hashes: Option<usize> = None;
    let mut in_backtick_string = false;
    let mut brace_depth = 0i32;

    // 追踪任意名称的 `#[cfg(test)]` 块，避免只匹配 `mod tests`
    let mut pending_cfg_test = false;
    let mut cfg_test_block_depth: Option<i32> = None;
    let mut pending_test_attr = false;
    let mut test_line_ranges: Vec<(u32, u32)> = Vec::new();
    let mut current_test_start: Option<u32> = if whole_file_is_test { Some(1) } else { None };

    let mut pending_fn: Option<PendingBraceFn> = None;
    let mut active_fns: Vec<ActiveBraceFn> = Vec::new();
    let mut clean_buf = String::with_capacity(256);

    for (idx, raw_line) in raw_lines.iter().enumerate() {
        let line_no = (idx + 1) as u32;
        let trimmed_raw = raw_line.trim();
        if trimmed_raw.is_empty() {
            continue;
        }

        clean_buf.clear();
        let mut open_braces_on_line = 0i32;
        let mut close_braces_on_line = 0i32;
        let mut saw_semicolon = false;
        let mut body_opened_for_pending = false;

        let bytes = raw_line.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            let next = bytes.get(i + 1).copied();

            // 1. 跨行 Rust raw string 状态
            if let Some(hashes) = raw_string_hashes {
                if b == b'"'
                    && i + hashes < bytes.len()
                    && bytes[i + 1..=i + hashes].iter().all(|&c| c == b'#')
                {
                    raw_string_hashes = None;
                    clean_buf.push(' ');
                    i += hashes + 1;
                } else {
                    i += 1;
                }
                continue;
            }

            // 2. 跨行块注释状态
            if block_comment_depth > 0 {
                if language == CodeLanguage::Rust && b == b'/' && next == Some(b'*') {
                    block_comment_depth += 1;
                    i += 2;
                } else if b == b'*' && next == Some(b'/') {
                    block_comment_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }

            // 3. 跨行模板字符串状态
            if in_backtick_string {
                if b == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if b == b'`' {
                    in_backtick_string = false;
                    clean_buf.push(' ');
                    i += 1;
                } else {
                    i += 1;
                }
                continue;
            }

            if b == b'/' && next == Some(b'/') {
                break;
            }
            if language.hash_starts_comment() && b == b'#' {
                break;
            }
            if b == b'/' && next == Some(b'*') {
                block_comment_depth = 1;
                i += 2;
                continue;
            }

            // Rust raw string start: r"..." / r#"..."# / br#"..."#
            if language == CodeLanguage::Rust && b == b'r' {
                let prev_ok = i == 0 || !is_ident_char(bytes[i - 1]) || bytes[i - 1] == b'b';
                if prev_ok {
                    let mut hashes = 0usize;
                    let mut j = i + 1;
                    while j < bytes.len() && bytes[j] == b'#' {
                        hashes += 1;
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'"' {
                        raw_string_hashes = Some(hashes);
                        clean_buf.push(' ');
                        i = j + 1;
                        continue;
                    }
                }
            }

            if b == b'"' {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                clean_buf.push(' ');
                continue;
            }

            if b == b'`'
                && matches!(
                    language,
                    CodeLanguage::TypeScript | CodeLanguage::JavaScript | CodeLanguage::Go
                )
            {
                in_backtick_string = true;
                clean_buf.push(' ');
                i += 1;
                continue;
            }

            if b == b'\'' {
                if language.single_quote_is_string() {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i = (i + 2).min(bytes.len());
                        } else if bytes[i] == b'\'' {
                            i += 1;
                            break;
                        } else {
                            i += 1;
                        }
                    }
                    clean_buf.push(' ');
                    continue;
                } else if let Some(end) = match_char_literal(bytes, i) {
                    clean_buf.push(' ');
                    i = end;
                    continue;
                }
            }

            if b == b'{' {
                open_braces_on_line += 1;
            } else if b == b'}' {
                close_braces_on_line += 1;
            } else if b == b';' {
                saw_semicolon = true;
            }

            clean_buf.push(if b.is_ascii() { b as char } else { ' ' });
            i += 1;
        }

        let clean = clean_buf.trim();
        if clean.is_empty() {
            continue;
        }
        code_lines += 1;

        // 提取本地引用线索（在原始未去字符串行上提取相对路径，避免字符串被抹掉）
        if language.capability() == CapabilityTier::L3Linked {
            extract_brace_imports(trimmed_raw, clean, language, &mut raw_imports);
        }

        // Rust 测试属性与 `#[cfg(test)]` 模块识别
        if language == CodeLanguage::Rust {
            if is_rust_cfg_test_attr(clean) {
                pending_cfg_test = true;
                has_inline_tests = true;
            } else if is_rust_test_fn_attr(clean) {
                pending_test_attr = true;
                has_inline_tests = true;
            }
        }

        // 进入 `#[cfg(test)] mod ... {` 块
        if pending_cfg_test && open_braces_on_line > 0 {
            cfg_test_block_depth = Some(brace_depth);
            current_test_start = Some(line_no);
            pending_cfg_test = false;
        } else if pending_cfg_test && saw_semicolon && open_braces_on_line == 0 {
            // `#[cfg(test)] mod tests;` 外部声明
            pending_cfg_test = false;
        }

        let in_test_region = whole_file_is_test
            || cfg_test_block_depth.is_some()
            || active_fns.iter().any(|f| f.is_test);

        let normalized = normalize_whitespace(clean);
        if !normalized.is_empty() {
            clean_lines.push(CleanLine {
                line_no,
                normalized: normalized.clone(),
                is_test_region: in_test_region,
            });
        }
        if in_test_region {
            collect_identifiers(clean, &mut test_identifiers);
        }

        // 仅对 L2/L3 语言识别函数编辑窗口
        if parse_structure {
            if pending_fn.is_none()
                && let Some(name) = detect_brace_function_name(clean, language)
            {
                let is_test = in_test_region || pending_test_attr;
                pending_test_attr = false;
                pending_fn = Some(PendingBraceFn {
                    name,
                    start_line: line_no,
                    base_brace_depth: brace_depth,
                    is_test,
                    saw_open_paren: false,
                    paren_depth: 0,
                });
            } else if pending_test_attr && !clean.starts_with("#[") && !clean.starts_with("fn ") {
                // Keep attribute across multi-attr lines; only clear if we hit non-fn non-attr statement
                if saw_semicolon {
                    pending_test_attr = false;
                }
            }

            // 跟踪 pending_fn 的括号闭合，确保像 TS `function Foo({ a }: { a: string }) {` 不会误判参数类型大括号为函数体
            if let Some(p) = pending_fn.as_mut() {
                for ch in clean.chars() {
                    match ch {
                        '(' => {
                            p.saw_open_paren = true;
                            p.paren_depth += 1;
                        }
                        ')' => {
                            p.paren_depth = (p.paren_depth - 1).max(0);
                        }
                        '{' if p.paren_depth == 0
                            && (p.saw_open_paren || language != CodeLanguage::TypeScript) =>
                        {
                            body_opened_for_pending = true;
                            break;
                        }
                        ';' if p.paren_depth == 0 && !body_opened_for_pending => {
                            // 仅声明原型（trait / interface / extern），无函数体
                            pending_fn = None;
                            break;
                        }
                        _ => {}
                    }
                }
            }

            if body_opened_for_pending && let Some(p) = pending_fn.take() {
                if p.is_test {
                    has_inline_tests = true;
                }
                active_fns.push(ActiveBraceFn {
                    name: p.name,
                    start_line: p.start_line,
                    base_depth: p.base_brace_depth,
                    code_lines: 0,
                    is_test: p.is_test,
                });
            }
        }

        brace_depth = (brace_depth + open_braces_on_line - close_braces_on_line).max(0);

        for active in &mut active_fns {
            active.code_lines += 1;
        }

        while let Some(top) = active_fns.last() {
            if brace_depth <= top.base_depth && line_no >= top.start_line {
                let finished = active_fns.pop().expect("checked last");
                let tokens = range_tokens(finished.start_line, line_no);
                if finished.is_test && !whole_file_is_test && cfg_test_block_depth.is_none() {
                    test_line_ranges.push((finished.start_line, line_no));
                }
                functions.push(ParsedFunction {
                    name: finished.name,
                    start_line: finished.start_line,
                    end_line: line_no,
                    tokens,
                    code_lines: finished.code_lines.max(1),
                    is_test: finished.is_test,
                });
            } else {
                break;
            }
        }

        if let Some(test_base) = cfg_test_block_depth
            && brace_depth <= test_base
        {
            if let Some(start) = current_test_start.take() {
                test_line_ranges.push((start, line_no));
            }
            cfg_test_block_depth = None;
        }
    }

    while let Some(unfinished) = active_fns.pop() {
        let end_line = total_lines.max(unfinished.start_line);
        let tokens = range_tokens(unfinished.start_line, end_line);
        functions.push(ParsedFunction {
            name: unfinished.name,
            start_line: unfinished.start_line,
            end_line,
            tokens,
            code_lines: unfinished.code_lines.max(1),
            is_test: unfinished.is_test,
        });
    }
    if let Some(start) = current_test_start.take() {
        test_line_ranges.push((start, total_lines.max(start)));
    }

    // 合并测试区域行区间并计算测试区 Token 与生产区 Token
    let test_tokens = if whole_file_is_test {
        total_tokens
    } else {
        merged_range_tokens(&test_line_ranges, range_tokens).min(total_tokens)
    };
    let prod_tokens = total_tokens.saturating_sub(test_tokens);

    ParsedSource {
        total_lines,
        code_lines,
        total_tokens,
        prod_tokens,
        functions,
        clean_lines,
        test_identifiers,
        raw_imports,
        has_inline_tests,
    }
}

fn parse_python_source(
    raw_lines: &[&str],
    total_lines: u32,
    total_tokens: u32,
    whole_file_is_test: bool,
    range_tokens: &dyn Fn(u32, u32) -> u32,
) -> ParsedSource {
    struct ActivePyFn {
        name: String,
        start_line: u32,
        base_indent: i32,
        code_lines: u32,
        is_test: bool,
    }

    let mut code_lines = 0u32;
    let mut clean_lines = Vec::with_capacity(raw_lines.len());
    let mut test_identifiers = HashSet::new();
    let mut raw_imports = Vec::new();
    let mut functions = Vec::new();
    let mut has_inline_tests = whole_file_is_test;

    let mut in_triple: Option<&'static str> = None;
    let mut paren_depth = 0i32;
    let mut active_fns: Vec<ActivePyFn> = Vec::new();
    let mut last_code_line = 1u32;
    let mut test_line_ranges: Vec<(u32, u32)> = Vec::new();

    for (idx, raw_line) in raw_lines.iter().enumerate() {
        let line_no = (idx + 1) as u32;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(delim) = in_triple {
            if trimmed.contains(delim) {
                in_triple = None;
            }
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("\"\"\"") {
            if !rest.contains("\"\"\"") {
                in_triple = Some("\"\"\"");
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("'''") {
            if !rest.contains("'''") {
                in_triple = Some("'''");
            }
            continue;
        }

        let indent: i32 = raw_line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .map(|c| if c == '\t' { 4 } else { 1 })
            .sum();

        // 仅当不在括号续行内部时，缩进回退才结束上一函数
        if paren_depth == 0 {
            while let Some(top) = active_fns.last() {
                if indent <= top.base_indent && line_no > top.start_line {
                    let finished = active_fns.pop().expect("checked last");
                    let tokens = range_tokens(finished.start_line, last_code_line);
                    if finished.is_test && !whole_file_is_test {
                        test_line_ranges.push((finished.start_line, last_code_line));
                    }
                    functions.push(ParsedFunction {
                        name: finished.name,
                        start_line: finished.start_line,
                        end_line: last_code_line.max(finished.start_line),
                        tokens,
                        code_lines: finished.code_lines.max(1),
                        is_test: finished.is_test,
                    });
                } else {
                    break;
                }
            }
        }

        code_lines += 1;
        last_code_line = line_no;

        extract_python_imports(trimmed, &mut raw_imports);

        let clean = strip_inline_strings_and_hash(trimmed);
        for ch in clean.chars() {
            match ch {
                '(' | '[' | '{' => paren_depth += 1,
                ')' | ']' | '}' => paren_depth = (paren_depth - 1).max(0),
                _ => {}
            }
        }

        if let Some(name) = detect_python_function_name(&clean) {
            let is_test = whole_file_is_test || name.starts_with("test_");
            if is_test {
                has_inline_tests = true;
            }
            active_fns.push(ActivePyFn {
                name,
                start_line: line_no,
                base_indent: indent,
                code_lines: 1,
                is_test,
            });
        } else {
            for active in &mut active_fns {
                active.code_lines += 1;
            }
        }

        let in_test_region = whole_file_is_test || active_fns.iter().any(|f| f.is_test);
        let normalized = normalize_whitespace(&clean);
        if !normalized.is_empty() {
            clean_lines.push(CleanLine {
                line_no,
                normalized,
                is_test_region: in_test_region,
            });
        }
        if in_test_region {
            collect_identifiers(&clean, &mut test_identifiers);
        }
    }

    while let Some(unfinished) = active_fns.pop() {
        let end_line = last_code_line.max(unfinished.start_line);
        let tokens = range_tokens(unfinished.start_line, end_line);
        if unfinished.is_test && !whole_file_is_test {
            test_line_ranges.push((unfinished.start_line, end_line));
        }
        functions.push(ParsedFunction {
            name: unfinished.name,
            start_line: unfinished.start_line,
            end_line,
            tokens,
            code_lines: unfinished.code_lines.max(1),
            is_test: unfinished.is_test,
        });
    }

    let test_tokens = if whole_file_is_test {
        total_tokens
    } else {
        merged_range_tokens(&test_line_ranges, range_tokens).min(total_tokens)
    };
    let prod_tokens = total_tokens.saturating_sub(test_tokens);

    ParsedSource {
        total_lines,
        code_lines,
        total_tokens,
        prod_tokens,
        functions,
        clean_lines,
        test_identifiers,
        raw_imports,
        has_inline_tests,
    }
}

/// 将多个可能重叠的源码区间合并后求并集 Token（用于大窗口占比与测试区 Token）。
pub fn merged_range_tokens(ranges: &[(u32, u32)], range_tokens: &dyn Fn(u32, u32) -> u32) -> u32 {
    if ranges.is_empty() {
        return 0;
    }
    let mut sorted = ranges.to_vec();
    sorted.sort_unstable_by_key(|&(s, e)| (s, e));
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (s, e) in sorted {
        if let Some(last) = merged.last_mut()
            && s <= last.1.saturating_add(1)
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    merged
        .into_iter()
        .fold(0u32, |acc, (s, e)| acc.saturating_add(range_tokens(s, e)))
}

/// 计算超过阈值的生产函数覆盖 Token 占比（按行区间合并去重，避免嵌套函数重复累加）。
pub fn large_window_token_ratio(
    source: &str,
    prod_functions: &[ParsedFunction],
    threshold_tokens: u32,
) -> f32 {
    if prod_functions.is_empty() {
        return 0.0;
    }
    let raw_lines: Vec<&str> = source.lines().collect();
    let range_tokens = |start_1: u32, end_1: u32| -> u32 {
        let s = (start_1.saturating_sub(1) as usize).min(raw_lines.len());
        let e = (end_1 as usize).min(raw_lines.len());
        if e <= s {
            0
        } else {
            estimate_tokens(&raw_lines[s..e].join("\n"))
        }
    };
    let all_ranges: Vec<(u32, u32)> = prod_functions
        .iter()
        .map(|f| (f.start_line, f.end_line))
        .collect();
    let large_ranges: Vec<(u32, u32)> = prod_functions
        .iter()
        .filter(|f| f.tokens > threshold_tokens)
        .map(|f| (f.start_line, f.end_line))
        .collect();
    let all_tokens = merged_range_tokens(&all_ranges, &range_tokens);
    if all_tokens == 0 {
        return 0.0;
    }
    let large_tokens = merged_range_tokens(&large_ranges, &range_tokens);
    (large_tokens as f32 / all_tokens as f32).clamp(0.0, 1.0)
}

/// 将本文件提取出的原始引用线索解析为工作区内的精确相对路径集合。
pub fn resolve_local_imports(
    source_rel: &str,
    language: CodeLanguage,
    raw_imports: &[RawImport],
    known_files: &HashSet<String>,
) -> Vec<String> {
    let mut resolved = Vec::new();
    let mut seen = HashSet::new();
    let dir = source_rel
        .rfind('/')
        .map(|i| &source_rel[..i])
        .unwrap_or("");

    for imp in raw_imports {
        match imp {
            RawImport::RelativeSpec(spec) => {
                if let Some(target) = resolve_relative_spec(dir, spec, known_files)
                    && target != source_rel
                    && seen.insert(target.clone())
                {
                    resolved.push(target);
                }
            }
            RawImport::RustModulePath(path) if language == CodeLanguage::Rust => {
                for target in resolve_rust_module_path(source_rel, dir, path, known_files) {
                    if target != source_rel && seen.insert(target.clone()) {
                        resolved.push(target);
                    }
                }
            }
            RawImport::PythonModule(module) if language == CodeLanguage::Python => {
                let rel_base = module.replace('.', "/");
                for cand in [format!("{rel_base}.py"), format!("{rel_base}/__init__.py")] {
                    if known_files.contains(&cand)
                        && cand != source_rel
                        && seen.insert(cand.clone())
                    {
                        resolved.push(cand);
                    }
                }
            }
            _ => {}
        }
    }
    resolved
}

fn resolve_relative_spec(dir: &str, spec: &str, known_files: &HashSet<String>) -> Option<String> {
    let base = normalize_rel_join(dir, spec)?;
    if known_files.contains(&base) {
        return Some(base);
    }
    // 去掉 TS 常见的 .js 扩展映射回 .ts/.tsx
    let stem = base
        .strip_suffix(".js")
        .or_else(|| base.strip_suffix(".mjs"))
        .unwrap_or(&base);
    for ext in [
        ".ts",
        ".tsx",
        ".mts",
        ".js",
        ".jsx",
        ".mjs",
        ".cjs",
        ".ets",
        ".py",
        "/index.ts",
        "/index.tsx",
        "/index.js",
        "/index.mjs",
        "/__init__.py",
    ] {
        let candidate = format!("{stem}{ext}");
        if known_files.contains(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn resolve_rust_module_path(
    source_rel: &str,
    dir: &str,
    raw: &str,
    known_files: &HashSet<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    let crate_src_root = rust_crate_src_root(source_rel);

    if let Some(mod_name) = raw.strip_prefix("mod:") {
        // `mod foo;` -> `<dir>/<foo>.rs` or `<dir>/<foo>/mod.rs` or `<stem>/<foo>.rs`
        let file_stem_dir = source_rel.strip_suffix(".rs").unwrap_or(source_rel);
        let bases = if source_rel.ends_with("/mod.rs")
            || source_rel.ends_with("/lib.rs")
            || source_rel.ends_with("/main.rs")
            || dir.is_empty()
        {
            vec![dir.to_owned()]
        } else {
            vec![file_stem_dir.to_owned(), dir.to_owned()]
        };
        for base in bases {
            for cand in [
                join_non_empty(&base, &format!("{mod_name}.rs")),
                join_non_empty(&base, &format!("{mod_name}/mod.rs")),
            ] {
                if known_files.contains(&cand) {
                    out.push(cand);
                    return out;
                }
            }
        }
        return out;
    }

    let (base_dir, rest) = if let Some(after) = raw.strip_prefix("crate::") {
        (crate_src_root.to_owned(), after)
    } else if let Some(after) = raw.strip_prefix("super::") {
        // If current file is `src/ui/code_insights.rs`, `super` is `src/ui.rs` or `src/ui/`
        if let Some(parent_rs) = (!dir.is_empty()).then(|| format!("{dir}.rs"))
            && known_files.contains(&parent_rs)
            && after.starts_with('*')
        {
            out.push(parent_rs);
            return out;
        }
        let parent_dir = if source_rel.ends_with("/mod.rs") {
            dir.rfind('/').map(|i| &dir[..i]).unwrap_or("")
        } else {
            dir
        };
        (parent_dir.to_owned(), after)
    } else {
        return out;
    };

    let segs: Vec<&str> = rest
        .split("::")
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "*" && *s != "self")
        .collect();
    // 从最深前缀逐步回退匹配，确保 `crate::ui::code_insights::ColorMetric` 命中 `src/ui/code_insights.rs`
    for len in (1..=segs.len().min(4)).rev() {
        let joined = segs[..len].join("/");
        for cand in [
            join_non_empty(&base_dir, &format!("{joined}.rs")),
            join_non_empty(&base_dir, &format!("{joined}/mod.rs")),
        ] {
            if known_files.contains(&cand) {
                out.push(cand);
                return out;
            }
        }
    }
    out
}

fn rust_crate_src_root(source_rel: &str) -> &str {
    if let Some(pos) = source_rel.find("/src/") {
        &source_rel[..pos + 4]
    } else if source_rel.starts_with("src/") {
        "src"
    } else {
        ""
    }
}

fn join_non_empty(base: &str, tail: &str) -> String {
    if base.is_empty() {
        tail.to_owned()
    } else {
        format!("{base}/{tail}")
    }
}

fn normalize_rel_join(base_dir: &str, rel_spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in rel_spec.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

fn extract_brace_imports(
    trimmed_raw: &str,
    clean: &str,
    language: CodeLanguage,
    out: &mut Vec<RawImport>,
) {
    match language {
        CodeLanguage::Rust => {
            if let Some(rest) = clean
                .strip_prefix("mod ")
                .or_else(|| clean.strip_prefix("pub mod "))
                .or_else(|| clean.strip_prefix("pub(super) mod "))
                .or_else(|| clean.strip_prefix("pub(crate) mod "))
                && let Some(ident) = extract_leading_identifier(rest.trim_start())
                && clean.ends_with(';')
            {
                out.push(RawImport::RustModulePath(format!("mod:{ident}")));
            }
            if let Some(use_idx) = find_standalone_keyword(clean, "use") {
                let after = clean[use_idx + 3..].trim();
                let after = after.trim_end_matches(';').trim();
                if after.starts_with("crate::") || after.starts_with("super::") {
                    expand_rust_use_group(after, out);
                }
            }
        }
        CodeLanguage::TypeScript | CodeLanguage::JavaScript => {
            // `import ... from './foo'` / `export ... from '../bar'` / `require('./baz')`
            for needle in [" from ", "import ", "require("] {
                if let Some(idx) = trimmed_raw.find(needle) {
                    let rest = &trimmed_raw[idx + needle.len()..];
                    if let Some(spec) = extract_first_quoted(rest)
                        && (spec.starts_with("./") || spec.starts_with("../"))
                    {
                        out.push(RawImport::RelativeSpec(spec));
                    }
                }
            }
        }
        _ => {}
    }
}

fn expand_rust_use_group(expr: &str, out: &mut Vec<RawImport>) {
    if let Some(brace_open) = expr.find('{') {
        let prefix = expr[..brace_open].trim().trim_end_matches("::");
        let inside = expr[brace_open + 1..].split('}').next().unwrap_or("");
        for item in inside.split(',') {
            let item = item.trim().split(" as ").next().unwrap_or("").trim();
            if item.is_empty() || item == "self" {
                out.push(RawImport::RustModulePath(prefix.to_owned()));
            } else {
                let item_head = item
                    .split('{')
                    .next()
                    .unwrap_or(item)
                    .trim()
                    .trim_end_matches("::");
                if !item_head.is_empty() {
                    out.push(RawImport::RustModulePath(format!("{prefix}::{item_head}")));
                }
            }
        }
    } else {
        let clean = expr.split(" as ").next().unwrap_or(expr).trim();
        if !clean.is_empty() {
            out.push(RawImport::RustModulePath(clean.to_owned()));
        }
    }
}

fn extract_python_imports(trimmed: &str, out: &mut Vec<RawImport>) {
    if let Some(rest) = trimmed.strip_prefix("from ")
        && let Some(imp_pos) = rest.find(" import ")
    {
        let module = rest[..imp_pos].trim();
        if module.starts_with('.') {
            let dots = module.chars().take_while(|&c| c == '.').count();
            let tail = module[dots..].replace('.', "/");
            let prefix = if dots <= 1 {
                "./".to_owned()
            } else {
                "../".repeat(dots - 1)
            };
            if !tail.is_empty() {
                out.push(RawImport::RelativeSpec(format!("{prefix}{tail}")));
            }
        } else if !module.is_empty() {
            out.push(RawImport::PythonModule(module.to_owned()));
        }
    } else if let Some(rest) = trimmed.strip_prefix("import ") {
        for part in rest.split(',') {
            let m = part.trim().split(" as ").next().unwrap_or("").trim();
            if !m.is_empty() {
                out.push(RawImport::PythonModule(m.to_owned()));
            }
        }
    }
}

fn extract_first_quoted(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\'' || b == b'"' {
            let quote = b;
            let rest = &s[i + 1..];
            let end = rest.find(quote as char)?;
            return Some(rest[..end].to_owned());
        }
    }
    None
}

fn is_rust_cfg_test_attr(clean: &str) -> bool {
    let compact: String = clean.chars().filter(|c| !c.is_whitespace()).collect();
    compact.starts_with("#[cfg(test)]")
        || compact.starts_with("#[cfg(all(test,")
        || compact.starts_with("#[cfg(any(test,")
}

fn is_rust_test_fn_attr(clean: &str) -> bool {
    let compact: String = clean.chars().filter(|c| !c.is_whitespace()).collect();
    compact.starts_with("#[test]")
        || compact.starts_with("#[gpui::test")
        || compact.starts_with("#[tokio::test")
        || compact.starts_with("#[::core::prelude::v1::test]")
        || compact.starts_with("#[core::prelude::v1::test]")
}

fn normalize_whitespace(clean: &str) -> String {
    let mut out = String::with_capacity(clean.len());
    let mut prev_space = true;
    for ch in clean.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

pub fn collect_identifiers(clean: &str, out: &mut HashSet<String>) {
    let bytes = clean.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_char(bytes[i]) {
                i += 1;
            }
            let word = &clean[start..i];
            if word.len() >= 3 {
                out.insert(word.to_owned());
            }
        } else {
            i += 1;
        }
    }
}

pub fn is_generic_symbol_name(name: &str) -> bool {
    name.len() < 4
        || matches!(
            name,
            "new"
                | "run"
                | "init"
                | "main"
                | "render"
                | "update"
                | "default"
                | "from"
                | "into"
                | "open"
                | "close"
                | "save"
                | "load"
                | "read"
                | "write"
                | "parse"
                | "build"
                | "handle"
                | "click"
                | "reset"
                | "clear"
                | "fmt"
                | "drop"
                | "clone"
                | "index"
        )
}

fn strip_inline_strings_and_hash(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' {
            break;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if bytes[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        out.push(if b.is_ascii() { b as char } else { ' ' });
        i += 1;
    }
    out
}

fn match_char_literal(bytes: &[u8], start: usize) -> Option<usize> {
    let rest = bytes.get(start + 1..)?;
    if rest.is_empty() {
        return None;
    }
    if rest[0] == b'\\' {
        let limit = rest.len().min(12);
        for (offset, &ch) in rest[1..limit].iter().enumerate() {
            if ch == b'\'' {
                return Some(start + 2 + offset + 1);
            }
        }
        None
    } else {
        let s = std::str::from_utf8(rest).ok()?;
        let mut chars = s.chars();
        let first = chars.next()?;
        let after = chars.as_str();
        if after.starts_with('\'') {
            Some(start + 1 + first.len_utf8() + 1)
        } else {
            None
        }
    }
}

pub fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn detect_python_function_name(clean: &str) -> Option<String> {
    let rest = clean
        .strip_prefix("def ")
        .or_else(|| clean.strip_prefix("async def "))?;
    extract_leading_identifier(rest.trim_start())
}

fn detect_brace_function_name(clean: &str, language: CodeLanguage) -> Option<String> {
    let trimmed = clean.trim_start();
    match language {
        CodeLanguage::Rust => {
            let pos = find_standalone_keyword(trimmed, "fn")?;
            let after = trimmed[pos + 2..].trim_start();
            extract_leading_identifier(after)
        }
        CodeLanguage::Go => {
            let rest = trimmed.strip_prefix("func ")?.trim_start();
            let after_receiver = if let Some(inner) = rest.strip_prefix('(') {
                let close = inner.find(')')?;
                inner[close + 1..].trim_start()
            } else {
                rest
            };
            extract_leading_identifier(after_receiver)
        }
        CodeLanguage::TypeScript | CodeLanguage::JavaScript => {
            if let Some(pos) = find_standalone_keyword(trimmed, "function") {
                let after = trimmed[pos + 8..]
                    .trim_start()
                    .trim_start_matches('*')
                    .trim_start();
                if let Some(name) = extract_leading_identifier(after) {
                    return Some(name);
                }
            }
            if trimmed.contains("=>")
                && let Some(eq_idx) = trimmed.find('=')
                && &trimmed[eq_idx..eq_idx + 2.min(trimmed.len() - eq_idx)] != "=="
                && &trimmed[eq_idx..eq_idx + 2.min(trimmed.len() - eq_idx)] != "=>"
            {
                let lhs = trimmed[..eq_idx].split(':').next().unwrap_or("").trim_end();
                if let Some(name) = extract_trailing_identifier(lhs)
                    && !is_non_function_keyword(&name)
                {
                    return Some(name);
                }
            }
            detect_c_like_method_signature(trimmed)
        }
        _ => None,
    }
}

fn detect_c_like_method_signature(trimmed: &str) -> Option<String> {
    if trimmed.starts_with('#')
        || trimmed.starts_with("//")
        || trimmed.contains('=')
        || !trimmed.contains('(')
    {
        return None;
    }
    let paren = trimmed.find('(')?;
    let before_paren = trimmed[..paren].trim_end();
    let name = extract_trailing_identifier(before_paren)?;
    if is_non_function_keyword(&name) {
        return None;
    }
    let prefix = before_paren[..before_paren.len() - name.len()].trim();
    if prefix.is_empty() && !trimmed.ends_with('{') {
        return None;
    }
    Some(name)
}

fn find_standalone_keyword(haystack: &str, kw: &str) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let kw_bytes = kw.as_bytes();
    if bytes.len() < kw_bytes.len() {
        return None;
    }
    let mut i = 0;
    while i + kw_bytes.len() <= bytes.len() {
        if &bytes[i..i + kw_bytes.len()] == kw_bytes {
            let prev_ok = i == 0 || !is_ident_char(bytes[i - 1]);
            let next_ok =
                i + kw_bytes.len() == bytes.len() || !is_ident_char(bytes[i + kw_bytes.len()]);
            if prev_ok && next_ok {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn extract_leading_identifier(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut end = 1;
    while end < bytes.len() && is_ident_char(bytes[end]) {
        end += 1;
    }
    let ident = &s[..end];
    (!is_non_function_keyword(ident)).then(|| ident.to_owned())
}

fn extract_trailing_identifier(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !is_ident_char(*bytes.last()?) {
        return None;
    }
    let mut start = bytes.len();
    while start > 0 && is_ident_char(bytes[start - 1]) {
        start -= 1;
    }
    if bytes[start].is_ascii_digit() {
        return None;
    }
    Some(s[start..].to_owned())
}

fn is_non_function_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "else"
            | "for"
            | "while"
            | "loop"
            | "switch"
            | "match"
            | "case"
            | "catch"
            | "return"
            | "sizeof"
            | "typeof"
            | "new"
            | "delete"
            | "throw"
            | "await"
            | "yield"
            | "super"
            | "macro_rules"
    )
}

/// 根据显式引用映射构建反向直接扇入表（file -> 引用它的唯一来源文件集合）。
pub fn build_fan_in_map(
    imports_by_file: &HashMap<String, Vec<String>>,
) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, HashSet<String>> = HashMap::new();
    for (src, targets) in imports_by_file {
        for target in targets {
            map.entry(target.clone()).or_default().insert(src.clone());
        }
    }
    map.into_iter()
        .map(|(k, v)| {
            let mut list: Vec<String> = v.into_iter().collect();
            list.sort();
            (k, list)
        })
        .collect()
}
