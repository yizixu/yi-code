use super::*;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Serialize, Deserialize)]
pub struct HelperResult {
    pub slug: String,
    pub messages: Vec<Value>,
    pub replies: HashMap<Uuid, Value>,
}

impl HelperResult {
    fn file_name(slug: &str) -> Result<String> {
        ensure!(
            slug.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
            "{}",
            t("Invalid helper chat ID", "无效的协助会话 ID")
        );
        Ok(format!("{slug}.json"))
    }

    pub fn load(root: &Path, slug: &str) -> Result<Self> {
        let path = root
            .join("library/helper-results")
            .join(Self::file_name(slug)?);
        command::read_json(&path).context(t(
            "Failed to read archived helper result",
            "无法读取已归档的协助结果",
        ))
    }

    pub fn modified_at(root: &Path, slug: &str) -> Option<chrono::DateTime<chrono::Local>> {
        let path = root
            .join("library/helper-results")
            .join(Self::file_name(slug).ok()?);
        let modified = fs::metadata(path).ok()?.modified().ok()?;
        Some(chrono::DateTime::<chrono::Local>::from(modified))
    }

    pub fn remove(root: &Path, slug: &str) -> Result<()> {
        let path = root
            .join("library/helper-results")
            .join(Self::file_name(slug)?);
        if path.try_exists()? {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

impl Store {
    pub(super) fn save_archive(
        &mut self,
        library: Library,
        results: &[HelperResult],
    ) -> Result<()> {
        if results.is_empty() {
            return self.save(library);
        }
        let dir = self.dir.join("helper-results");
        fs::create_dir_all(&dir).context(t(
            "Failed to create helper results directory",
            "无法创建协助结果目录",
        ))?;
        let mut written = Vec::new();
        let saved = results
            .iter()
            .try_for_each(|result| -> Result<()> {
                let name = HelperResult::file_name(&result.slug)?;
                save_json(&dir, &name, result)
                    .context(t("Failed to save helper result", "无法保存协助结果"))?;
                written.push(dir.join(name));
                Ok(())
            })
            .and_then(|()| self.save(library));
        if saved.is_err() {
            for path in written {
                let _ = fs::remove_file(path);
            }
        }
        saved
    }
}
