#[cfg(windows)]
pub use tokio::net::windows::named_pipe::{
    NamedPipeClient as ClientStream, NamedPipeServer as ServerStream,
};
#[cfg(unix)]
pub use tokio::net::{UnixStream as ClientStream, UnixStream as ServerStream};

pub fn endpoint(name: &str) -> String {
    #[cfg(windows)]
    return format!(r"\\.\pipe\yi-code-{name}");
    #[cfg(unix)]
    format!("/tmp/yi-code-{}/{name}", unsafe { libc::geteuid() })
}

pub async fn connect(name: &str) -> std::io::Result<ClientStream> {
    #[cfg(windows)]
    return tokio::net::windows::named_pipe::ClientOptions::new().open(name);
    #[cfg(unix)]
    ClientStream::connect(name).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::ConnectionRefused {
            std::io::ErrorKind::NotFound.into()
        } else {
            error
        }
    })
}

pub struct Listener {
    path: String,
    #[cfg(windows)]
    server: ServerStream,
    #[cfg(unix)]
    server: tokio::net::UnixListener,
}

impl Listener {
    pub fn bind(path: &str) -> anyhow::Result<Self> {
        #[cfg(windows)]
        let server = super::make_pipe(path, true)?;
        #[cfg(unix)]
        let server = {
            use std::{
                fs,
                os::unix::fs::{DirBuilderExt, MetadataExt},
            };
            let dir = std::path::Path::new(path).parent().unwrap();
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
            let meta = fs::symlink_metadata(dir)?;
            anyhow::ensure!(
                meta.is_dir()
                    && meta.uid() == unsafe { libc::geteuid() }
                    && meta.mode() & 0o077 == 0,
                crate::i18n::t("Invalid local IPC directory", "无效的本地通信目录")
            );
            // 工作台持有独占租约，后台工作进程使用独立 UUID。清理异常退出遗留的套接字。
            if std::path::Path::new(path).exists() {
                fs::remove_file(path)?;
            }
            tokio::net::UnixListener::bind(path)?
        };
        Ok(Self {
            path: path.into(),
            server,
        })
    }

    pub async fn accept(&mut self) -> anyhow::Result<ServerStream> {
        #[cfg(windows)]
        {
            self.server.connect().await?;
            let next = super::make_pipe(&self.path, false)?;
            Ok(std::mem::replace(&mut self.server, next))
        }
        #[cfg(unix)]
        Ok(self.server.accept().await?.0)
    }
}

#[cfg(unix)]
impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
