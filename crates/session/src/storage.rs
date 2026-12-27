use anyhow::{Context, Result};
use serde::Serialize;
use std::{io::Write, path::Path};

pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let data = std::fs::read(path)?;
    serde_json::from_slice(&data)
        .with_context(|| crate::tf!("Failed to read {}", "无法读取 {}", path.display()))
}

pub fn save_json(dir: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    save_json_with_sync(dir, name, value, true)
}

pub fn save_json_with_sync(
    dir: &Path,
    name: &str,
    value: &impl Serialize,
    sync: bool,
) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    if sync {
        file.as_file().sync_all()?;
    }
    file.persist(dir.join(name))?;
    Ok(())
}
