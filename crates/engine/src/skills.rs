use crate::i18n::t;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::{self, Component, Path, PathBuf, Prefix},
};
#[cfg(windows)]
use std::{
    fs::OpenOptions,
    mem::{offset_of, size_of},
    os::windows::{ffi::OsStrExt, fs::MetadataExt, fs::OpenOptionsExt, io::AsRawHandle},
};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_LIST_DIRECTORY, FILE_RENAME_INFO, FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo,
    FileRenameInfo, GetFileInformationByHandle, SetFileInformationByHandle,
};

pub const TOOL_GROUPS: &[(&str, &str)] = &[
    ("workspace", "Workbench"),
    ("session", "Session"),
    ("bot", "Bot"),
    ("group", "Group"),
    ("schedule", "Schedule"),
    ("memory", "Memory"),
];

pub fn tool_group_label(id: &str) -> &'static str {
    match id {
        "workspace" => t("Workbench", "工作台"),
        "session" => t("Session", "会话"),
        "bot" => t("Bot", "Bot"),
        "group" => t("Group", "群聊"),
        "schedule" => t("Schedule", "定时任务"),
        "memory" => t("Memory", "记忆"),
        _ => "",
    }
}

const SKILL_FILE: &str = "SKILL.md";
const BUILT_INS: &[(&str, &str)] = &[
    ("yi-code", include_str!("../../../skills/yi-code/SKILL.md")),
    (
        "yi-advisor",
        include_str!("../../../skills/yi-advisor/SKILL.md"),
    ),
    (
        "yi-committee",
        include_str!("../../../skills/yi-committee/SKILL.md"),
    ),
    (
        "yi-handoff",
        include_str!("../../../skills/yi-handoff/SKILL.md"),
    ),
    (
        "yi-code-review",
        include_str!("../../../skills/yi-code-review/SKILL.md"),
    ),
    (
        "yi-orchestration",
        include_str!("../../../skills/yi-orchestration/SKILL.md"),
    ),
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
}

pub fn list(dir: &Path) -> Result<Vec<Skill>> {
    let mut skills = BUILT_INS
        .iter()
        .map(|&(name, text)| parse_named(name, text))
        .collect::<Result<Vec<_>>>()?;
    let Some(root) = Directory::open(&dir.join("skills"), false)? else {
        skills.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        return Ok(skills);
    };
    for entry in fs::read_dir(&root.path)?.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if validate_name(name).is_err() || built_in(name).is_some() {
            continue;
        }
        if let Ok((skill, _)) = load_user_skill(&root, name) {
            skills.push(skill);
        }
    }
    skills.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    Ok(skills)
}

pub fn read(dir: &Path, name: &str) -> Result<String> {
    validate_name(name)?;
    if let Some(text) = built_in(name) {
        return Ok(text.to_owned());
    }
    let root = Directory::open(&dir.join("skills"), false)?
        .with_context(|| crate::tf!("Skill not installed: {name}", "未安装技能 {name}"))?;
    load_user_skill(&root, name).map(|(_, text)| text)
}

pub fn install(dir: &Path, source: &Path) -> Result<Skill> {
    let source = path::absolute(source)?;
    let text = read_source(&source)?;
    let skill = parse(&text).with_context(|| {
        crate::tf!(
            "Invalid skill source: {}",
            "技能来源无效 {}",
            source.display()
        )
    })?;
    ensure!(
        built_in(&skill.name).is_none(),
        crate::tf!(
            "Built-in skill cannot be overwritten: {}",
            "内置技能不可被覆盖 {}",
            skill.name
        )
    );

    let root = Directory::open(&dir.join("skills"), true)?
        .context(t("Failed to create skills directory", "无法创建技能目录"))?;
    let staged = tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(&root.path)?;
    {
        #[cfg(windows)]
        let staging_handle = open_directory(staged.path(), DELETE)?;
        let mut output = File::create_new(staged.path().join(SKILL_FILE))?;
        output.write_all(text.as_bytes())?;
        output.sync_all()?;
        drop(output);
        #[cfg(windows)]
        let result = rename_new(&staging_handle, &root.path.join(&skill.name));
        #[cfg(unix)]
        let result = rename_new(staged.path(), &root.path.join(&skill.name));
        result.with_context(|| {
            crate::tf!(
                "Failed to install skill {}; destination must not exist",
                "无法安装技能 {}，目标须为空缺",
                skill.name
            )
        })?;
    }
    let _ = staged.keep();
    Ok(skill)
}

