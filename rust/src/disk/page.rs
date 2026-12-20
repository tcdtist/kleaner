// Copyright (c) 2026 SONBEAT. All rights reserved. Kleaner License, see LICENSE.
//! Nối giao diện Dọn chuyên sâu / Cây thư mục với api (như Disk.tsx)
use super::api::{self, Deleted, Dir, ScanDone};
use super::elevated;
use super::view::{St, eff, is_docker_dir, mi};
use crate::util::{self, Ask, IS_WIN, fmt_num, fmt_size, tr, trf};
use crate::{App, AppWindow, DiskState};
use slint::{ComponentHandle, Weak};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Display;

thread_local!(static ST: RefCell<St> = RefCell::default());

fn with<R>(f: impl FnOnce(&mut St) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

fn render(ui: &AppWindow) {
    let s = ui.global::<DiskState>();
    let view = s.get_view();
    with(|st| st.render(&s, &view));
}

fn mark(ui: &AppWindow, mode: &str, v: bool) {
    let a = ui.global::<App>();
    if mode == "tree" { a.set_busy_tree(v) } else { a.set_busy_deep(v) }
}

fn status(w: &Weak<AppWindow>) -> impl Fn(String) + Send + Sync + 'static {
    let w = w.clone();
    move |t| {
        let r = super::scan::PROGRESS.load(std::sync::atomic::Ordering::Relaxed) as f32 / 1000.0;
        let _ = w.upgrade_in_event_loop(move |ui| {
            let s = ui.global::<DiskState>();
            s.set_status(t.into());
            s.set_ratio(r);
        });
    }
}

fn set_status(ui: &AppWindow, t: String) {
    ui.global::<DiskState>().set_status(t.into());
}

fn load_drives(ui: &AppWindow, pick: bool) {
    let w = ui.as_weak();
    util::bg(api::drives, move |d| {
        let Some(ui) = w.upgrade() else { return };
        let s = ui.global::<DiskState>();
        if pick || s.get_root().is_empty() {
            let r = d.iter().find(|x| x.sys).or(d.first()).map_or(String::new(), |x| x.root.clone());
            s.set_root(r.into());
        }
        with(|st| {
            st.drives = d;
            st.drives_out(&s);
        });
    });
}

/// Nạp lại gợi ý, thư mục, file lớn và các nhánh đang mở
fn reload(ui: &AppWindow, path: String, after: impl FnOnce(&AppWindow) + Send + 'static) {
    let open: Vec<String> = with(|st| st.open.keys().cloned().collect());
    let w = ui.as_weak();
    util::bg(
        move || {
            let kids: Vec<(String, Dir)> = open.into_iter().map(|p| (p.clone(), api::disk_dir(&p))).collect();
            (api::disk_sugg(), api::disk_dir(&path), api::disk_big(), kids)
        },
        move |(g, d, b, kids)| {
            let Some(ui) = w.upgrade() else { return };
            with(|st| {
                st.groups = g;
                st.dir = Some(d);
                st.big = b;
                for (p, d) in kids {
                    if d.path == p {
                        st.open.insert(p, d.rows);
                    } else {
                        st.open.remove(&p);
                    }
                }
            });
            after(&ui);
            render(&ui);
        },
    );
}

fn cur_path(ui: &AppWindow) -> String {
    let p = with(|st| st.dir.as_ref().map(|d| d.path.clone()).unwrap_or_else(|| st.root.clone()));
    if p.is_empty() { ui.global::<DiskState>().get_root().into() } else { p }
}

