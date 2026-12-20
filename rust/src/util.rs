// Copyright (c) 2026 SONBEAT. All rights reserved. Kleaner License, see LICENSE.
#![allow(dead_code)]
use crate::{AppWindow, Confirm, Util, Work};
use serde_json::{Map, Value};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::Mutex;

pub const IS_WIN: bool = cfg!(windows);
pub const IS_MAC: bool = cfg!(target_os = "macos");

include!(concat!(env!("OUT_DIR"), "/langs.rs"));

/// Mã ngôn ngữ app hỗ trợ; "vi" là ngôn ngữ gốc của chuỗi
pub const CODES: &[&str] = &["vi", "en", "de", "fr", "es", "pt"];
static LANG: Mutex<&str> = Mutex::new("vi");
static MAPS: OnceLock<HashMap<&'static str, HashMap<String, String>>> = OnceLock::new();

thread_local! {
    static LANG_HOOKS: RefCell<Vec<Box<dyn Fn()>>> = RefCell::new(Vec::new());
    static PENDING: RefCell<Option<Box<dyn FnOnce(bool)>>> = RefCell::new(None);
    static STOPPER: RefCell<Option<Box<dyn Fn()>>> = RefCell::new(None);
}

pub fn lang() -> &'static str {
    *LANG.lock().unwrap()
}

pub fn is_vi() -> bool {
    lang() == "vi"
}

pub fn valid_lang(s: &str) -> bool {
    CODES.contains(&s)
}

pub fn set_lang(lang: &str) {
    let code = CODES.iter().copied().find(|c| *c == lang).unwrap_or("vi");
    *LANG.lock().unwrap() = code;
    let _ = slint::select_bundled_translation(if code == "vi" { "" } else { code });
    LANG_HOOKS.with(|h| h.borrow().iter().for_each(|f| f()));
}

/// Đăng ký hàm chạy lại khi đổi ngôn ngữ (chuỗi do Rust dịch)
pub fn on_lang(f: impl Fn() + 'static) {
    LANG_HOOKS.with(|h| h.borrow_mut().push(Box::new(f)));
}

/// Khoá là chuỗi tiếng Việt; tiếng Anh tra i18n/*.json
pub fn tr(s: &str) -> String {
    if is_vi() {
        return s.to_string();
    }
    let maps = MAPS.get_or_init(|| LANGS.iter().map(|(c, j)| (*c, serde_json::from_str(j).unwrap_or_default())).collect());
    maps.get(lang()).and_then(|m| m.get(s)).cloned().unwrap_or_else(|| s.to_string())
}

/// tr + thay {ten} bằng giá trị
pub fn trf(s: &str, vars: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut out = tr(s);
    for (k, v) in vars {
        out = out.replace(&format!("{{{k}}}"), &v.to_string());
    }
    out
}

pub fn fmt_size(b: u64) -> String {
    const K: f64 = 1024.0;
    let f = b as f64;
    if b < 1024 {
        format!("{b} B")
    } else if f < K * K {
        format!("{:.1} KB", f / K)
    } else if f < K * K * K {
        format!("{:.1} MB", f / K / K)
    } else {
        format!("{:.2} GB", f / K / K / K)
    }
}

/// Số của v theo đơn vị của r (thanh tiến trình giữ nguyên đơn vị)
pub fn num_as(v: f64, r: f64) -> String {
    const K: f64 = 1024.0;
    let (d, p) = if r < K { (1.0, 0) } else if r < K * K { (K, 1) } else if r < K * K * K { (K * K, 1) } else { (K * K * K, 2) };
    format!("{:.*}", p, v.max(0.0) / d)
}

/// Màn tiến trình xoá phủ cửa sổ
/// Chuyển vào Thùng rác. macOS dùng NSFileManager thay cho Finder: không có tiếng "xoạt" lặp lại
/// cho từng mục và không cần cấp quyền điều khiển Finder. Windows giữ cách cũ.
pub fn trash_all(paths: &[&str]) -> Result<(), trash::Error> {
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        let mut ctx = trash::TrashContext::default();
        ctx.set_delete_method(DeleteMethod::NsFileManager);
        ctx.delete_all(paths)
    }
    #[cfg(not(target_os = "macos"))]
    trash::delete_all(paths)
}

