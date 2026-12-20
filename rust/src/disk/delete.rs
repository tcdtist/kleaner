// Copyright (c) 2026 SONBEAT. All rights reserved. Kleaner License, see LICENSE.
use super::hf;
use super::rules::{can_delete, is_mount_or_link};
use crate::util::top_level;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

fn remove_file(p: &Path) {
    if fs::remove_file(p).is_ok() {
        return;
    }
    if let Ok(md) = fs::symlink_metadata(p) {
        let mut perm = md.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = fs::set_permissions(p, perm);
        let _ = fs::remove_file(p);
    }
}

/// Như shutil.rmtree + onerror: xoá được gì xoá nấy, không đi theo link
fn rmtree(p: &Path) {
    if let Ok(rd) = fs::read_dir(p) {
        for e in rd.flatten() {
            let path = e.path();
            match e.file_type() {
                Ok(t) if t.is_symlink() => {
                    if fs::remove_file(&path).is_err() {
                        let _ = fs::remove_dir(&path);
                    }
                }
                Ok(t) if t.is_dir() => rmtree(&path),
                _ => remove_file(&path),
            }
        }
    }
    if fs::remove_dir(p).is_err() {
        remove_file(p);
        let _ = fs::remove_dir(p);
    }
}

fn rmtree_top(p: &Path, stop: &AtomicBool) {
    let kids: Vec<_> = fs::read_dir(p)
        .map(|rd| rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect())
        .unwrap_or_default();
    for k in kids {
        if stop.load(Relaxed) {
            return;
        }
        rmtree(&k);
    }
    if !stop.load(Relaxed) {
        rmtree(p);
    }
}

/// Xoá vĩnh viễn hoặc vào Thùng rác, kiểm tra lại can_delete từng mục. Trả (đã xoá, còn sót)
pub fn delete_paths(
    paths: &[String],
    mut progress: impl FnMut(usize, usize, &str),
    manual: bool,
    stop: &AtomicBool,
    trash: bool,
) -> (Vec<String>, Vec<String>) {
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    let top = top_level(paths);
    for (i, p) in top.iter().enumerate() {
        if stop.load(Relaxed) {
            break;
        }
        progress(i, top.len(), p);
        if !can_delete(p, manual) {
            failed.push(p.clone());
            continue;
        }
        if hf::parse_orphan_path(p).is_some() {
            let (removed, bad) = hf::delete_orphan_blobs(p, stop, trash);
            if bad == 0 && removed > 0 && !stop.load(Relaxed) {
                done.push(p.clone());
            } else if bad > 0 {
                failed.push(p.clone());
            }
            continue;
        }
        let path = Path::new(p);
        if hf::is_hf_model_dir(p) && path.is_dir() && !is_mount_or_link(p) {
            let (model_removed, blob_failures) = hf::delete_model_dir(
                path,
                |mp| {
                    if trash {
                        let _ = crate::util::trash_all(&[mp.to_string_lossy().as_ref()]);
                    } else {
                        rmtree_top(mp, stop);
                    }
                },
                stop,
                trash,
            );
            if model_removed {
                done.push(p.clone());
            } else {
                failed.push(p.clone());
            }
            if blob_failures > 0 {
                failed.push(hf::orphan_path(path.parent().unwrap_or(path)));
            }
            continue;
        }
        if trash {
            let _ = crate::util::trash_all(&[p.as_str()]);
        } else if path.is_dir() && !is_mount_or_link(p) {
            rmtree_top(path, stop);
        } else {
            remove_file(path);
        }
        if path.exists() { &mut failed } else { &mut done }.push(p.clone());
    }
    (done, failed)
}