fn scan(ui: &AppWindow, mode: String) {
    if with(|st| st.busy) != "" {
        api::cancel();
        return;
    }
    let s = ui.global::<DiskState>();
    let (admin, root) = (with(|st| st.admin), s.get_root().to_string());
    let fast = s.get_fast() && s.get_hdd();
    let elevate = fast && !admin;
    with(|st| {
        st.busy = "scan";
        st.scanned = false;
    });
    s.set_perm(false);
    s.set_ratio(0.0);
    mark(ui, &mode, true);
    set_status(ui, tr(if elevate { "Đang chờ cấp quyền admin..." } else { "Đang quét..." }));
    render(ui);
    let w = ui.as_weak();
    let st_fn = status(&w);
    std::thread::spawn(move || {
        let mut f = fast;
        if elevate {
            f = elevated::start();
            let _ = w.upgrade_in_event_loop(move |ui| {
                with(|st| st.admin = f);
                if !f {
                    set_fast(&ui, false);
                }
                set_status(&ui, tr("Đang quét..."));
            });
        }
        let r = api::disk_scan(&root, f, &st_fn);
        let _ = w.upgrade_in_event_loop(move |ui| scan_done(&ui, mode, r));
    });
}

fn scan_done(ui: &AppWindow, mode: String, r: Option<ScanDone>) {
    with(|st| st.busy = "");
    mark(ui, &mode, false);
    let Some(r) = r else {
        set_status(ui, tr("Đã dừng."));
        render(ui);
        return;
    };
    let v: [(&str, &dyn Display); 3] = [("s", &r.secs.round()), ("read", &fmt_size(r.scanned)), ("used", &fmt_size(r.used))];
    set_status(ui, trf(if r.stopped { "Đã dừng trong {s}s · đọc được {read} / đã dùng {used}" } else { "Xong trong {s}s · đọc được {read} / đã dùng {used}" }, &v));
    with(|st| {
        st.sel = [r.sel, HashMap::new()];
        st.root = r.root.clone();
    });
    render(ui);
    reload(ui, r.root, |_| with(|st| st.scanned = true));
}

fn set_fast(ui: &AppWindow, v: bool) {
    ui.global::<DiskState>().set_fast(v);
    util::set_pref("fast", v.into());
}

fn pick_fast(ui: &AppWindow, v: bool) {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    static ASKING: AtomicBool = AtomicBool::new(false);
    set_fast(ui, v);
    if !v || !IS_WIN || with(|st| st.admin) || ASKING.swap(true, SeqCst) {
        return;
    }
    let w = ui.as_weak();
    std::thread::spawn(move || {
        let ok = elevated::start();
        ASKING.store(false, SeqCst);
        let _ = w.upgrade_in_event_loop(move |ui| {
            with(|st| st.admin = ok);
            if !ok {
                set_fast(&ui, false);
            }
        });
    });
}

fn del(ui: &AppWindow, mode: String, cur: HashMap<String, u64>, one: bool) {
    if with(|st| st.busy) != "" {
        return;
    }
    if cur.keys().any(|p| is_docker_dir(p)) {
        with(|st| st.sel[mi(&mode)].retain(|p, _| !is_docker_dir(p)));
        render(ui);
        let rest: HashMap<String, u64> = cur.into_iter().filter(|(p, _)| !is_docker_dir(p)).collect();
        let w = ui.as_weak();
        crate::quick::docker::ask_compact(ui, move || {
            if let Some(ui) = w.upgrade() {
                del_files(&ui, mode, rest, one);
            }
        });
        return;
    }
    del_files(ui, mode, cur, one);
}