pub fn work_start(ui: &AppWindow, total: u64, trash: bool, stop: impl Fn() + 'static) {
    STOPPER.with(|s| *s.borrow_mut() = Some(Box::new(stop)));
    let w = ui.global::<Work>();
    w.set_total(total as f32);
    w.set_trash(trash);
    w.set_ratio(0.0);
    w.set_status(SharedString::new());
    w.set_done(false);
    w.set_spin(false);
    w.set_open(true);
}

pub fn work_step(ui: &AppWindow, ratio: f32, status: String) {
    let w = ui.global::<Work>();
    w.set_ratio(ratio);
    w.set_status(status.into());
}

pub fn work_done(ui: &AppWindow, freed: u64, note: String) {
    STOPPER.with(|s| s.borrow_mut().take());
    let w = ui.global::<Work>();
    w.set_spin(false);
    w.set_ratio(1.0);
    w.set_freed(freed as f32);
    w.set_note(note.into());
    w.set_done(true);
}

pub fn fmt_num(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

const VI: [(&str, char); 14] = [
    ("àáảãạăằắẳẵặâầấẩẫậ", 'a'),
    ("ÀÁẢÃẠĂẰẮẲẴẶÂẦẤẨẪẬ", 'a'),
    ("èéẻẽẹêềếểễệ", 'e'),
    ("ÈÉẺẼẸÊỀẾỂỄỆ", 'e'),
    ("ìíỉĩị", 'i'),
    ("ÌÍỈĨỊ", 'i'),
    ("òóỏõọôồốổỗộơờớởỡợ", 'o'),
    ("ÒÓỎÕỌÔỒỐỔỖỘƠỜỚỞỠỢ", 'o'),
    ("ùúủũụưừứửữự", 'u'),
    ("ÙÚỦŨỤƯỪỨỬỮỰ", 'u'),
    ("ỳýỷỹỵ", 'y'),
    ("ỲÝỶỸỴ", 'y'),
    ("đ", 'd'),
    ("Đ", 'd'),
];

/// Bỏ dấu tiếng Việt, chữ thường
pub fn plain(s: &str) -> String {
    s.chars()
        .map(|c| VI.iter().find(|(set, _)| set.contains(c)).map(|x| x.1).unwrap_or(c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Ô tìm: không phân biệt dấu, bỏ khoảng trắng
pub fn matches(q: &str, label: &str) -> bool {
    let k = |s: &str| plain(s).split_whitespace().collect::<String>();
    k(label).contains(&k(q))
}

pub fn settings_path() -> PathBuf {
    let base = if IS_WIN {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default()
    } else {
        home().join("Library/Application Support")
    };
    base.join("Kleaner").join("settings.json")
}

pub fn home() -> PathBuf {
    std::env::var_os(if IS_WIN { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default()
}

/// settings.json dùng chung với bản Python
pub fn prefs() -> Map<String, Value> {
    std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn set_pref(key: &str, value: Value) {
    let mut m = prefs();
    m.insert(key.into(), value);
    let p = settings_path();
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let _ = std::fs::write(p, serde_json::to_string(&m).unwrap_or_default());
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default()
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[cfg(windows)]
fn shell(verb: &str, file: &str, params: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let (v, f, p) = (wide(verb), wide(file), wide(params));
    let r = unsafe { ShellExecuteW(std::ptr::null_mut(), v.as_ptr(), f.as_ptr(), p.as_ptr(), std::ptr::null(), SW_SHOWNORMAL) };
    r as isize > 32
}

pub fn open_path(path: &str, select: bool) {
    let path = crate::disk::hf_display_path(path);
    #[cfg(windows)]
    {
        if select {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.replace('/', "\\"))).spawn();
        } else {
            shell("open", path, "");
        }
    }
    #[cfg(not(windows))]
    {
        let mut c = std::process::Command::new("open");
        if select {
            c.arg("-R");
        }
        let _ = c.arg(path).spawn();
    }
}

pub fn is_admin() -> bool {
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0
    }
    #[cfg(not(windows))]
    false
}

/// Mở lại Kleaner với quyền admin (UAC). true nếu user đồng ý
pub fn relaunch_as_admin(arg: &str) -> bool {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().unwrap_or_default();
        shell("runas", &exe.to_string_lossy(), arg)
    }
    #[cfg(not(windows))]
    {
        let _ = arg;
        false
    }
}

/// Dung lượng thật trên ổ (macOS: theo block, file thưa/iCloud không tính khống)
pub fn disk_bytes(md: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        md.blocks() * 512
    }
    #[cfg(not(unix))]
    md.len()
}

/// Tổng dung lượng thư mục, không đi theo symlink/junction
pub fn dir_size(path: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(path) else { return 0 };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(md) if md.is_symlink() => 0,
            Ok(md) if md.is_dir() => dir_size(&e.path()),
            Ok(md) => disk_bytes(&md),
            Err(_) => 0,
        })
        .sum()
}

/// Bỏ đường dẫn con khi đã có thư mục cha trong danh sách
pub fn top_level(paths: &[String]) -> Vec<String> {
    let mut v: Vec<&String> = paths.iter().collect();
    v.sort_by_key(|p| p.len());
    v.dedup();
    let mut out: Vec<String> = Vec::new();
    for p in v {
        if !out.iter().any(|q| p.starts_with(&format!("{q}\\")) || p.starts_with(&format!("{q}/"))) {
            out.push(p.clone());
        }
    }
    out
}

/// Chạy việc nặng ở luồng nền rồi gọi done trên luồng giao diện
pub fn bg<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + Send + 'static) {
    std::thread::spawn(move || {
        let r = work();
        let _ = slint::invoke_from_event_loop(move || done(r));
    });
}

