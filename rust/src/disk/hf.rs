// Copyright (c) 2026 SONBEAT. All rights reserved. Kleaner License, see LICENSE.
//! HuggingFace Hub cache accounting: resolve `models--*` symlinks to real `hub/blobs/*` files,
//! detect unreferenced orphan blobs, and prune exclusive blobs safely on deletion.
use super::rules::is_mount_or_link;
use super::scan::attrs;
use crate::util::{disk_bytes, fmt_size, tr, trf};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};

/// Virtual suffix appended to `<hub>/blobs` so orphan-blob rows can never be passed to `rmtree()`.
pub const ORPHAN_SUFFIX: &str = "#orphans";

/// Grace window before an unreferenced file in `hub/blobs/` is treated as orphaned,
/// avoiding races with an in-progress `huggingface_hub` download whose symlink is not created yet.
pub const ORPHAN_GRACE_SECS: f64 = 3600.0;

const REPO_PREFIXES: [&str; 3] = ["models--", "datasets--", "spaces--"];

#[derive(Debug, Clone)]
pub struct ModelEntry {
    pub path: String,
    pub display_name: String,
    pub unique_size: u64,
    pub exclusive_size: u64,
    pub shared_size: u64,
    pub last_used: f64,
    pub stale: bool,
    pub idle_days: i64,
}

#[derive(Debug, Clone)]
pub struct HubReport {
    pub models: Vec<ModelEntry>,
    pub orphan_path: String,
    pub orphan_size: u64,
    pub orphan_count: usize,
    pub orphan_last_used: f64,
    pub orphan_stale: bool,
    pub orphan_idle_days: i64,
}

struct RepoScan {
    own_bytes: u64,
    /// Newest timestamp across the repo's own files and symlinks (excludes shared blobs).
    own_last_used: f64,
    blobs: HashSet<PathBuf>,
}

fn secs(t: std::io::Result<SystemTime>) -> f64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64())
}

fn now_secs() -> f64 {
    secs(Ok(SystemTime::now()))
}

fn is_repo_name(name: &str) -> bool {
    REPO_PREFIXES.iter().any(|p| name.starts_with(p) && name.len() > p.len())
}

/// Convert `models--org--name` → `org/name`, `datasets--a--b` → `a/b (datasets)` (matching `quick/paths.rs`).
pub fn pretty_repo_name(name: &str) -> String {
    match name.split_once("--") {
        Some((kind, rest)) => rest.replace("--", "/") + &if kind == "models" { String::new() } else { format!(" ({kind})") },
        None => name.to_string(),
    }
}

/// True when `path` points to a `.cache/huggingface` root directory (cross-platform separators).
pub fn is_hf_root(path: &str) -> bool {
    let n = path.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    n.ends_with("\\.cache\\huggingface")
}

/// True when `path` is a `<...>.cache/huggingface/hub/{models,datasets,spaces}--*` directory.
pub fn is_hf_model_dir(path: &str) -> bool {
    let p = Path::new(path);
    let Some(name) = p.file_name().and_then(|x| x.to_str()) else { return false };
    if !is_repo_name(name) {
        return false;
    }
    let Some(hub) = p.parent() else { return false };
    let Some(hub_name) = hub.file_name().and_then(|x| x.to_str()) else { return false };
    if !hub_name.eq_ignore_ascii_case("hub") {
        return false;
    }
    hub.parent().is_some_and(|hf| is_hf_root(&hf.to_string_lossy()))
}

/// True if `path` has the structural form `<...>.cache/huggingface/hub/blobs#orphans` (no disk check).
fn has_orphan_shape(path: &str) -> Option<PathBuf> {
    let raw = path.strip_suffix(ORPHAN_SUFFIX)?;
    let blobs = Path::new(raw);
    if blobs.file_name().and_then(|x| x.to_str()).is_none_or(|n| !n.eq_ignore_ascii_case("blobs")) {
        return None;
    }
    let hub = blobs.parent()?;
    if hub.file_name().and_then(|x| x.to_str()).is_none_or(|n| !n.eq_ignore_ascii_case("hub")) {
        return None;
    }
    let hf = hub.parent()?;
    is_hf_root(&hf.to_string_lossy()).then(|| hub.to_path_buf())
}