fn del_files(ui: &AppWindow, mode: String, cur: HashMap<String, u64>, one: bool) {
    let (eff_paths, eff_size) = eff(&cur);
    if eff_paths.is_empty() {
        return;
    }
    let perm = ui.global::<DiskState>().get_perm();
    let sizes: Vec<(String, u64)> = eff_paths.iter().map(|p| (p.clone(), cur[p])).collect();
    let w = ui.as_weak();
    util::bg(
        move || api::disk_risk(&sizes, !perm),
        move |risks| {
            let Some(ui) = w.upgrade() else { return };
            let bad: Vec<&String> = eff_paths.iter().filter(|p| risks.contains_key(*p)).collect();
            let over = risks.get("");
            let list: Vec<&String> = bad.iter().copied().chain(eff_paths.iter().filter(|p| !risks.contains_key(*p))).collect();
            let n = eff_paths.len();
            let mut body = Vec::new();
            if !bad.is_empty() {
                body.push(if n == 1 { tr("Mục này quan trọng, đọc kỹ trước khi xoá.") } else { trf("{n} mục quan trọng, đọc kỹ trước khi xoá.", &[("n", &bad.len())]) });
            }
            body.extend(over.cloned());
            body.push(if perm {
                trf("{n} mục, không vào Thùng rác, không khôi phục được.", &[("n", &n)])
            } else {
                trf("{n} mục, khôi phục được từ Thùng rác. Ổ chỉ trống ra khi dọn Thùng rác.", &[("n", &n)])
            });
            let mut lines = Vec::new();
            for p in list.iter().take(8) {
                lines.push(format!("{}  ·  {}", fmt_size(cur[*p]), super::hf_display_path(p)));
                if let Some(r) = risks.get(*p) {
                    lines.push(format!("      {r}"));
                }
            }
            if n > 8 {
                lines.push(trf("và {n} mục khác", &[("n", &(n - 8))]));
            }
            let size = fmt_size(eff_size);
            let ask = Ask {
                title: if perm { trf("Xoá vĩnh viễn {size}?", &[("size", &size)]) } else { trf("Chuyển {size} vào Thùng rác?", &[("size", &size)]) },
                body: body.join("\n\n"),
                lines,
                ok: tr(if perm { "Xoá vĩnh viễn" } else { "Chuyển vào Thùng rác" }),
                danger: perm || !bad.is_empty() || over.is_some(),
                require: if (perm && !one) || !bad.is_empty() || over.is_some() { "ok".into() } else { String::new() },
            };
            let w = ui.as_weak();
            util::confirm(&ui, ask, move |ok| {
                if let (true, Some(ui)) = (ok, w.upgrade()) {
                    run_delete(&ui, mode, eff_paths, cur, perm);
                }
            });
        },
    );
}

fn run_delete(ui: &AppWindow, mode: String, paths: Vec<String>, cur: HashMap<String, u64>, perm: bool) {
    with(|st| st.busy = "delete");
    mark(ui, &mode, true);
    render(ui);
    let total = paths.iter().map(|p| cur.get(p).copied().unwrap_or(0)).sum();
    util::work_start(ui, total, !perm, api::cancel);
    let w = ui.as_weak();
    let st_fn = status(&w);
    let wp = w.clone();
    let prog = move |r: f32, t: String| {
        st_fn(t.clone());
        let _ = wp.upgrade_in_event_loop(move |ui| util::work_step(&ui, r, t));
    };
    let manual = mode == "tree";
    std::thread::spawn(move || {
        let r = api::disk_delete(&paths, manual, !perm, &prog);
        let _ = w.upgrade_in_event_loop(move |ui| deleted(&ui, mode, r, cur, perm));
    });
}

fn deleted(ui: &AppWindow, mode: String, r: Deleted, cur: HashMap<String, u64>, perm: bool) {
    let freed: u64 = r.done.iter().map(|p| cur.get(p).copied().unwrap_or(0)).sum();
    with(|st| st.drop_gone(&r.done, &r.failed));
    let (n, size) = (r.done.len(), fmt_size(freed));
    let v: [(&str, &dyn Display); 2] = [("n", &n), ("size", &size)];
    let mut t = if r.stopped { tr("Đã dừng. ") } else { String::new() };
    t += &trf(if perm { "Đã xoá {n} mục, giải phóng {size}." } else { "Đã chuyển {n} mục ({size}) vào Thùng rác, dọn Thùng rác để trống ổ." }, &v);
    if !r.failed.is_empty() && !r.stopped {
        t += &trf(" Còn sót {n} mục đang mở hoặc bị khoá.", &[("n", &r.failed.len())]);
    }
    set_status(ui, t);
    let mut note = trf(if perm { "Đã xoá {n} mục" } else { "{n} mục" }, &[("n", &fmt_num(n as u64))]);
    if !r.failed.is_empty() && !r.stopped {
        note += &trf(" · còn sót {n} mục đang mở hoặc bị khoá", &[("n", &fmt_num(r.failed.len() as u64))]);
    }
    if r.stopped {
        note = format!("{} · {note}", tr("Đã dừng"));
    }
    util::work_done(ui, freed, note);
    let path = cur_path(ui);
    reload(ui, path, move |ui| {
        with(|st| st.busy = "");
        mark(ui, &mode, false);
    });
    load_drives(ui, false);
}