pub fn export(dir: &Path, name: &str, destination: &Path) -> Result<()> {
    let text = read(dir, name)?;
    let (parent, file_name) = file_location(destination)?;
    ensure!(
        ends_in(destination, file_name),
        t(
            "Export path must end with a file name",
            "导出路径须以文件名结尾"
        )
    );
    let mut staged = tempfile::NamedTempFile::new_in(&parent.path)?;
    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;
    staged
        .persist_noclobber(parent.path.join(file_name))
        .with_context(|| {
            crate::tf!(
                "Failed to export skill to {}; destination must not exist",
                "无法导出技能至 {}，目标须为空缺",
                destination.display()
            )
        })?;
    Ok(())
}

pub fn remove(dir: &Path, name: &str) -> Result<()> {
    validate_name(name)?;
    ensure!(
        built_in(name).is_none(),
        crate::tf!(
            "Built-in skill cannot be removed: {name}",
            "不可卸载内置技能 {name}"
        )
    );
    let root = Directory::open(&dir.join("skills"), false)?
        .with_context(|| crate::tf!("Skill not installed: {name}", "未安装技能 {name}"))?;
    let skill_dir = root.path.join(name);
    let removed = root.path.join(format!(".removed-{}", uuid::Uuid::new_v4()));
    {
        #[cfg(windows)]
        let skill_handle = open_directory(&skill_dir, DELETE)?;
        #[cfg(unix)]
        let _handle = open_directory(&skill_dir, 0)?;
        // 内容损坏的单文件技能也可以卸载。
        open_regular_file(&single_skill_file(&skill_dir)?, 0)?;
        #[cfg(windows)]
        let result = rename_new(&skill_handle, &removed);
        #[cfg(unix)]
        let result = rename_new(&skill_dir, &removed);
        result
            .with_context(|| crate::tf!("Failed to remove skill {name}", "无法卸载技能 {name}"))?;
    }
    let cleanup = || -> Result<()> {
        #[cfg(unix)]
        fs::remove_file(single_skill_file(&removed)?)?;
        #[cfg(windows)]
        {
            let _removed_handle = open_directory(&removed, 0)?;
            let file = open_regular_file(&single_skill_file(&removed)?, DELETE)?;
            let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
            // 删除已校验的文件句柄对应的文件，避免重新按路径打开。
            if unsafe {
                SetFileInformationByHandle(
                    file.as_raw_handle(),
                    FileDispositionInfo,
                    (&raw const disposition).cast(),
                    size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            } == 0
            {
                return Err(io::Error::last_os_error().into());
            }
        }
        fs::remove_dir(&removed)?;
        Ok(())
    };
    cleanup().with_context(|| {
        crate::tf!(
            "Skill removed, but failed to clean up directory {}",
            "技能已卸载，清理目录失败 {}",
            removed.display()
        )
    })
}

fn read_source(source: &Path) -> Result<String> {
    if source.file_name().is_none() {
        let source = Directory::open(source, false)?.context(t(
            "Skill source directory does not exist",
            "技能来源目录不存在",
        ))?;
        return read_regular_file(&single_skill_file(&source.path)?);
    }
    let (parent, source_name) = file_location(source)?;
    let path = parent.path.join(source_name);
    let metadata = fs::symlink_metadata(&path).with_context(|| {
        crate::tf!(
            "Failed to read skill source {}",
            "无法读取技能来源 {}",
            path.display()
        )
    })?;
    ensure!(
        plain(&metadata),
        crate::tf!(
            "Skill source cannot be a link: {}",
            "技能来源是链接 {}",
            path.display()
        )
    );
    if metadata.is_dir() {
        let _source_handle = open_directory(&path, 0)?;
        return read_regular_file(&single_skill_file(&path)?);
    }
    ensure!(
        ends_in(source, source_name),
        t(
            "Skill file path must end with a file name",
            "技能文件路径须以文件名结尾"
        )
    );
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md")),
        crate::tf!(
            "Skill source must be a .md file or a directory containing only {SKILL_FILE}",
            "技能来源须为 .md 文件或仅含 {SKILL_FILE} 的目录"
        )
    );
    read_regular_file(&path)
}

fn built_in(name: &str) -> Option<&'static str> {
    BUILT_INS
        .iter()
        .find(|&&(key, _)| key == name)
        .map(|&(_, text)| text)
}

