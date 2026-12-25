use regex::Regex;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Cursor, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use tar::EntryType;
use walkdir::WalkDir;

#[derive(Debug, Clone, Default)]
pub struct TarExtractReport {
    pub files_extracted: usize,
    pub dirs_created: usize,
    pub skipped_entries: Vec<String>,
    pub warnings: Vec<String>,
}

/// Safe tar extraction matching upstream Python `tarfile.data_filter` semantics:
/// - Rejects absolute paths and `..` traversal
/// - Clears setuid/setgid/sticky and group/other write bits
/// - Drops device nodes and FIFOs
/// - Drops symlinks with absolute targets or targets escaping `dest`
pub fn extract_tar_data_filtered(bytes: &[u8], dest: &Path) -> anyhow::Result<TarExtractReport> {
    fs::create_dir_all(dest)?;
    let dest_canon = fs::canonicalize(dest)?;
    let mut archive = tar::Archive::new(Cursor::new(bytes));
    let mut report = TarExtractReport::default();

    for entry in archive.entries()? {
        let mut entry = entry?;
        let etype = entry.header().entry_type();
        let raw_path = entry.path()?.into_owned();

        // Reject absolute or parent-escaping member paths
        if raw_path.is_absolute()
            || raw_path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            report
                .warnings
                .push(format!("skipped unsafe path: {}", raw_path.display()));
            report
                .skipped_entries
                .push(raw_path.to_string_lossy().to_string());
            continue;
        }

        let target = dest_canon.join(&raw_path);
        match etype {
            EntryType::Block | EntryType::Char | EntryType::Fifo => {
                report.warnings.push(format!(
                    "skipped special entry {:?}: {}",
                    etype,
                    raw_path.display()
                ));
                report
                    .skipped_entries
                    .push(raw_path.to_string_lossy().to_string());
            }
            EntryType::Symlink => {
                let link_target = match entry.link_name()? {
                    Some(l) => l.into_owned(),
                    None => continue,
                };
                if link_target.is_absolute() || symlink_escapes(&dest_canon, &target, &link_target)
                {
                    report.warnings.push(format!(
                        "skipped escaping symlink: {} -> {}",
                        raw_path.display(),
                        link_target.display()
                    ));
                    report
                        .skipped_entries
                        .push(raw_path.to_string_lossy().to_string());
                    continue;
                }
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let _ = fs::remove_file(&target);
                std::os::unix::fs::symlink(&link_target, &target)?;
                report.files_extracted += 1;
            }
            EntryType::Directory => {
                fs::create_dir_all(&target)?;
                let mode = sanitize_mode(entry.header().mode().unwrap_or(0o755), true);
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
                report.dirs_created += 1;
            }
            EntryType::Regular | EntryType::GNULongName => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf)?;
                fs::write(&target, buf)?;
                let mode = sanitize_mode(entry.header().mode().unwrap_or(0o644), false);
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
                report.files_extracted += 1;
            }
            _ => {
                report
                    .skipped_entries
                    .push(raw_path.to_string_lossy().to_string());
            }
        }
    }
    Ok(report)
}

/// Clear setuid (0o4000), setgid (0o2000), sticky (0o1000), group-write (0o020), other-write (0o002).
pub fn sanitize_mode(mode: u32, is_dir: bool) -> u32 {
    let stripped = mode & 0o0755;
    if is_dir {
        stripped | 0o700
    } else {
        stripped
    }
}

fn symlink_escapes(root_canon: &Path, link_path: &Path, target: &Path) -> bool {
    let base = link_path.parent().unwrap_or(root_canon);
    let combined = normalize_lexical(&base.join(target));
    !combined.starts_with(root_canon)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Remove symlinks inside `root` whose targets are absolute or escape `root`.
pub fn remove_escaping_symlinks(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let root_canon = fs::canonicalize(root)?;
    let mut removed = Vec::new();
    for entry in WalkDir::new(&root_canon).follow_links(false) {
        let entry = entry?;
        if entry.path_is_symlink() {
            let link_target = fs::read_link(entry.path())?;
            if link_target.is_absolute() || symlink_escapes(&root_canon, entry.path(), &link_target)
            {
                let _ = fs::remove_file(entry.path());
                removed.push(entry.path().to_path_buf());
            }
        }
    }
    Ok(removed)
}

/// Compute a deterministic SHA-256 directory digest (matching Harbor lockfiles).
pub fn compute_dir_digest(dir: &Path) -> anyhow::Result<String> {
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for entry in WalkDir::new(dir).follow_links(false) {
        let entry = entry?;
        if entry.file_type().is_file() {
            let rel = entry
                .path()
                .strip_prefix(dir)?
                .to_string_lossy()
                .replace('\\', "/");
            entries.push((rel, entry.path().to_path_buf()));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    for (rel, path) in entries {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        let mut f = fs::File::open(path)?;
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        hasher.update(b"\0");
    }
    Ok(hex::encode(hasher.finalize()))
}

static SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(sk-[a-z0-9_-]{16,}|ghp_[a-z0-9]{20,}|AKIA[0-9A-Z]{16}|Bearer\s+[a-zA-Z0-9._\-]{16,})")
        .expect("valid regex")
});

pub fn redact_secrets(input: &str) -> String {
    SECRET_RE.replace_all(input, "[REDACTED]").to_string()
}

pub fn is_sensitive_env_key(key: &str) -> bool {
    let u = key.to_ascii_uppercase();
    u.contains("API_KEY")
        || u.contains("SECRET")
        || u.contains("TOKEN")
        || u.contains("PASSWORD")
        || u.contains("CREDENTIAL")
}