/// Virtual suggestion path representing only unreferenced orphan files inside `<hub>/blobs`.
pub fn orphan_path(hub: &Path) -> String {
    format!("{}{ORPHAN_SUFFIX}", hub.join("blobs").to_string_lossy())
}

/// Return a verified real `hub/blobs` directory (rejecting symlinks and mount points).
fn verified_blobs_dir(hub: &Path) -> Option<PathBuf> {
    let hub_s = hub.to_string_lossy();
    let hub_md = fs::symlink_metadata(hub).ok()?;
    if !hub_md.is_dir() || hub_md.is_symlink() || is_mount_or_link(&hub_s) {
        return None;
    }
    let blobs = hub.join("blobs");
    let blobs_s = blobs.to_string_lossy();
    let md = fs::symlink_metadata(&blobs).ok()?;
    if !md.is_dir() || md.is_symlink() || is_mount_or_link(&blobs_s) {
        return None;
    }
    fs::canonicalize(&blobs).ok()
}

/// If `path` is a valid HuggingFace orphan pseudo-path whose real `hub` and `hub/blobs` are
/// non-symlink, non-mount directories, return its real `hub` directory.
pub fn parse_orphan_path(path: &str) -> Option<PathBuf> {
    let hub = has_orphan_shape(path)?;
    verified_blobs_dir(&hub)?;
    Some(hub)
}

/// Strip `#orphans` only for structurally valid HuggingFace orphan pseudo-paths.
pub fn display_path(path: &str) -> &str {
    if has_orphan_shape(path).is_some() {
        path.strip_suffix(ORPHAN_SUFFIX).unwrap_or(path)
    } else {
        path
    }
}

/// Resolve a symlink inside a repo directory to a canonical regular file strictly inside `canon_blobs`.
/// In strict mode (used during deletion), any unexpected I/O error returns `Err` so callers fail closed.
fn resolve_blob(link: &Path, canon_blobs: &Path, strict: bool) -> Result<Option<PathBuf>, String> {
    let target = match fs::read_link(link) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) if strict => return Err(format!("read_link {}: {e}", link.display())),
        Err(_) => return Ok(None),
    };
    let joined = if target.is_absolute() {
        target
    } else {
        let Some(parent) = link.parent() else { return Ok(None) };
        parent.join(target)
    };
    let canon = match fs::canonicalize(&joined) {
        Ok(c) => c,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) if strict => return Err(format!("canonicalize {}: {e}", joined.display())),
        Err(_) => return Ok(None),
    };
    if !canon.starts_with(canon_blobs) {
        return Ok(None);
    }
    let md = match fs::metadata(&canon) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) if strict => return Err(format!("metadata {}: {e}", canon.display())),
        Err(_) => return Ok(None),
    };
    Ok(md.is_file().then_some(canon))
}

/// Walk a single `models--*` / `datasets--*` / `spaces--*` directory without following directory symlinks
/// or Windows reparse points. In strict mode, unreadable directories/symlinks abort with `Err`.
fn scan_repo_dir(repo_dir: &Path, canon_blobs: Option<&Path>, strict: bool) -> Result<RepoScan, String> {
    let mut own_bytes = 0u64;
    let mut own_last_used = 0.0f64;
    let mut blobs = HashSet::new();
    let mut stack = vec![repo_dir.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let rd = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) if strict => return Err(format!("read_dir {}: {e}", dir.display())),
            Err(_) => continue,
        };
        for item in rd {
            let e = match item {
                Ok(e) => e,
                Err(e) if strict => return Err(format!("dir_entry {}: {e}", dir.display())),
                Err(_) => continue,
            };
            let p = e.path();
            let ft = match e.file_type() {
                Ok(ft) => ft,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) if strict => return Err(format!("file_type {}: {e}", p.display())),
                Err(_) => continue,
            };
            if ft.is_symlink() {
                if let Ok(md) = fs::symlink_metadata(&p) {
                    own_last_used = own_last_used.max(secs(md.accessed())).max(secs(md.modified()));
                }
                if let Some(cb) = canon_blobs {
                    if let Some(blob) = resolve_blob(&p, cb, strict)? {
                        blobs.insert(blob);
                    }
                }
            } else if ft.is_dir() {
                if let Ok(md) = fs::symlink_metadata(&p) {
                    if attrs(&md) & 0x400 == 0 {
                        stack.push(p);
                    }
                } else if strict {
                    return Err(format!("symlink_metadata {}", p.display()));
                }
            } else if ft.is_file() {
                if let Ok(md) = e.metadata() {
                    own_bytes += disk_bytes(&md);
                    own_last_used = own_last_used.max(secs(md.accessed())).max(secs(md.modified()));
                }
            }
        }
    }
    Ok(RepoScan { own_bytes, own_last_used, blobs })
}

