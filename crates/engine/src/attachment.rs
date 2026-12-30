use crate::i18n::t;
use anyhow::{Context as _, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageFormat, ImageReader, Limits, imageops::FilterType};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufReader, Cursor, Seek, Write},
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use url::Url;
use yi_session::attachment::{Attachments, FileAttachment, ImageAttachment};

const MAX_ATTACHMENTS: usize = 8;
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_IMAGE_EDGE: u32 = 2048;

/// 文件副本随临时目录一起交给调用方，投递成功后再保留。
pub(crate) fn stage_paths(
    paths: &[PathBuf],
    directory: &Path,
) -> Result<(Attachments, Vec<TempDir>)> {
    check_count(paths.len())?;
    let mut attachments = Attachments::default();
    let mut staged = Vec::new();
    for path in paths {
        prepare_path(path, directory)?.stage(&mut attachments, &mut staged);
    }
    Ok((attachments, staged))
}

pub fn check_count(count: usize) -> Result<()> {
    ensure!(
        count <= MAX_ATTACHMENTS,
        "{}",
        crate::tf!(
            "Up to {MAX_ATTACHMENTS} attachments can be added per message",
            "每条消息最多添加 {MAX_ATTACHMENTS} 个附件"
        )
    );
    Ok(())
}

/// 桌面草稿直接使用解码后的像素做预览，并持有临时目录直到消息保存。
pub enum PreparedAttachment {
    Image(ImageAttachment, DynamicImage),
    File(FileAttachment, TempDir),
}

impl PreparedAttachment {
    pub(crate) fn stage(self, attachments: &mut Attachments, staged: &mut Vec<TempDir>) {
        match self {
            Self::Image(image, _) => attachments.images.push(image),
            Self::File(file, dir) => {
                attachments.files.push(file);
                staged.push(dir);
            }
        }
    }
}

pub fn prepare_path(path: &Path, directory: &Path) -> Result<PreparedAttachment> {
    open_file(path)
        .and_then(|(filename, file, _)| prepare_file(filename, BufReader::new(file), directory))
        .with_context(|| {
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            crate::tf!("Failed to add \"{name}\"", "无法添加「{name}」")
        })
}

pub(crate) fn open_file(path: &Path) -> Result<(&OsStr, File, u64)> {
    ensure!(
        path.is_file(),
        "{}",
        t("Please select a file", "请选择文件")
    );
    let filename = path
        .file_name()
        .context(t("Failed to get file name", "无法获得文件名"))?;
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    ensure!(
        size <= MAX_FILE_BYTES,
        "{}",
        t("File exceeds 20 MiB", "文件超过 20 MiB")
    );

    Ok((filename, file, size))
}

pub(crate) fn prepare_file(
    filename: &OsStr,
    reader: impl io::BufRead + Seek,
    directory: &Path,
) -> Result<PreparedAttachment> {
    ensure!(
        Path::new(filename).file_name() == Some(filename)
            && (!cfg!(windows) || !filename.as_encoded_bytes().contains(&b':')),
        t("Invalid attachment file name", "附件文件名无效")
    );
    let name = filename.to_string_lossy().into_owned();
    if let Some(format) = ImageFormat::from_path(Path::new(filename))
        .ok()
        .filter(|format| {
            matches!(
                format,
                ImageFormat::Png
                    | ImageFormat::Jpeg
                    | ImageFormat::WebP
                    | ImageFormat::Gif
                    | ImageFormat::Bmp
                    | ImageFormat::Tiff
                    | ImageFormat::Ico
            )
        })
    {
        return prepare_image(name, decode(reader, format)?);
    }

    std::fs::create_dir_all(directory)?;
    let dir = tempfile::tempdir_in(directory)?;
    let destination = dir.path().join(filename);
    let mut output = File::create_new(&destination)?;
    let size = io::copy(&mut reader.take(MAX_FILE_BYTES + 1), &mut output)?;
    ensure!(
        size <= MAX_FILE_BYTES,
        "{}",
        t("File exceeds 20 MiB", "文件超过 20 MiB")
    );
    output.flush()?;
    let path = dunce::canonicalize(destination)?;
    let uri = Url::from_file_path(path).map_err(|_| {
        anyhow!(
            "{}",
            t("Failed to generate attachment link", "无法生成附件链接")
        )
    })?;
    Ok(PreparedAttachment::File(
        FileAttachment {
            name,
            uri: uri.into(),
        },
        dir,
    ))
}

