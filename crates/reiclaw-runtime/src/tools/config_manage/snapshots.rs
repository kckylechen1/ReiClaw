//! Private snapshots belong to the runtime installation, never to a workspace.
use super::{Config, IO_ERROR, Result};
use serde_json::{Value, json};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const CAP: usize = 8;
const MISSING: &str = "snapshot_not_found";

fn directory(data: &Path, create: bool) -> Result<PathBuf> {
    let mut dir = data.to_owned();
    if create && !data.exists() {
        fs::create_dir_all(data).map_err(|_| IO_ERROR)?;
    }
    for part in ["state", "config-backups"] {
        dir.push(part);
        if create {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            if let Err(e) = builder.create(&dir)
                && e.kind() != ErrorKind::AlreadyExists
            {
                return Err(IO_ERROR);
            }
        }
        match dir.symlink_metadata() {
            Ok(m) if m.is_dir() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if part == "config-backups" && m.permissions().mode() & 0o077 != 0 {
                        return Err("unsafe_backup_directory");
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(MISSING),
            _ => return Err(IO_ERROR),
        }
    }
    Ok(dir)
}

struct Snapshot {
    id: String,
    timestamp: i64,
    size: u64,
}

fn inventory(dir: &Path) -> Result<Vec<Snapshot>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(|_| IO_ERROR)? {
        let entry = entry.map_err(|_| IO_ERROR)?;
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "toml") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some((time, nonce)) = id.split_once('-') else {
            continue;
        };
        let Ok(timestamp) = time.parse::<i64>() else {
            continue;
        };
        if time.len() != 19 || nonce.len() != 32 || !nonce.bytes().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let meta = path.symlink_metadata().map_err(|_| IO_ERROR)?;
        if meta.is_file() {
            entries.push(Snapshot {
                id: id.to_owned(),
                timestamp,
                size: meta.len(),
            });
        }
    }
    entries.sort_by_key(|s| std::cmp::Reverse(s.timestamp));
    Ok(entries)
}

pub(super) fn list(data: &Path) -> Result<Value> {
    let entries = match directory(data, false) {
        Err(MISSING) => Vec::new(),
        Err(e) => return Err(e),
        Ok(dir) => inventory(&dir)?,
    };
    let rows = entries
        .into_iter()
        .map(|entry| {
            json!({
                "snapshot_id":entry.id,"timestamp_ns":entry.timestamp,"size_bytes":entry.size
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({"snapshots":rows}))
}

pub(super) fn load(data: &Path, id: Option<&str>) -> Result<String> {
    let dir = directory(data, false)?;
    // Only open enumerated regular files. Never construct a path from input.
    let entry = inventory(&dir)?
        .into_iter()
        .find(|s| id.is_none_or(|id| s.id == id))
        .ok_or(MISSING)?;
    fs::read_to_string(dir.join(format!("{}.toml", entry.id))).map_err(|_| IO_ERROR)
}

fn staged(parent: &Path, contents: &str) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(parent).map_err(|_| IO_ERROR)?;
    file.write_all(contents.as_bytes())
        .and_then(|()| file.as_file().sync_all())
        .map_err(|_| IO_ERROR)?;
    Ok(file)
}

// save_dirty also creates config.toml.bak and may fall back to a full save
// on a missing file. Render in isolation, then verify the actual diff before
// publishing. No secrets or generated secret-store keys escape this directory.
pub(super) async fn render(config: &mut Config, original: &str, file: &Path) -> Result<String> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = builder
        .tempdir_in(file.parent().ok_or(IO_ERROR)?)
        .map_err(|_| IO_ERROR)?;
    config.config_path = dir.path().join("config.toml");
    fs::write(&config.config_path, original).map_err(|_| IO_ERROR)?;
    config
        .save_dirty()
        .await
        .map_err(|_| "persistence_failed")?;
    fs::read_to_string(&config.config_path).map_err(|_| IO_ERROR)
}

pub(super) fn publish(
    root: &Config,
    original: &str,
    replacement: &str,
    paths: &[String],
) -> Result<String> {
    let file = &root.config_path;
    let dir = directory(&root.data_dir, true)?;
    let prior = inventory(&dir)?;
    let timestamp = jiff::Timestamp::now().as_nanosecond();
    let id = format!("{timestamp:019}-{}", uuid::Uuid::new_v4().simple());
    let metadata = json!({"snapshot_id":id,"timestamp_ns":timestamp,"changed_paths":paths});
    let next = staged(file.parent().ok_or(IO_ERROR)?, replacement)?;
    let backup = staged(&dir, original)?;
    staged(&dir, &metadata.to_string())?
        .persist_noclobber(dir.join(format!("{id}.json")))
        .map_err(|_| IO_ERROR)?;
    backup
        .persist_noclobber(dir.join(format!("{id}.toml")))
        .map_err(|_| IO_ERROR)?;
    for old in prior.iter().skip(CAP - 1) {
        for ext in ["toml", "json"] {
            if let Err(e) = fs::remove_file(dir.join(format!("{}.{ext}", old.id)))
                && e.kind() != ErrorKind::NotFound
            {
                return Err(IO_ERROR);
            }
        }
    }
    if !file.symlink_metadata().is_ok_and(|m| m.is_file())
        || fs::read_to_string(file).map_err(|_| IO_ERROR)? != original
    {
        return Err("config_changed_externally");
    }
    next.persist(file).map_err(|_| IO_ERROR)?;
    Ok(id)
}