/// Fail-closed collection of all canonical blob files referenced by any repo dir under `hub`.
/// Returns `Err` if `hub` / `hub/blobs` is missing/unsafe or any sibling repo cannot be read completely.
pub fn collect_referenced_blobs(hub: &Path) -> Result<HashSet<PathBuf>, String> {
    let Some(canon_blobs) = verified_blobs_dir(hub) else {
        return Err(format!("unsafe or missing blobs dir under {}", hub.display()));
    };
    let rd = fs::read_dir(hub).map_err(|e| format!("read_dir {}: {e}", hub.display()))?;
    let mut referenced = HashSet::new();
    for item in rd {
        let e = item.map_err(|e| format!("dir_entry {}: {e}", hub.display()))?;
        let name = e.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if !is_repo_name(name_str) {
            continue;
        }
        let ft = match e.file_type() {
            Ok(ft) => ft,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("file_type {}: {err}", e.path().display())),
        };
        if ft.is_dir() && !ft.is_symlink() {
            let scanned = scan_repo_dir(&e.path(), Some(&canon_blobs), true)?;
            referenced.extend(scanned.blobs);
        }
    }
    Ok(referenced)
}

fn is_hardlinked_file(md: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        md.nlink() > 1
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        false
    }
}

/// True when a file inside `hub/blobs/` is a `.refs` sidecar whose base blob is still referenced.
fn is_active_refs_sidecar(path: &Path, canon_blobs: &Path, referenced: &HashSet<PathBuf>) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    let Some(base_name) = name.strip_suffix(".refs") else { return false };
    let base = canon_blobs.join(base_name);
    let Ok(canon_base) = fs::canonicalize(&base) else { return false };
    referenced.contains(&canon_base)
}

fn blob_last_used(blobs: &HashSet<PathBuf>) -> f64 {
    let mut newest = 0.0f64;
    for b in blobs {
        if let Ok(md) = fs::metadata(b) {
            newest = newest.max(secs(md.accessed())).max(secs(md.modified()));
        }
    }
    newest
}

fn idle_info(last_used: f64, now: f64, stale_days: i64) -> (bool, i64) {
    if last_used <= 0.0 {
        return (false, 0);
    }
    let days = ((now - last_used) / 86400.0).max(0.0) as i64;
    (days >= stale_days, days)
}

/// Scan `<hf_root>/hub` into per-repo entries and an unreferenced orphan-blobs summary.
/// Returns `None` if `<hf_root>/hub` does not exist so callers can fall back to the generic rule.
pub fn scan_hub(hf_root: &str, stale_days: i64) -> Option<HubReport> {
    scan_hub_at(hf_root, stale_days, now_secs(), ORPHAN_GRACE_SECS)
}