pub fn prepare_image(name: String, image: DynamicImage) -> Result<PreparedAttachment> {
    let image = resize_image(image);
    let mut png = Cursor::new(Vec::new());
    image
        .write_to(&mut png, ImageFormat::Png)
        .context(t("Failed to encode PNG image", "无法编码 PNG 图片"))?;
    Ok(PreparedAttachment::Image(
        ImageAttachment {
            name,
            mime_type: "image/png".into(),
            data: STANDARD.encode(png.get_ref()),
            width: image.width(),
            height: image.height(),
        },
        image,
    ))
}

pub fn resize_image(image: DynamicImage) -> DynamicImage {
    if image.width() > MAX_IMAGE_EDGE || image.height() > MAX_IMAGE_EDGE {
        image.resize(MAX_IMAGE_EDGE, MAX_IMAGE_EDGE, FilterType::CatmullRom)
    } else {
        image
    }
}

pub fn image_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(512 * 1024 * 1024);
    limits
}

pub fn decode<R: io::BufRead + io::Seek>(reader: R, format: ImageFormat) -> Result<DynamicImage> {
    let mut reader = ImageReader::with_format(reader, format);
    reader.limits(image_limits());
    Ok(reader.decode()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn imports_a_file_snapshot_and_an_inline_png() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("attachments");
        let file = root.path().join("说明 [版本#1].txt");
        let image = root.path().join("截图.bmp");
        fs::write(&file, "原始内容").unwrap();
        DynamicImage::new_rgb8(4096, 8).save(&image).unwrap();

        let (attachments, _staged) = stage_paths(&[file.clone(), image], &directory).unwrap();
        assert!(attachments.contexts.is_empty());
        let [attachment] = attachments.files.as_slice() else {
            panic!("应有一个文件附件");
        };
        assert_eq!(attachment.name, "说明 [版本#1].txt");
        assert!(attachment.uri.contains("%23"));
        let copy = Url::parse(&attachment.uri).unwrap().to_file_path().unwrap();
        assert!(copy.starts_with(dunce::canonicalize(directory).unwrap()));
        fs::write(file, "新内容").unwrap();
        assert_eq!(fs::read_to_string(copy).unwrap(), "原始内容");

        let [image] = attachments.images.as_slice() else {
            panic!("应有一个图片附件");
        };
        assert_eq!(image.name, "截图.bmp");
        assert_eq!(image.mime_type, "image/png");
        assert_eq!((image.width, image.height), (2048, 4));
        let bytes = STANDARD.decode(&image.data).unwrap();
        let png = image::load_from_memory_with_format(&bytes, ImageFormat::Png).unwrap();
        assert_eq!((png.width(), png.height()), (2048, 4));
    }

    #[test]
    fn failed_batch_removes_staged_files() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("attachments");
        let file = root.path().join("报告.txt");
        let image = root.path().join("损坏.png");
        fs::write(&file, "报告").unwrap();
        fs::write(&image, "无效图片").unwrap();
        let Err(error) = stage_paths(&[file, image], &directory) else {
            panic!("应拒绝损坏的图片");
        };
        assert!(error.to_string().contains("损坏.png"));
        assert!(fs::read_dir(directory).unwrap().next().is_none());
    }

    #[test]
    fn enforces_count_before_opening_files() {
        let root = tempfile::tempdir().unwrap();
        let (empty, _) = stage_paths(&[], root.path()).unwrap();
        assert!(empty.files.is_empty() && empty.images.is_empty() && empty.contexts.is_empty());

        let image = root.path().join("图.png");
        DynamicImage::new_rgb8(2, 1).save(&image).unwrap();
        let mut paths = vec![image; 8];
        assert_eq!(stage_paths(&paths, root.path()).unwrap().0.images.len(), 8);
        paths.insert(0, root.path().join("不存在.txt"));
        let Err(error) = stage_paths(&paths, root.path()) else {
            panic!("应拒绝超过数量限制的附件");
        };
        assert_eq!(
            error.to_string(),
            "Up to 8 attachments can be added per message"
        );
    }

    #[test]
    fn rejects_directories_and_oversized_files_and_images() {
        let root = tempfile::tempdir().unwrap();
        assert!(stage_paths(&[root.path().to_owned()], root.path()).is_err());
        let file = root.path().join("大文件.txt");
        File::create(&file)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        let Err(error) = stage_paths(&[file], root.path()) else {
            panic!("应拒绝超过大小限制的文件");
        };
        assert_eq!(error.root_cause().to_string(), "File exceeds 20 MiB");

        let image = root.path().join("过宽.png");
        DynamicImage::new_rgb8(16_385, 1).save(&image).unwrap();
        assert!(stage_paths(&[image], root.path()).is_err());
    }
}