fn parse(text: &str) -> Result<Skill> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let yaml = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
        .context(t(
            "Missing YAML frontmatter opening delimiter",
            "缺少 YAML frontmatter 起始分隔线",
        ))?;
    let mut end = 0;
    for line in yaml.split_inclusive('\n') {
        if matches!(line, "---\n" | "---\r\n" | "---") {
            let mut options = serde_saphyr::Options::default();
            options.no_schema = true;
            options.strict_booleans = true;
            let skill: Skill =
                serde_saphyr::from_str_with_options(&yaml[..end], options).context(t(
                    "Invalid skill YAML frontmatter",
                    "技能 YAML frontmatter 无效",
                ))?;
            validate_name(&skill.name)?;
            ensure!(
                !skill.description.trim().is_empty() && skill.description.chars().count() <= 1024,
                t(
                    "Skill description must be 1 to 1024 characters",
                    "技能描述需要 1 至 1024 个字符"
                )
            );
            return Ok(skill);
        }
        end += line.len();
    }
    anyhow::bail!(t(
        "Missing YAML frontmatter closing delimiter",
        "缺少 YAML frontmatter 结束分隔线"
    ))
}

fn parse_named(name: &str, text: &str) -> Result<Skill> {
    let skill = parse(text)?;
    ensure!(
        skill.name == name,
        crate::tf!(
            "Skill name does not match directory; expected {name}",
            "技能名称与目录不符，预期为 {name}"
        )
    );
    Ok(skill)
}

fn validate_name(name: &str) -> Result<()> {
    let reserved = matches!(name, "con" | "prn" | "aux" | "nul")
        || matches!(
            name.as_bytes(),
            [b'c', b'o', b'm', b'0'..=b'9'] | [b'l', b'p', b't', b'0'..=b'9']
        );
    ensure!(
        (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            && !name.starts_with('-')
            && !name.ends_with('-')
            && !name.contains("--")
            && !reserved,
        crate::tf!("Invalid skill name {name:?}", "无效的技能名称 {name:?}")
    );
    Ok(())
}

fn load_user_skill(root: &Directory, name: &str) -> Result<(Skill, String)> {
    let path = root.path.join(name);
    let _handle = open_directory(&path, 0)?;
    let text = read_regular_file(&single_skill_file(&path)?)?;
    let skill = parse_named(name, &text).with_context(|| {
        crate::tf!(
            "Installed skill is invalid: {name}",
            "已安装的技能无效 {name}"
        )
    })?;
    Ok((skill, text))
}

fn single_skill_file(directory: &Path) -> Result<PathBuf> {
    let mut entries = fs::read_dir(directory)?;
    let first = entries.next().transpose()?.context(t(
        "Skill directory is missing SKILL.md",
        "技能目录缺少 SKILL.md",
    ))?;
    ensure!(
        first.file_name() == SKILL_FILE && entries.next().transpose()?.is_none(),
        crate::tf!(
            "Skill directory must contain only {SKILL_FILE} with no attachments or scripts: {}",
            "技能目录须只含 {SKILL_FILE}，且不能包含附件或脚本 {}",
            directory.display()
        )
    );
    Ok(first.path())
}

fn file_location(path: &Path) -> Result<(Directory, &OsStr)> {
    let file_name = path.file_name().context(t(
        "A file or skill directory name is required",
        "需要指定文件或技能目录名称",
    ))?;
    check_component(file_name)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let directory = Directory::open(parent, false)?.with_context(|| {
        crate::tf!(
            "Directory does not exist: {}",
            "目录不存在 {}",
            parent.display()
        )
    })?;
    Ok((directory, file_name))
}

fn ends_in(path: &Path, name: &OsStr) -> bool {
    path.as_os_str()
        .as_encoded_bytes()
        .ends_with(name.as_encoded_bytes())
}

#[cfg(windows)]
fn plain(metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

#[cfg(windows)]
fn open_directory(path: &Path, extra_access: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | extra_access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_dir() || !plain(&metadata) {
        return Err(io::Error::other(crate::tf!(
            "A regular directory is required: {}",
            "需要普通目录 {}",
            path.display()
        )));
    }
    Ok(file)
}

#[cfg(windows)]
fn open_regular_file(path: &Path, extra_access: u32) -> Result<File> {
    let file = OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | extra_access)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .with_context(|| {
            crate::tf!(
                "Failed to open skill file {}",
                "无法打开技能文件 {}",
                path.display()
            )
        })?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && plain(&metadata),
        crate::tf!(
            "A regular skill file is required: {}",
            "需要普通技能文件 {}",
            path.display()
        )
    );
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // Windows 按已打开的句柄查询硬链接数。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error()).context(t(
            "Failed to check hard links on skill file",
            "无法检查技能文件的硬链接",
        ));
    }
    ensure!(
        info.nNumberOfLinks == 1,
        crate::tf!(
            "Skill file cannot be a hard link: {}",
            "技能文件不能是硬链接 {}",
            path.display()
        )
    );
    Ok(file)
}