pub fn scan_hub_at(hf_root: &str, stale_days: i64, now: f64, grace_secs: f64) -> Option<HubReport> {
    let hub = Path::new(hf_root).join("hub");
    let hub_md = fs::symlink_metadata(&hub).ok()?;
    if !hub_md.is_dir() || hub_md.is_symlink() || is_mount_or_link(&hub.to_string_lossy()) {
        return None;
    }
    let canon_blobs = verified_blobs_dir(&hub);
    let rd = fs::read_dir(&hub).ok()?;

    let mut raw_models = Vec::new();
    let mut blob_ref_count: HashMap<PathBuf, usize> = HashMap::new();
    let mut blob_size: HashMap<PathBuf, u64> = HashMap::new();
    let mut scan_incomplete = false;

    for item in rd {
        let Ok(e) = item else {
            scan_incomplete = true;
            continue;
        };
        let name = e.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if !is_repo_name(name_str) {
            continue;
        }
        let Ok(ft) = e.file_type() else {
            scan_incomplete = true;
            continue;
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let path = e.path();
        let Ok(rs) = scan_repo_dir(&path, canon_blobs.as_deref(), true) else {
            scan_incomplete = true;
            continue;
        };
        for b in &rs.blobs {
            *blob_ref_count.entry(b.clone()).or_default() += 1;
            blob_size.entry(b.clone()).or_insert_with(|| fs::metadata(b).map(|m| disk_bytes(&m)).unwrap_or(0));
        }
        raw_models.push((path, pretty_repo_name(name_str), rs));
    }

    let referenced_set: HashSet<PathBuf> = blob_ref_count.keys().cloned().collect();
    let mut models = Vec::with_capacity(raw_models.len());
    for (path, display_name, rs) in raw_models {
        let mut unique_size = rs.own_bytes;
        let mut exclusive_size = rs.own_bytes;
        let mut shared_size = 0u64;
        let mut exclusive_blobs = HashSet::new();
        for b in &rs.blobs {
            let sz = blob_size.get(b).copied().unwrap_or(0);
            unique_size += sz;
            if blob_ref_count.get(b).copied().unwrap_or(1) <= 1 {
                exclusive_size += sz;
                exclusive_blobs.insert(b.clone());
            } else {
                shared_size += sz;
            }
        }
        // Staleness uses repo-local files/symlinks + exclusive blobs so a shared tokenizer/config
        // touched by a different active model does not mask an otherwise stale model.
        let mut last_used = rs.own_last_used.max(blob_last_used(&exclusive_blobs));
        if last_used <= 0.0 {
            last_used = blob_last_used(&rs.blobs);
        }
        let (stale, idle_days) = idle_info(last_used, now, stale_days);
        models.push(ModelEntry {
            path: path.to_string_lossy().into_owned(),
            display_name,
            unique_size,
            exclusive_size,
            shared_size,
            last_used,
            stale,
            idle_days,
        });
    }

    // Never report orphans if any sibling repo scan was incomplete (fail closed).
    let (mut orphan_size, mut orphan_count, mut orphan_last_used) = (0u64, 0usize, 0.0f64);
    if !scan_incomplete {
        if let Some(cb) = canon_blobs.as_deref() {
            if let Ok(brd) = fs::read_dir(cb) {
                for e in brd.flatten() {
                    let Ok(ft) = e.file_type() else { continue };
                    if !ft.is_file() || ft.is_symlink() {
                        continue;
                    }
                    let Ok(bp) = fs::canonicalize(e.path()) else { continue };
                    if referenced_set.contains(&bp) || is_active_refs_sidecar(&bp, cb, &referenced_set) {
                        continue;
                    }
                    let Ok(md) = e.metadata() else { continue };
                    if is_hardlinked_file(&md) {
                        continue;
                    }
                    let modified = secs(md.modified());
                    if modified <= 0.0 || now - modified < grace_secs {
                        continue;
                    }
                    let used = secs(md.accessed()).max(modified);
                    orphan_size += disk_bytes(&md);
                    orphan_count += 1;
                    orphan_last_used = orphan_last_used.max(used);
                }
            }
        }
    }

    let (orphan_stale, orphan_idle_days) = idle_info(orphan_last_used, now, stale_days);
    Some(HubReport {
        models,
        orphan_path: orphan_path(&hub),
        orphan_size,
        orphan_count,
        orphan_last_used,
        orphan_stale,
        orphan_idle_days,
    })
}

fn age_note(last_used: f64, stale: bool, idle_days: i64) -> String {
    if last_used <= 0.0 {
        String::new()
    } else if stale {
        trf("{d} ngày chưa dùng", &[("d", &idle_days)])
    } else if idle_days > 0 {
        trf("mới dùng {d} ngày trước, nên giữ", &[("d", &idle_days)])
    } else {
        tr("mới dùng hôm nay, nên giữ")
    }
}

pub fn format_model_note(m: &ModelEntry) -> String {
    let mut parts = vec![trf("Model HuggingFace ({name})", &[("name", &m.display_name)])];
    if m.shared_size > 0 {
        parts.push(trf("chia sẻ {size} với model khác", &[("size", &fmt_size(m.shared_size))]));
    }
    let age = age_note(m.last_used, m.stale, m.idle_days);
    if !age.is_empty() {
        parts.push(age);
    }
    parts.join(" · ")
}

pub fn format_orphan_note(count: usize, last_used: f64, stale: bool, idle_days: i64) -> String {
    let mut parts = vec![trf("Blob mồ côi HuggingFace ({n} tệp không còn model nào dùng)", &[("n", &count)])];
    let age = age_note(last_used, stale, idle_days);
    if !age.is_empty() {
        parts.push(age);
    }
    parts.join(" · ")
}

fn trash_arg(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    #[cfg(windows)]
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        return stripped.to_string();
    }
    s
}