pub fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

#[derive(Default)]
pub struct Ask {
    pub title: String,
    pub body: String,
    pub lines: Vec<String>,
    pub ok: String,
    pub danger: bool,
    pub require: String,
}

/// Hộp xác nhận thay confirm(); done(true) khi người dùng đồng ý
pub fn confirm(ui: &AppWindow, a: Ask, done: impl FnOnce(bool) + 'static) {
    PENDING.with(|p| *p.borrow_mut() = Some(Box::new(done)));
    let c = ui.global::<Confirm>();
    c.set_title(a.title.into());
    c.set_body(a.body.into());
    c.set_lines(model(a.lines.into_iter().map(SharedString::from).collect()));
    c.set_ok(a.ok.into());
    c.set_danger(a.danger);
    c.set_require(a.require.into());
    c.set_typed("".into());
    c.set_open(true);
}

pub fn init(ui: &AppWindow) {
    let u = ui.global::<Util>();
    u.on_fmt_size(|b| fmt_size(b.max(0.0) as u64).into());
    u.on_size_num(|b| fmt_size(b.max(0.0) as u64).split(' ').next().unwrap_or("").into());
    u.on_size_unit(|b| fmt_size(b.max(0.0) as u64).split(' ').nth(1).unwrap_or("").into());
    u.on_fmt_num(|n| fmt_num(n.max(0.0) as u64).into());
    u.on_size_num_as(|v, r| num_as(v as f64, r as f64).into());
    ui.global::<Work>().on_stop(|| STOPPER.with(|s| s.borrow().as_ref().map(|f| f())).unwrap_or_default());
    u.on_matches(|q, l| matches(&q, &l));
    u.on_label_of(|opts, v| opts.iter().find(|o| o.value == v).map(|o| o.label).unwrap_or_default());
    u.on_first_match(|opts, q| opts.iter().find(|o| matches(&q, &o.label)).map(|o| o.value).unwrap_or_default());
    u.on_open_path(|p, sel| open_path(&p, sel));
    let c = ui.global::<Confirm>();
    c.on_same(|a, b| plain(a.trim()) == plain(b.trim()));
    c.on_done(|ok| {
        if let Some(f) = PENDING.with(|p| p.borrow_mut().take()) {
            f(ok);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(fmt_size(512), "512 B");
        assert_eq!(fmt_size(1536), "1.5 KB");
        assert_eq!(fmt_size(3 * 1024 * 1024 * 1024), "3.00 GB");
        assert_eq!(fmt_num(1234567), "1,234,567");
        assert_eq!(num_as(2.5 * 1073741824.0, 4.0 * 1073741824.0), "2.50");
        assert_eq!(num_as(512.0 * 1024.0, 3.0 * 1048576.0), "0.5");
        assert!(matches("dọn nh", "Dọn nhanh"));
        assert!(matches("donnhanh", "Dọn nhanh"));
        assert!(!matches("xyz", "Dọn nhanh"));
        assert_eq!(top_level(&["C:\\a\\b".into(), "C:\\a".into(), "C:\\ab".into()]), vec!["C:\\a", "C:\\ab"]);
    }
}