#[cfg(unix)]
fn plain(metadata: &Metadata) -> bool {
    !metadata.is_symlink()
}

#[cfg(unix)]
fn open_directory(path: &Path, _: u32) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(unix)]
fn open_regular_file(path: &Path, _: u32) -> Result<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        crate::tf!(
            "A regular skill file is required: {}",
            "需要普通技能文件 {}",
            path.display()
        )
    );
    Ok(file)
}

#[cfg(target_os = "macos")]
fn rename_new(directory: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::CString;
    let from = CString::new(directory.as_os_str().as_encoded_bytes())?;
    let to = CString::new(destination.as_os_str().as_encoded_bytes())?;
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn read_regular_file(path: &Path) -> Result<String> {
    let mut text = String::new();
    open_regular_file(path, 0)?
        .read_to_string(&mut text)
        .with_context(|| {
            crate::tf!(
                "Failed to read UTF-8 skill file {}",
                "无法读取 UTF-8 技能文件 {}",
                path.display()
            )
        })?;
    Ok(text)
}

fn check_component(name: &OsStr) -> Result<()> {
    let bytes = name.as_encoded_bytes();
    ensure!(
        !matches!(bytes.last(), Some(b'.' | b' '))
            && !bytes.iter().any(|&byte| byte < b' '
                || matches!(
                    byte,
                    b':' | b'/' | b'\\' | b'<' | b'>' | b'"' | b'|' | b'?' | b'*'
                )),
        crate::tf!(
            "Invalid Windows path component {name:?}",
            "无效的 Windows 路径成分 {name:?}"
        )
    );
    Ok(())
}

struct Directory {
    path: PathBuf,
    // 保持祖先目录打开且不共享删除权限，防止操作期间被换成链接。
    _handles: Vec<File>,
}

impl Directory {
    fn open(path: &Path, create: bool) -> Result<Option<Self>> {
        let absolute = path::absolute(path)?;
        // macOS 系统临时目录经 /var 或 /tmp 进入 /private，只展开系统根下的固定别名。
        #[cfg(target_os = "macos")]
        let absolute = if absolute.starts_with("/var") || absolute.starts_with("/tmp") {
            Path::new("/private").join(absolute.strip_prefix("/")?)
        } else {
            absolute
        };
        let mut current = PathBuf::new();
        let mut handles = Vec::new();
        for component in absolute.components() {
            current.push(component);
            match component {
                Component::Prefix(prefix) => {
                    ensure!(
                        matches!(
                            prefix.kind(),
                            Prefix::Disk(_)
                                | Prefix::VerbatimDisk(_)
                                | Prefix::UNC(..)
                                | Prefix::VerbatimUNC(..)
                        ),
                        crate::tf!(
                            "A standard Windows path is required: {}",
                            "需要普通的 Windows 路径 {}",
                            path.display()
                        )
                    );
                    continue;
                }
                Component::RootDir => {}
                Component::Normal(name) => check_component(name)?,
                _ => anyhow::bail!(crate::tf!(
                    "Invalid directory path {}",
                    "无效的目录路径 {}",
                    path.display()
                )),
            }
            let result = match open_directory(&current, 0) {
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && create
                        && matches!(component, Component::Normal(_)) =>
                {
                    match fs::create_dir(&current) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(error) => {
                            return Err(error).with_context(|| {
                                crate::tf!(
                                    "Failed to create directory {}",
                                    "无法创建目录 {}",
                                    current.display()
                                )
                            });
                        }
                    }
                    open_directory(&current, 0)
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound && !create => {
                    return Ok(None);
                }
                result => result,
            };
            handles.push(result.with_context(|| {
                crate::tf!(
                    "Failed to open directory {}",
                    "无法打开目录 {}",
                    current.display()
                )
            })?);
        }
        Ok(Some(Self {
            path: fs::canonicalize(current)?,
            _handles: handles,
        }))
    }
}

#[cfg(windows)]
fn rename_new(directory: &File, destination: &Path) -> io::Result<()> {
    let name: Vec<_> = destination.as_os_str().encode_wide().collect();
    let name_bytes = name.len() * size_of::<u16>();
    let bytes = size_of::<FILE_RENAME_INFO>() + name_bytes;
    let mut buffer = vec![0usize; bytes.div_ceil(size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // Windows 要求结构体和 UTF-16 文件名位于同一缓冲区。零值表示使用绝对路径并禁止覆盖。
    let result = unsafe {
        (*info).FileNameLength = name_bytes as u32;
        buffer
            .as_mut_ptr()
            .cast::<u8>()
            .add(offset_of!(FILE_RENAME_INFO, FileName))
            .cast::<u16>()
            .copy_from_nonoverlapping(name.as_ptr(), name.len());
        SetFileInformationByHandle(
            directory.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            bytes as u32,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCUMENT: &str = "\u{feff}---\r\nname: sample-skill\r\ndescription: >-\r\n  第一行\r\n  第二行\r\nmetadata: {author: 测试}\r\n---\r\n\r\n# 技能\r\n---\r\n";

    #[test]
    fn built_ins_are_available_and_cannot_be_overridden() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let skills = list(dir)?;
        assert_eq!(
            skills
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>(),
            [
                "yi-advisor",
                "yi-code",
                "yi-code-review",
                "yi-committee",
                "yi-handoff",
                "yi-orchestration"
            ]
        );
        assert!(!dir.join("skills").exists());

        let (name, text) = BUILT_INS[0];
        let shadow = dir.join("skills").join(name);
        fs::create_dir_all(&shadow)?;
        let custom = "---\nname: yi-code\ndescription: 自定义\n---\n";
        let source = shadow.join(SKILL_FILE);
        fs::write(&source, custom)?;
        assert_eq!(read(dir, name)?, text);
        assert_eq!(list(dir)?.len(), BUILT_INS.len());
        assert!(install(dir, &source).is_err());
        assert!(remove(dir, name).is_err());
        assert_eq!(fs::read_to_string(source)?, custom);
        let destination = dir.join("built-in.md");
        export(dir, name, &destination)?;
        assert_eq!(fs::read_to_string(destination)?, text);
        Ok(())
    }

    #[test]
    fn install_export_remove_and_reinstall_keep_the_original_bytes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("data");
        let package = temp.path().join("package");
        fs::create_dir(&package)?;
        fs::write(package.join(SKILL_FILE), DOCUMENT)?;
        let skill = install(&dir, &package)?;
        assert_eq!(skill.name, "sample-skill");
        assert_eq!(skill.description, "第一行 第二行");
        assert_eq!(read(&dir, &skill.name)?, DOCUMENT);
        assert_eq!(list(&dir)?[0].name, skill.name);

        let changed = temp.path().join("changed.md");
        fs::write(&changed, DOCUMENT.replace("第一行", "已修改"))?;
        assert!(install(&dir, &changed).is_err());
        assert_eq!(read(&dir, &skill.name)?, DOCUMENT);
        assert_eq!(fs::read_dir(dir.join("skills"))?.count(), 1);

        let destination = temp.path().join("shared.MD");
        fs::write(&destination, "已有文件")?;
        assert!(export(&dir, &skill.name, &destination).is_err());
        assert_eq!(fs::read_to_string(&destination)?, "已有文件");
        fs::remove_file(&destination)?;
        export(&dir, &skill.name, &destination)?;
        assert_eq!(fs::read(&destination)?, DOCUMENT.as_bytes());

        remove(&dir, &skill.name)?;
        assert_eq!(fs::read_dir(dir.join("skills"))?.count(), 0);
        assert!(read(&dir, &skill.name).is_err());
        assert_eq!(install(&dir, &destination)?.name, skill.name);
        Ok(())
    }

    #[test]
    fn corrupt_entries_are_skipped_and_attachments_are_preserved() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let root = dir.join("skills");
        for (name, text) in [
            ("broken", "---\nname: [\n---\n"),
            ("mismatch", DOCUMENT),
            ("attached", DOCUMENT),
        ] {
            let entry = root.join(name);
            fs::create_dir_all(&entry)?;
            fs::write(entry.join(SKILL_FILE), text)?;
        }
        fs::write(root.join("regular-file"), DOCUMENT)?;
        fs::create_dir(root.join("empty"))?;
        let package = root.join("attached");
        let attachment = package.join(".support");
        fs::write(&attachment, "附属内容")?;
        assert!(install(dir, &package).is_err());
        let occupied = root.join("sample-skill");
        fs::create_dir(&occupied)?;
        assert!(install(dir, &root.join("mismatch")).is_err());
        assert_eq!(fs::read_dir(occupied)?.count(), 0);
        assert_eq!(list(dir)?.len(), BUILT_INS.len());
        assert!(read(dir, "mismatch").is_err());
        assert!(remove(dir, "attached").is_err());
        assert!(export(dir, "attached", &dir.join("shared.md")).is_err());
        assert_eq!(fs::read_to_string(attachment)?, "附属内容");
        remove(dir, "broken")?;
        assert!(!root.join("broken").exists());
        Ok(())
    }

    #[test]
    fn invalid_names_and_frontmatter_are_rejected_before_install() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let source = dir.join("input.md");
        for name in [
            "../escape",
            "a\\b",
            "D:root",
            "nul",
            "com1",
            "-bad",
            "bad--name",
            "YI-CODE",
            "x.",
        ] {
            assert!(read(dir, name).is_err());
            assert!(remove(dir, name).is_err());
            fs::write(
                &source,
                format!("---\nname: '{name}'\ndescription: 示例\n---\n"),
            )?;
            assert!(install(dir, &source).is_err(), "{name}");
        }
        for text in [
            "name: example\ndescription: 示例\n---\n",
            "---\nname: example\ndescription: 示例\n",
            "---\nname: example\n---\n",
            "---\nname: example\ndescription: ' '\n---\n",
            "---\nname: example\ndescription: true\n---\n",
            "---\nname: example\nname: second\ndescription: 示例\n---\n",
        ] {
            fs::write(&source, text)?;
            assert!(install(dir, &source).is_err(), "{text}");
        }
        assert!(!dir.join("skills").exists());
        Ok(())
    }

    #[test]
    fn links_cannot_import_or_expose_external_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let original = dir.join("original.md");
        fs::write(&original, DOCUMENT)?;
        let skill_dir = dir.join("skills").join("sample-skill");
        fs::create_dir_all(&skill_dir)?;
        let installed = skill_dir.join(SKILL_FILE);
        fs::hard_link(&original, &installed)?;
        assert!(install(dir, &original).is_err());
        assert!(read(dir, "sample-skill").is_err());
        assert!(remove(dir, "sample-skill").is_err());
        assert_eq!(list(dir)?.len(), BUILT_INS.len());
        assert_eq!(fs::read_to_string(&original)?, DOCUMENT);

        let destination = dir.join("existing.md");
        fs::hard_link(&original, &destination)?;
        assert!(export(dir, "yi-code", &destination).is_err());
        assert_eq!(fs::read_to_string(&destination)?, DOCUMENT);

        let linked_dir = dir.join("linked-dir");
        #[cfg(windows)]
        let link = std::os::windows::fs::symlink_dir(dir, &linked_dir);
        #[cfg(unix)]
        let link = std::os::unix::fs::symlink(dir, &linked_dir);
        match link {
            Ok(()) => {
                assert!(list(&linked_dir).is_err());
                assert!(install(dir, &linked_dir.join("original.md")).is_err());
                assert!(export(dir, "yi-code", &linked_dir.join("unsafe.md")).is_err());
                #[cfg(windows)]
                fs::remove_dir(linked_dir)?;
                #[cfg(unix)]
                fs::remove_file(linked_dir)?;
            }
            // Windows 仅在有符号链接权限或开启开发者模式时允许创建。
            #[cfg(windows)]
            Err(error) if error.raw_os_error() == Some(1314) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    #[test]
    fn concurrent_installs_never_replace_the_winner() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let first = dir.join("first.md");
        let second = dir.join("second.md");
        let changed = DOCUMENT.replace("第一行", "已修改");
        fs::write(&first, DOCUMENT)?;
        fs::write(&second, &changed)?;
        let (left, right) = std::thread::scope(|scope| {
            let left = scope.spawn(|| install(dir, &first));
            let right = scope.spawn(|| install(dir, &second));
            (left.join().unwrap(), right.join().unwrap())
        });
        assert_ne!(left.is_ok(), right.is_ok(), "{left:?} / {right:?}");
        assert_eq!(
            read(dir, "sample-skill")?,
            if left.is_ok() { DOCUMENT } else { &changed }
        );
        assert_eq!(fs::read_dir(dir.join("skills"))?.count(), 1);
        Ok(())
    }
}