fn remove_blob(p: &Path, trash: bool) -> bool {
    if trash {
        let arg = trash_arg(p);
        let _ = crate::util::trash_all(&[arg.as_str()]);
    } else if fs::remove_file(p).is_err() {
        if let Ok(md) = fs::symlink_metadata(p) {
            let mut perm = md.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = fs::set_permissions(p, perm);
            let _ = fs::remove_file(p);
        }
    }
    matches!(fs::symlink_metadata(p), Err(e) if e.kind() == ErrorKind::NotFound)
}

/// Delete (or trash) unreferenced regular files in `<hub>/blobs`, recomputing references fresh
/// (fail-closed) at delete time. Returns `(removed_count, failed_count)`.
pub fn delete_orphan_blobs(orphan_target: &str, stop: &AtomicBool, trash: bool) -> (usize, usize) {
    delete_orphan_blobs_at(orphan_target, stop, trash, now_secs(), ORPHAN_GRACE_SECS)
}

pub fn delete_orphan_blobs_at(orphan_target: &str, stop: &AtomicBool, trash: bool, now: f64, grace_secs: f64) -> (usize, usize) {
    let Some(hub) = parse_orphan_path(orphan_target) else { return (0, 1) };
    let Some(canon_blobs) = verified_blobs_dir(&hub) else { return (0, 1) };
    let Ok(referenced) = collect_referenced_blobs(&hub) else { return (0, 1) };
    let Ok(rd) = fs::read_dir(&canon_blobs) else { return (0, 1) };
    let (mut done, mut failed) = (0usize, 0usize);

    for e in rd.flatten() {
        if stop.load(Relaxed) {
            break;
        }
        let Ok(ft) = e.file_type() else { continue };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let Ok(bp) = fs::canonicalize(e.path()) else { continue };
        if !bp.starts_with(&canon_blobs) || referenced.contains(&bp) || is_active_refs_sidecar(&bp, &canon_blobs, &referenced) {
            continue;
        }
        let Ok(md) = e.metadata() else { continue };
        if is_hardlinked_file(&md) {
            continue;
        }
        let modified = secs(md.modified());
        if modified <= 0.0 || now - modified < grace_secs {
            continue;
        }
        if remove_blob(&bp, trash) {
            done += 1;
        } else {
            failed += 1;
        }
    }
    (done, failed)
}