fn expand(ui: &AppWindow, p: String) {
    if with(|st| st.open.remove(&p).is_some()) {
        return render(ui);
    }
    with(|st| st.open.insert(p.clone(), vec![]));
    render(ui);
    let w = ui.as_weak();
    let q = p.clone();
    util::bg(
        move || api::disk_dir(&q),
        move |d| {
            let Some(ui) = w.upgrade() else { return };
            with(|st| {
                if st.open.contains_key(&p) {
                    if d.path == p {
                        st.open.insert(p, d.rows);
                    } else {
                        st.open.remove(&p);
                    }
                }
            });
            render(&ui);
        },
    );
}

pub fn init(ui: &AppWindow) {
    let s = ui.global::<DiskState>();
    with(|st| {
        st.admin = util::is_admin() || elevated::ready();
        s.set_groups(st.gm.clone().into());
        s.set_rows(st.tm.clone().into());
        let want = util::prefs().get("fast").and_then(|v| v.as_bool()).unwrap_or(false);
        s.set_fast(st.admin || want);
    });
    s.set_win(IS_WIN);
    load_drives(ui, true);
    let w = ui.as_weak();
    let on = move |f: &dyn Fn(&AppWindow)| {
        if let Some(ui) = w.upgrade() {
            f(&ui);
        }
    };
    let o = on.clone();
    s.on_pick_drive(move |_| o(&|ui| with(|st| st.drives_out(&ui.global::<DiskState>()))));
    let o = on.clone();
    s.on_set_fast(move |v| o(&|ui| pick_fast(ui, v)));
    let o = on.clone();
    s.on_scan(move |m| o(&|ui| scan(ui, m.to_string())));
    s.on_cancel(api::cancel);
    let o = on.clone();
    s.on_toggle(move |m, p, v| {
        o(&|ui| {
            with(|st| {
                let size = if is_docker_dir(&p) { 0 } else { st.size_of(&m, &p) };
                let sel = &mut st.sel[mi(&m)];
                if v { sel.insert(p.to_string(), size) } else { sel.remove(p.as_str()) };
            });
            render(ui);
        })
    });
    let o = on.clone();
    s.on_toggle_group(move |i, v| {
        o(&|ui| {
            with(|st| {
                let rows: Vec<(String, u64)> = st.groups.get(i as usize).map_or(vec![], |g| g.rows.iter().filter(|r| r.deletable).map(|r| (r.path.clone(), r.size)).collect());
                for (p, z) in rows {
                    if v { st.sel[0].insert(p, z) } else { st.sel[0].remove(&p) };
                }
            });
            render(ui);
        })
    });
    let o = on.clone();
    s.on_clear(move |m| {
        o(&|ui| {
            with(|st| st.sel[mi(&m)].clear());
            render(ui);
        })
    });
    let o = on.clone();
    s.on_del_one(move |m, p| {
        o(&|ui| {
            let size = with(|st| st.size_of(&m, &p));
            del(ui, m.to_string(), HashMap::from([(p.to_string(), size)]), true);
        })
    });
    let o = on.clone();
    s.on_del_sel(move |m| o(&|ui| del(ui, m.to_string(), with(|st| st.sel[mi(&m)].clone()), false)));
    let o = on.clone();
    s.on_expand(move |p| o(&|ui| expand(ui, p.to_string())));
    let o = on.clone();
    s.on_set_view(move |v| {
        o(&|ui| {
            with(|st| st.sel[1].clear());
            ui.global::<DiskState>().set_view(v.clone());
            render(ui);
        })
    });
    util::on_lang(move || {
        on(&|ui| {
            with(|st| st.drives_out(&ui.global::<DiskState>()));
            if with(|st| st.scanned) {
                let p = cur_path(ui);
                reload(ui, p, |_| {});
            }
        })
    });
}
