use super::transport::Channel;
use super::*;
use crate::attachment::{MAX_FILE_BYTES, check_count, open_file, prepare_file};
use std::{ffi::OsStr, fs::File, io::Cursor};

const CHUNK_BYTES: usize = 256 * 1024;
const _: () = assert!(CHUNK_BYTES.div_ceil(3) * 4 + 2 <= MAX_PACKET);

pub(super) struct Upload {
    files: Vec<(String, u64, File)>,
}

impl Upload {
    pub(super) fn open(paths: Vec<PathBuf>) -> Result<Self> {
        check_count(paths.len())?;
        let files = paths
            .iter()
            .map(|path| {
                let (name, file, size) = open_file(path)?;
                Ok((name.to_string_lossy().into_owned(), size, file))
            })
            .collect::<Result<_>>()?;
        Ok(Self { files })
    }

    pub(super) fn files(&self) -> Vec<(String, u64)> {
        self.files
            .iter()
            .map(|(name, size, _)| (name.clone(), *size))
            .collect()
    }

    /// 按清单顺序发送文件。上传出错时，调用方须关闭通道。
    pub(super) async fn send(self, channel: &mut Channel) -> Result<()> {
        if self.files.is_empty() {
            return Ok(());
        }
        let mut chunk = vec![0; CHUNK_BYTES];
        for (_, size, file) in self.files {
            let mut file = tokio::fs::File::from_std(file);
            let mut remaining = size as usize;
            loop {
                let length = remaining.min(CHUNK_BYTES);
                file.read_exact(&mut chunk[..length]).await?;
                remaining -= length;
                if remaining == 0 {
                    ensure!(
                        file.read(&mut [0]).await? == 0,
                        t("Upload file length changed", "上传文件长度已变化")
                    );
                }
                let packet = Value::String(URL_SAFE_NO_PAD.encode(&chunk[..length]));
                channel.send(&packet).await?;
                if remaining == 0 {
                    break;
                }
            }
        }
        Ok(())
    }
}

/// 完整接收后才写入命令的附件字段。上传出错时，调用方须关闭通道。
pub(super) async fn receive(
    dir: &Path,
    channel: &mut Channel,
    command: &mut Command,
    files: Vec<(String, u64)>,
) -> Result<Vec<tempfile::TempDir>> {
    let Some(message) = upload_message(command, &files)? else {
        return Ok(Vec::new());
    };

    let directory = dir.join("attachments");
    let mut attachments = Default::default();
    let mut staged = Vec::new();
    for (name, size) in files {
        let size = size as usize;
        let mut bytes = Vec::with_capacity(size);
        // Each file has at least one chunk, including an empty chunk for a zero-length file.
        loop {
            append_chunk(&mut bytes, size, &channel.recv().await?)?;
            if bytes.len() == size {
                break;
            }
        }
        let directory = directory.clone();
        tokio::task::spawn_blocking(move || {
            prepare_file(OsStr::new(&name), Cursor::new(bytes), &directory)
        })
        .await??
        .stage(&mut attachments, &mut staged);
    }
    message.attachments = attachments;
    Ok(staged)
}

fn upload_message<'a>(
    command: &'a mut Command,
    files: &[(String, u64)],
) -> Result<Option<&'a mut SessionMessage>> {
    let message = match command {
        Command::Session {
            action: Session::New { message, .. } | Session::Send { message, .. },
        } => message,
        _ if files.is_empty() => return Ok(None),
        _ => bail!(t(
            "This command does not accept uploaded files",
            "此命令不接受上传文件"
        )),
    };
    ensure!(
        message.attachments.is_empty(),
        t("Attachments must be uploaded", "附件必须通过上传发送")
    );
    check_count(files.len())?;
    ensure!(
        files.iter().all(|(_, size)| *size <= MAX_FILE_BYTES),
        t("File exceeds 20 MiB", "文件超过 20 MiB")
    );
    Ok(Some(message.as_mut()))
}

fn append_chunk(bytes: &mut Vec<u8>, size: usize, packet: &Value) -> Result<()> {
    let invalid = t("Invalid upload chunk", "上传分块无效");
    let encoded = packet.as_str().context(invalid)?;
    let remaining = size - bytes.len();
    let limit = remaining.min(CHUNK_BYTES);
    ensure!(encoded.len() <= (limit * 4).div_ceil(3), invalid);
    let chunk = URL_SAFE_NO_PAD.decode(encoded)?;
    ensure!(
        chunk.len() <= limit && (remaining == 0 || !chunk.is_empty()),
        invalid
    );
    bytes.extend_from_slice(&chunk);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_upload_preserves_chinese_filename() {
        let dir = tempfile::tempdir().unwrap();
        let name = "说明.txt";
        let path = dir.path().join(name);
        let content = "短文件".as_bytes();
        std::fs::write(&path, content).unwrap();
        let upload = Upload::open(vec![path]).unwrap();
        assert_eq!(upload.files(), vec![(name.into(), content.len() as u64)]);

        let mut bytes = Vec::new();
        append_chunk(
            &mut bytes,
            content.len(),
            &Value::String(URL_SAFE_NO_PAD.encode(content)),
        )
        .unwrap();
        let mut attachments = Default::default();
        let mut staged = Vec::new();
        prepare_file(OsStr::new(name), Cursor::new(bytes), dir.path())
            .unwrap()
            .stage(&mut attachments, &mut staged);
        assert_eq!(attachments.files[0].name, name);
        assert_eq!(std::fs::read(staged[0].path().join(name)).unwrap(), content);
    }

    #[test]
    fn upload_chunks_respect_file_boundaries() {
        let mut bytes = Vec::new();
        append_chunk(&mut bytes, 0, &json!("")).unwrap();
        assert!(append_chunk(&mut bytes, 1, &json!("")).is_err());
        assert!(append_chunk(&mut bytes, 1, &json!("!_")).is_err());
        assert!(append_chunk(&mut bytes, 1, &json!("AAE")).is_err());

        let size = CHUNK_BYTES + 1;
        let first = vec![42; CHUNK_BYTES];
        let mut oversized = first.clone();
        oversized.push(0);
        assert!(append_chunk(&mut bytes, size, &json!(URL_SAFE_NO_PAD.encode(oversized))).is_err());
        append_chunk(&mut bytes, size, &json!(URL_SAFE_NO_PAD.encode(&first))).unwrap();
        assert_eq!(bytes, first);
        append_chunk(&mut bytes, size, &json!("AA")).unwrap();
        assert_eq!(bytes.len(), size);
        assert_eq!(bytes[CHUNK_BYTES], 0);
    }

    #[test]
    fn upload_rejects_invalid_command_metadata() {
        let mut command = Command::Status;
        assert!(upload_message(&mut command, &[]).unwrap().is_none());
        assert!(upload_message(&mut command, &[("a.txt".into(), 1)]).is_err());

        let mut command = Command::Session {
            action: Session::Send {
                id: String::new(),
                message: Default::default(),
                notify: false,
                batch: None,
            },
        };
        assert!(upload_message(&mut command, &[("a.txt".into(), MAX_FILE_BYTES + 1)]).is_err());
        assert!(upload_message(&mut command, &vec![("a.txt".into(), 0); 9]).is_err());
        upload_message(&mut command, &[])
            .unwrap()
            .unwrap()
            .attachments
            .files
            .push(yi_session::attachment::FileAttachment {
                name: "a.txt".into(),
                uri: "file:///a.txt".into(),
            });
        assert!(upload_message(&mut command, &[]).is_err());
    }
}