/// Remove a HuggingFace repo directory and prune only the blobs it referenced that are no longer
/// referenced by any remaining sibling `models--*`, `datasets--*`, or `spaces--*` directory.
/// Fails closed: if deleting the repo directory fails, is cancelled, or sibling reference scanning
/// encounters an I/O error, zero blobs are touched.
/// Returns `(model_removed, blob_failures)`.
pub fn delete_model_dir(model_path: &Path, delete_dir: impl FnOnce(&Path), stop: &AtomicBool, trash: bool) -> (bool, usize) {
    let Some(hub) = model_path.parent() else { return (false, 0) };
    let canon_blobs = verified_blobs_dir(hub);
    let owned_blobs = match canon_blobs.as_deref() {
        Some(cb) => scan_repo_dir(model_path, Some(cb), false).map(|r| r.blobs).unwrap_or_default(),
        None => HashSet::new(),
    };

    delete_dir(model_path);
    let model_removed = matches!(fs::symlink_metadata(model_path), Err(e) if e.kind() == ErrorKind::NotFound);
    if !model_removed || stop.load(Relaxed) {
        return (model_removed, 0);
    }

    let mut blob_failures = 0usize;
    if let Some(cb) = canon_blobs.as_deref() {
        if !owned_blobs.is_empty() {
            let Ok(still_referenced) = collect_referenced_blobs(hub) else {
                return (true, owned_blobs.len());
            };
            for blob in owned_blobs.difference(&still_referenced) {
                if stop.load(Relaxed) {
                    break;
                }
                if !blob.starts_with(cb) {
                    continue;
                }
                if remove_blob(blob, trash) {
                    let refs_sidecar = cb.join(format!("{}.refs", blob.file_name().and_then(|n| n.to_str()).unwrap_or_default()));
                    if refs_sidecar.is_file() {
                        let _ = remove_blob(&refs_sidecar, trash);
                    }
                } else {
                    blob_failures += 1;
                }
            }
        }
    }
    (true, blob_failures)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("kleaner-hf-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const DAY: f64 = 86400.0;

    fn set_age_from(p: &Path, now: f64, days: f64) {
        let t = UNIX_EPOCH + std::time::Duration::from_secs_f64((now - days * DAY).max(1.0));
        let f = File::options().write(true).open(p).unwrap();
        f.set_times(fs::FileTimes::new().set_accessed(t).set_modified(t)).unwrap();
    }

    #[cfg(unix)]
    fn symlink_file(src: &Path, dst: &Path) {
        std::os::unix::fs::symlink(src, dst).unwrap();
    }

    fn write_blob(blobs: &Path, name: &str, size: usize, now: f64, age_days: f64) -> PathBuf {
        let p = blobs.join(name);
        fs::write(&p, vec![b'a'; size]).unwrap();
        set_age_from(&p, now, age_days);
        p
    }

    fn mk_hf(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let hf = root.join(".cache").join("huggingface");
        let hub = hf.join("hub");
        let blobs = hub.join("blobs");
        fs::create_dir_all(&blobs).unwrap();
        (hf, hub, blobs)
    }

    #[cfg(unix)]
    fn mk_repo(hub: &Path, name: &str, links: &[(&str, &Path)], now: f64, age_days: f64) -> PathBuf {
        let repo = hub.join(name);
        let snap = repo.join("snapshots").join("rev1");
        fs::create_dir_all(&snap).unwrap();
        let ref_file = repo.join("refs");
        fs::create_dir_all(&ref_file).unwrap();
        let main_ref = ref_file.join("main");
        fs::write(&main_ref, "rev1").unwrap();
        set_age_from(&main_ref, now, age_days);
        for (fname, target) in links {
            symlink_file(target, &snap.join(fname));
        }
        repo
    }

    #[test]
    fn path_helpers_and_safety_guards() {
        let t = Tmp::new("guards");
        let (hf, hub, blobs) = mk_hf(&t.0);
        let model = hub.join("models--org--demo");
        fs::create_dir_all(&model).unwrap();

        assert!(is_hf_root(&hf.to_string_lossy()));
        assert!(!is_hf_root(&hub.to_string_lossy()));
        assert!(is_hf_model_dir(&model.to_string_lossy()));
        assert!(!is_hf_model_dir(&blobs.to_string_lossy()));
        assert!(!is_hf_model_dir(&hub.join("models--").to_string_lossy()));

        let op = orphan_path(&hub);
        assert_eq!(parse_orphan_path(&op), Some(hub.clone()));
        assert_eq!(display_path(&op), blobs.to_string_lossy());
        assert_eq!(display_path("/tmp/notes#orphans"), "/tmp/notes#orphans", "non-HF #orphans must be untouched");
        assert!(parse_orphan_path(&blobs.to_string_lossy()).is_none(), "raw blobs dir must never be accepted");
        assert!(parse_orphan_path(&format!("{}/other{ORPHAN_SUFFIX}", t.0.display())).is_none());
        assert_eq!(pretty_repo_name("models--vinai--PhoWhisper-small"), "vinai/PhoWhisper-small");
        assert_eq!(pretty_repo_name("datasets--foo--bar"), "foo/bar (datasets)");
        assert_eq!(pretty_repo_name("spaces--org--app"), "org/app (spaces)");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_blobs_dir_is_rejected() {
        let t = Tmp::new("symblobs");
        let hf = t.0.join(".cache").join("huggingface");
        let hub = hf.join("hub");
        let external = t.0.join("external_blobs");
        fs::create_dir_all(&hub).unwrap();
        fs::create_dir_all(&external).unwrap();
        let victim = external.join("keep.bin");
        fs::write(&victim, vec![b'x'; 1024]).unwrap();
        set_age_from(&victim, now_secs(), 90.0);
        std::os::unix::fs::symlink(&external, hub.join("blobs")).unwrap();

        let op = orphan_path(&hub);
        assert!(parse_orphan_path(&op).is_none());
        assert!(collect_referenced_blobs(&hub).is_err());
        let (done, failed) = delete_orphan_blobs_at(&op, &AtomicBool::new(false), false, now_secs(), ORPHAN_GRACE_SECS);
        assert_eq!((done, failed), (0, 1));
        assert!(victim.exists(), "external file behind symlinked blobs dir must never be touched");
    }

    #[cfg(unix)]
    #[test]
    fn per_model_staleness_dedup_shared_atime_and_refs() {
        let t = Tmp::new("scan");
        let now = now_secs();
        let (hf, hub, blobs) = mk_hf(&t.0);
        let b_old = write_blob(&blobs, "blob_old", 8192, now, 60.0);
        let b_new = write_blob(&blobs, "blob_new", 4096, now, 1.0);
        // Shared blob touched TODAY must NOT mask a 60d-old stale model.
        let b_shared = write_blob(&blobs, "blob_shared", 16384, now, 0.0);
        // Sidecar `.refs` for an active blob must NOT be flagged as orphan.
        let refs_active = write_blob(&blobs, "blob_shared.refs", 64, now, 60.0);
        let b_orphan_old = write_blob(&blobs, "blob_orphan_old", 12288, now, 45.0);
        let b_orphan_boundary = write_blob(&blobs, "blob_orphan_boundary", 4096, now, (ORPHAN_GRACE_SECS - 30.0) / DAY);

        // Broken symlink and outside-dir symlink must be safely ignored.
        let outside = t.0.join("secret.bin");
        fs::write(&outside, vec![b'z'; 65536]).unwrap();

        let _m_old = mk_repo(
            &hub,
            "models--org--stale",
            &[("w1.bin", &b_old), ("shared.bin", &b_shared), ("broken.bin", &blobs.join("missing")), ("esc.bin", &outside)],
            now,
            60.0,
        );
        // Single-link baseline vs double-link to same blob to verify exact deduplication.
        let _m_single = mk_repo(&hub, "models--org--single", &[("w1.bin", &b_new)], now, 1.0);
        let _m_dup = mk_repo(&hub, "models--org--dup", &[("w1.bin", &b_new), ("w1_dup.bin", &b_new)], now, 1.0);

        let report = scan_hub_at(&hf.to_string_lossy(), 30, now, ORPHAN_GRACE_SECS).unwrap();
        let m_old = report.models.iter().find(|m| m.display_name == "org/stale").unwrap();
        let m_single = report.models.iter().find(|m| m.display_name == "org/single").unwrap();
        let m_dup = report.models.iter().find(|m| m.display_name == "org/dup").unwrap();

        assert!(m_old.stale && m_old.idle_days >= 59, "fresh shared blob must not mask stale model");
        assert!(!m_single.stale && m_single.idle_days <= 2);
        assert_eq!(m_single.unique_size, m_dup.unique_size, "duplicate symlink to same blob must be counted exactly once");
        assert!(m_old.shared_size >= 16384 && m_old.exclusive_size < m_old.unique_size);
        assert!(m_old.unique_size < 65536, "outside symlink must not be counted");
        assert_eq!(report.orphan_count, 1, "only aged orphan should appear; active .refs and grace-window file must be excluded");
        assert!(report.orphan_size >= 12288);
        assert!(report.orphan_stale);
        assert!(refs_active.exists() && b_orphan_old.exists() && b_orphan_boundary.exists());
    }

    #[cfg(unix)]
    #[test]
    fn delete_model_preserves_shared_and_cleans_exclusive_and_orphans() {
        let t = Tmp::new("delete");
        let now = now_secs();
        let (hf, hub, blobs) = mk_hf(&t.0);
        let b_only_a = write_blob(&blobs, "only_a", 4096, now, 60.0);
        let refs_only_a = write_blob(&blobs, "only_a.refs", 32, now, 60.0);
        let b_shared = write_blob(&blobs, "shared", 8192, now, 60.0);
        let refs_shared = write_blob(&blobs, "shared.refs", 32, now, 60.0);
        let b_orphan = write_blob(&blobs, "orphan", 4096, now, 60.0);
        let b_fresh_dl = write_blob(&blobs, "fresh_dl", 4096, now, 0.0);

        let m_a = mk_repo(&hub, "models--org--a", &[("a.bin", &b_only_a), ("s.bin", &b_shared)], now, 60.0);
        let m_b = mk_repo(&hub, "datasets--org--b", &[("s.bin", &b_shared)], now, 60.0);

        let stop = AtomicBool::new(false);
        // If deleting model dir fails, zero blobs may be deleted.
        assert_eq!(delete_model_dir(&m_a, |_| {}, &stop, false), (false, 0));
        assert!(b_only_a.exists() && b_shared.exists() && m_a.exists());

        // Real delete of model A removes A's exclusive blob (+ its .refs), keeps shared blob used by dataset B.
        assert_eq!(delete_model_dir(&m_a, |p| { fs::remove_dir_all(p).unwrap(); }, &stop, false), (true, 0));
        assert!(!m_a.exists() && !b_only_a.exists() && !refs_only_a.exists());
        assert!(b_shared.exists() && refs_shared.exists() && m_b.exists());

        // Stopped orphan cleanup does nothing.
        let op = orphan_path(&hub);
        assert_eq!(delete_orphan_blobs_at(&op, &AtomicBool::new(true), false, now, ORPHAN_GRACE_SECS), (0, 0));
        assert!(b_orphan.exists());

        // Active orphan cleanup removes aged orphan only, keeps dataset B's shared blob, active .refs, and fresh download.
        let (done, failed) = delete_orphan_blobs_at(&op, &stop, false, now, ORPHAN_GRACE_SECS);
        assert_eq!((done, failed), (1, 0));
        assert!(!b_orphan.exists() && b_shared.exists() && refs_shared.exists() && b_fresh_dl.exists());

        // If stop flips during model delete, repo is gone and zero blobs are pruned.
        let stop_after = AtomicBool::new(false);
        assert_eq!(
            delete_model_dir(&m_b, |p| { fs::remove_dir_all(p).unwrap(); stop_after.store(true, Relaxed); }, &stop_after, false),
            (true, 0)
        );
        assert!(!m_b.exists() && b_shared.exists(), "cancelled post-delete must not prune blobs");

        assert!(scan_hub_at(&hf.to_string_lossy(), 30, now, ORPHAN_GRACE_SECS).unwrap().models.is_empty());
    }
}
