use super::{PdfPreview, render_png_bytes};
use anyhow::{Result, ensure};
use std::{path::Path, process::Command, sync::Arc};
use yi_session::i18n::t;

pub fn reveal(path: &Path) -> Result<()> {
    ensure!(
        Command::new("/usr/bin/open")
            .args(["-R", "--"])
            .arg(path)
            .status()?
            .success(),
        "{}",
        t("Finder could not locate the file", "访达无法定位文件")
    );
    Ok(())
}

pub fn open_default(path: &Path) -> Result<()> {
    ensure!(
        Command::new("/usr/bin/open")
            .arg("--")
            .arg(path)
            .status()?
            .success(),
        "{}",
        t("Unable to open file", "无法打开文件")
    );
    Ok(())
}

unsafe extern "C" {
    fn yi_pdf_page(
        bytes: *const u8,
        len: usize,
        index: u32,
        count: *mut u32,
        size: *mut usize,
    ) -> *mut u8;
}

pub(super) fn load_pdf(path: &Path) -> Result<PdfPreview> {
    render(std::fs::read(path)?.into(), 0)
}

pub(crate) fn load_pdf_bytes(bytes: &[u8]) -> Result<PdfPreview> {
    render(bytes.into(), 0)
}

impl PdfPreview {
    pub fn page(self, index: u32) -> Result<Self> {
        render(self.document, index)
    }
}

fn render(document: Arc<[u8]>, index: u32) -> Result<PdfPreview> {
    let mut count = 0;
    let mut size = 0;
    // PDFKit returns a malloc-owned PNG. Release it even if decoding fails.
    let image = unsafe {
        let data = yi_pdf_page(
            document.as_ptr(),
            document.len(),
            index,
            &mut count,
            &mut size,
        );
        ensure!(
            !data.is_null(),
            "{}",
            t(
                "PDF page could not be read or requires a password",
                "PDF 页面无法读取或需要密码"
            )
        );
        let result = render_png_bytes(std::slice::from_raw_parts(data, size));
        libc::free(data.cast());
        result?
    };
    Ok(PdfPreview {
        document,
        index,
        count,
        image,
    })
}