#[cfg(test)]
mod tests {
    use super::super::rules::suggestions;
    use super::super::scan::{forget, scan_with};
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn delete_selfcheck() {
        let tmp = std::env::temp_dir().join(format!("kleaner-test-{}", std::process::id()));
        let (repo, loose) = (tmp.join("repo"), tmp.join("loose"));
        for d in [".git", "node_modules", "target", "src"] {
            fs::create_dir_all(repo.join(d)).unwrap();
        }
        fs::create_dir_all(loose.join("node_modules")).unwrap();
        for (f, n) in [("package.json", 10), ("Cargo.toml", 10), ("node_modules/a.js", 3000), ("target/CACHEDIR.TAG", 10),
            ("target/big.bin", 5000), ("src/main.rs", 500), ("../loose/node_modules/b.js", 100)]
        {
            fs::write(repo.join(f), vec![b'x'; n]).unwrap();
        }
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let (nm, tg, t) = (s(&repo.join("node_modules")), s(&repo.join("target")), s(&tmp));
        assert!(can_delete(&nm, false) && can_delete(&tg, false));
        assert!(!can_delete(&s(&loose.join("node_modules")), false), "ngoài repo git không được xoá");
        assert!(!can_delete(&s(&repo.join("src")), false) && !can_delete(&s(&repo), false));
        let no = AtomicBool::new(false);
        let mut tree = scan_with(&t, &|_, _| {}, &no, 0);
        let (before, gone) = (tree.sizes[&t], tree.sizes[&nm] + tree.sizes[&tg]);
        let sugg: HashSet<_> = suggestions(&tree, 300).into_iter().filter(|x| x.deletable).map(|x| x.path).collect();
        assert_eq!(sugg, HashSet::from([nm.clone(), tg.clone()]));
        let (done, failed) = delete_paths(&[nm.clone(), tg.clone(), s(&repo.join("target/big.bin"))], |_, _, _| {}, false, &no, false);
        assert!(HashSet::<_>::from_iter(done.clone()) == HashSet::from([nm.clone(), tg.clone()]) && failed.is_empty());
        assert!(repo.join("src/main.rs").exists());
        for p in &done {
            forget(&mut tree, p);
        }
        assert!(tree.sizes[&t] == before - gone && gone >= 8010 && !tree.sizes.contains_key(&nm));
        let lnm = s(&loose.join("node_modules"));
        let big = tmp.join("big");
        for d in ["a", "b"] {
            fs::create_dir_all(big.join(d)).unwrap();
        }
        let yes = AtomicBool::new(true);
        assert_eq!(delete_paths(&[s(&big)], |_, _, _| {}, true, &yes, false), (vec![], vec![]), "huỷ phải dừng");
        assert!(big.is_dir());
        assert_eq!(delete_paths(&[s(&big)], |_, _, _| {}, true, &no, false).0, vec![s(&big)]);
        assert!(!big.exists());
        assert!(delete_paths(&[lnm.clone()], |_, _, _| {}, false, &no, false).0.is_empty());
        assert_eq!(delete_paths(&[lnm.clone()], |_, _, _| {}, true, &no, false).0, vec![lnm], "xoá tay phải được");
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn hf_suggestions_and_delete_end_to_end() {
        let tmp = std::env::temp_dir().join(format!("kleaner-hf-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        struct Guard(std::path::PathBuf);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _guard = Guard(tmp.clone());

        let hf_root = tmp.join(".cache").join("huggingface");
        let hub = hf_root.join("hub");
        let blobs = hub.join("blobs");
        fs::create_dir_all(&blobs).unwrap();

        let old_t = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 86400);
        let write_aged = |p: &Path, sz: usize, old: bool| {
            fs::write(p, vec![b'b'; sz]).unwrap();
            if old {
                let f = fs::File::options().write(true).open(p).unwrap();
                f.set_times(fs::FileTimes::new().set_accessed(old_t).set_modified(old_t)).unwrap();
            }
        };

        let b_old = blobs.join("b_old");
        let b_new = blobs.join("b_new");
        let b_shared = blobs.join("b_shared");
        let b_orphan = blobs.join("b_orphan");
        write_aged(&b_old, 8000, true);
        write_aged(&b_new, 5000, false);
        write_aged(&b_shared, 12000, true);
        write_aged(&b_orphan, 7000, true);

        let mk_model = |name: &str, links: &[(&str, &Path)], old: bool| {
            let m = hub.join(name);
            let snap = m.join("snapshots").join("main");
            let refs = m.join("refs");
            fs::create_dir_all(&snap).unwrap();
            fs::create_dir_all(&refs).unwrap();
            write_aged(&refs.join("main"), 4, old);
            for (fname, target) in links {
                std::os::unix::fs::symlink(target, snap.join(fname)).unwrap();
            }
            m
        };

        let m_stale = mk_model("models--org--stale", &[("w.bin", &b_old), ("s.bin", &b_shared)], true);
        let m_fresh = mk_model("models--org--fresh", &[("w.bin", &b_new), ("s.bin", &b_shared)], false);
        let m_stale_s = m_stale.to_string_lossy().into_owned();
        let m_fresh_s = m_fresh.to_string_lossy().into_owned();
        let orphan_s = hf::orphan_path(&hub);
        let raw_blobs_s = blobs.to_string_lossy().into_owned();

        assert!(!can_delete(&raw_blobs_s, false), "raw hub/blobs must never be auto-deletable");
        assert!(can_delete(&m_stale_s, false) && can_delete(&orphan_s, false));

        let no = AtomicBool::new(false);
        let tree = scan_with(&tmp.to_string_lossy(), &|_, _| {}, &no, 0);
        let sugg = suggestions(&tree, 50);

        let s_stale = sugg.iter().find(|s| s.path == m_stale_s).expect("stale model must appear");
        let s_fresh = sugg.iter().find(|s| s.path == m_fresh_s).expect("fresh model must appear");
        let s_orphan = sugg.iter().find(|s| s.path == orphan_s).expect("orphan row must appear");
        let fresh_size_before = s_fresh.size;
        assert!(s_stale.default && !s_fresh.default && s_orphan.default);
        assert!(sugg.iter().all(|s| s.path != hf_root.to_string_lossy().as_ref()), "root hf dir must be expanded, not duplicated");
        assert_eq!(suggestions(&tree, 1).len(), 1, "limit truncation must be respected");

        // Deleting stale model + orphans preserves fresh model and shared blob.
        let (done, failed) = delete_paths(&[m_stale_s.clone(), orphan_s.clone()], |_, _, _| {}, false, &no, false);
        assert_eq!(failed.len(), 0);
        assert!(done.contains(&m_stale_s) && done.contains(&orphan_s));
        assert!(!m_stale.exists() && !b_old.exists() && !b_orphan.exists());
        assert!(m_fresh.exists() && b_new.exists() && b_shared.exists());

        // Re-scanning suggestions leaves only the fresh model, now owning the shared blob.
        let tree2 = scan_with(&tmp.to_string_lossy(), &|_, _| {}, &no, 0);
        let sugg2 = suggestions(&tree2, 50);
        assert_eq!(sugg2.len(), 1);
        assert_eq!(sugg2[0].path, m_fresh_s);
        assert!(!sugg2[0].default);
        assert!(sugg2[0].size > fresh_size_before, "shared blob should now count as exclusive to fresh model");
    }
}
