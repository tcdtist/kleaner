// Copyright (c) 2026 SONBEAT. All rights reserved. Kleaner License, see LICENSE.
use super::hf;
use super::projects::{STALE_DAYS, Why, in_repo, stale, unused};
use super::scan::{DiskTree, SEP, basename, dirname, system_drive, under};
use crate::util::{IS_MAC, IS_WIN, home, tr};
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

pub const BUILD: &str = "Build code";
pub const CACHE: &str = "Cache lập trình";
pub const AI: &str = "AI & model";
pub const VM: &str = "Docker / máy ảo";
pub const GAME: &str = "Game";
pub const DL: &str = "Tải về & bộ cài";
pub const MEDIA: &str = "Video";
pub const SYS: &str = "Hệ thống";
pub const GROUP_ORDER: [&str; 8] = [BUILD, CACHE, AI, VM, DL, MEDIA, GAME, SYS];

type Check = Box<dyn Fn(&str) -> bool + Send + Sync>;
type Pick = fn(&str) -> (bool, Why);

pub struct Rule {
    re: Regex,
    pub text: &'static str,
    pub group: &'static str,
    pub deletable: bool,
    pub default: bool,
    check: Option<Check>,
    pick: Option<Pick>,
}

static DS_VER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:([A-Za-z]+\d+,\d+)\s+)?(\d+(?:\.\d+)*)").unwrap());

fn ds_key(name: &str) -> (String, Vec<u64>) {
    DS_VER.captures(name).map_or_else(Default::default, |c| {
        let v = c[2].split('.').map(|x| x.parse().unwrap_or(0)).collect();
        (c.get(1).map_or("", |m| m.as_str()).to_string(), v)
    })
}

/// Đã có bản iOS mới hơn cho cùng đời máy thì bản này không dùng nữa
fn old_device_support(path: &str) -> bool {
    let (model, ver) = ds_key(&basename(path));
    let Ok(rd) = std::fs::read_dir(dirname(path)) else { return false };
    let sibs: Vec<_> = rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| ds_key(&e.file_name().to_string_lossy())).collect();
    !ver.is_empty() && sibs.iter().any(|(m, v)| (*m == model || model.is_empty()) && *v > ver)
}

fn device_pick(p: &str) -> (bool, Why) {
    if old_device_support(p) { (true, Why("đã có bản mới hơn", 0)) } else { (false, Why("bản mới nhất, nên giữ", 0)) }
}

fn near(rel: &'static [&'static str]) -> Check {
    Box::new(move |p| rel.iter().any(|r| Path::new(p).join(r).exists()))
}

static APP_AREA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\\(appdata|program files[^\\]*|programdata|windows|library|bin|steamapps|epic games|riot games|xboxgames|system volume information|\$[^\\]*|\.[^\\]+|[^\\]+\.app)\\").unwrap()
});
static SETUP_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)setup|install|update|x64|x86|amd64|arm64|win64|win32|\d+\.\d+").unwrap());

/// Chỗ của app (AppData, Program Files, bin, thư mục ẩn .xxx, Library, .app): file lẻ ở đây là của app
fn app_area(p: &str) -> bool {
    APP_AREA.is_match(&p.replace('/', "\\"))
}

static RUNTIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\\(node_modules|site-packages|\.?venv[^\\]*)\\|\.(dll|lib|pdb|pyd|so(\.\d+)*|dylib|sys)$").unwrap()
});

/// Tệp của người dùng
pub fn user_file(p: &str) -> bool {
    !app_area(p) && !RUNTIME.is_match(&p.replace('/', "\\")) && can_delete(p, true)
}

fn outside_apps() -> Option<Check> {
    Some(Box::new(|p| !app_area(p)))
}

/// Bộ cài: tên giống bộ cài, ngoài chỗ của app, không có .dll cùng thư mục
fn installer() -> Option<Check> {
    Some(Box::new(|p| {
        !app_area(p)
            && SETUP_NAME.is_match(&basename(p))
            && !Path::new(p).parent().and_then(|d| std::fs::read_dir(d).ok()).is_some_and(|it| {
                it.flatten().any(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("dll")))
            })
    }))
}

fn repo_and(rel: &'static [&'static str]) -> Check {
    let n = near(rel);
    Box::new(move |p| in_repo(p) && n(p))
}

const SHARED: &str = "Kho thư viện dùng chung mọi dự án, nên giữ (xoá là dự án nào cũng phải tải lại)";

fn rule(p: &str, text: &'static str, group: &'static str, del: bool, check: Option<Check>, pick: Option<Pick>) -> Rule {
    Rule { re: Regex::new(&format!("(?i){p}")).unwrap(), text, group, deletable: del, default: false, check, pick }
}

static HF_MODEL_RULE: LazyLock<Rule> = LazyLock::new(|| {
    rule(
        r"\\\.cache\\huggingface\\hub\\(models|datasets|spaces)--[^\\]+$",
        "Model tải về, tải lại khi cần",
        AI,
        true,
        Some(Box::new(hf::is_hf_model_dir)),
        None,
    )
});

static HF_ORPHAN_RULE: LazyLock<Rule> = LazyLock::new(|| {
    rule(
        r"\\\.cache\\huggingface\\hub\\blobs#orphans$",
        "Blob mồ côi HuggingFace (không còn model nào dùng)",
        AI,
        true,
        Some(Box::new(|p: &str| hf::parse_orphan_path(p).is_some())),
        None,
    )
});

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let s = Some(stale as Pick);
    let u = Some(unused as Pick);
    vec![
        rule(r"\\node_modules$", "Thư viện npm, npm install lại khi cần", BUILD, true, Some(repo_and(&["../package.json"])), s),
        rule(r"\\target$", "Build Rust/Java, như cargo clean", BUILD, true, Some(repo_and(&["../Cargo.toml", "../pom.xml", "CACHEDIR.TAG"])), s),
        rule(r"\\build$", "Build Flutter/Gradle, build lại được", BUILD, true, Some(repo_and(&["../pubspec.yaml", "../build.gradle", "../build.gradle.kts"])), s),
        rule(r"\\(\.next|\.turbo|\.parcel-cache|\.dart_tool)$", "Cache build, tạo lại khi build", BUILD, true, Some(Box::new(in_repo)), s),
        rule(r"\\dist\d*$", "Bản đóng gói, build lại được", BUILD, true, Some(repo_and(&["../package.json"])), None),
        rule(r"\\library\\developer\\xcode\\deriveddata$", "Build Xcode dùng chung mọi dự án, tạo lại khi build", BUILD, true, None, None),
        rule(r"\\library\\developer\\xcode\\archives$", "Bản archive Xcode cũ", BUILD, true, None, None),
        rule(r"\\library\\developer\\xcode\\(ios|watchos|tvos|visionos) devicesupport\\[^\\]+$", "Symbol debug máy thật, Xcode chép lại khi cắm máy", CACHE, true, None, Some(device_pick)),
        rule(r"\\library\\developer\\coresimulator\\devices$", "Simulator iOS: dọn bằng xcrun simctl delete unavailable", VM, false, None, None),
        rule(r"\\library\\caches\\(homebrew|cocoapods|pip|yarn|go-build|jetbrains)$", SHARED, CACHE, true, None, None),
        rule(r"docker\.raw$|\\library\\containers\\com\.docker\.docker$", "Ổ ảo Docker Desktop: dọn ở Dọn nhanh, mục Docker, ổ tự co lại", VM, false, None, None),
        rule(r"\\application support\\com\.docker\.install\\in_progress$", "Bản cập nhật Docker tải dở", DL, true, None, None),
        rule(
            r"\\(\.gradle|\.nuget\\packages|\.cargo\\registry|go\\pkg\\mod|\.m2\\repository|\.pub-cache|uv\\cache|pip\\cache|yarn\\cache|pnpm\\store|npm-cache)$",
            SHARED, CACHE, true, None, None,
        ),
        rule(r"\\workspacestorage$", "Dữ liệu workspace cũ của VS Code/Cursor", CACHE, true, None, None),
        rule(r"\\\.rustup$", "Toolchain Rust: gỡ bản cũ bằng rustup toolchain uninstall", CACHE, false, None, None),
        rule(r"\\\.cache\\huggingface\\hub\\(models|datasets|spaces)--[^\\]+$", "Model tải về, tải lại khi cần", AI, true, Some(Box::new(hf::is_hf_model_dir)), None),
        rule(r"\\\.cache\\huggingface\\hub\\blobs#orphans$", "Blob mồ côi HuggingFace (không còn model nào dùng)", AI, true, Some(Box::new(|p: &str| hf::parse_orphan_path(p).is_some())), None),
        rule(r"\\\.cache\\(huggingface|torch|whisper)$|\\ollama\\models$|\\\.lmstudio\\models$", "Model tải về, tải lại khi cần", AI, true, None, u),
        rule(r"\\\.?venv[\w\-\.]*$", "Môi trường Python, tạo lại bằng pip install", AI, true, Some(Box::new(|p: &str| !app_area(p) && Path::new(p).join("pyvenv.cfg").exists())), s),
        rule(r"\.(pt|pth|safetensors|gguf|ckpt|onnx|engine|plan|trt)$", "File model AI", AI, true, outside_apps(), u),
        rule(r"\\appdata\\local\\docker$|docker_data\.vhdx$|ext4\.vhdx$", "Docker/WSL: tích để thu nhỏ, không xoá dữ liệu", VM, false, None, None),
        rule(r"\.(vhdx?|vmdk|vdi)$", "Ổ đĩa ảo, chỉ bỏ cùng máy ảo đó", VM, false, None, None),
        rule(r"\\system-images\\[^\\]+$", "Image Android emulator, tải lại qua SDK Manager", VM, true, None, None),
        rule(r"\\\.android\\avd\\[^\\]+\.avd$", "Máy ảo Android (AVD)", VM, true, None, None),
        rule(r"\\(steamapps\\common|epic games|riot games)\\[^\\]+$", "Game: gỡ trong Steam/launcher", GAME, false, None, None),
        rule(r"\\(appdata\\local\\temp|windows\\temp|\$recycle\.bin)$", "Dọn ở màn chính", SYS, false, None, None),
        rule(r"\\windows\\(winsxs|installer)$", "Hệ thống: dùng Disk Cleanup", SYS, false, None, None),
        rule(r"\\hiberfil\.sys$", "Ngủ đông: tắt bằng powercfg /h off", SYS, false, None, None),
        rule(r"\\(pagefile|swapfile)\.sys$", "Bộ nhớ ảo của Windows", SYS, false, None, None),
        rule(r"\\appdata\\local\\capcut$", "CapCut: xoá dự án cũ trong app", MEDIA, false, None, None),
        rule(r"\\downloads\\[^\\]+$", "Nằm trong Downloads", DL, true, outside_apps(), None),
        rule(r"\.exe$", "Bộ cài / file nén", DL, true, installer(), None),
        rule(r"\.(iso|msi|zip|rar|7z|dmg)$", "Bộ cài / file nén", DL, true, outside_apps(), None),
        rule(r"\.(mp4|mov|mkv|avi)$", "Video lớn", MEDIA, true, outside_apps(), None),
    ]
});

/// normcase: Windows thì chữ thường, gạch chéo ngược
pub fn ncase(p: &str) -> String {
    if IS_WIN { p.replace('/', "\\").to_lowercase() } else { p.to_string() }
}

/// normcase(abspath(p))
pub fn nabs(p: &str) -> String {
    let a = std::path::absolute(p).map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|_| p.to_string());
    let mut s = ncase(&a);
    while s.len() > 1 && s.ends_with(SEP) && !s.ends_with(":\\") {
        s.pop();
    }
    s
}

fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_default()
}

fn join(a: &str, b: &str) -> String {
    Path::new(a).join(b).to_string_lossy().into_owned()
}

pub static HOME: LazyLock<String> = LazyLock::new(|| home().to_string_lossy().into_owned());

static NO_DELETE: LazyLock<Vec<String>> = LazyLock::new(|| {
    let la = env("LOCALAPPDATA");
    let mut v: Vec<String> = [
        env("WINDIR"), env("ProgramFiles"), env("ProgramFiles(x86)"), env("ProgramW6432"), env("ProgramData"),
        join(&la, "Programs"), join(&la, "Microsoft"), join(&la, "Packages"),
    ]
    .into_iter()
    .chain(["/System", "/Library", "/Applications", "/usr", "/bin", "/sbin"].map(String::from))
    .filter(|p| !p.is_empty())
    .map(|p| nabs(&p))
    .collect();
    for (b, d) in [(env("APPDATA"), "Microsoft"), (HOME.clone(), ".ssh"), (HOME.clone(), ".gnupg"), (HOME.clone(), "Library/Keychains")] {
        if !b.is_empty() {
            v.push(ncase(&join(&b, d)));
        }
    }
    v
});

static USERS: LazyLock<String> = LazyLock::new(|| ncase(&dirname(&HOME)));

static KEEP: LazyLock<Vec<String>> = LazyLock::new(|| {
    let dirs = ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos", "Movies", "OneDrive", "AppData", "Library"];
    [HOME.clone(), env("APPDATA"), env("LOCALAPPDATA")]
        .into_iter()
        .chain(dirs.iter().map(|d| join(&HOME, d)))
        .filter(|p| !p.is_empty())
        .map(|p| nabs(&p))
        .collect()
});

static CLOUD: LazyLock<Vec<String>> = LazyLock::new(|| {
    if IS_MAC { ["CloudStorage", "Mobile Documents"].iter().map(|d| ncase(&join(&join(&HOME, "Library"), d))).collect() } else { vec![] }
});

pub const CLOUD_NOTE: &str = "Đồng bộ iCloud/Dropbox: xoá là mất trên mây. Trống ổ: chuột phải → Remove Download trong Finder";

pub fn in_cloud(path: &str) -> bool {
    let n = nabs(path);
    CLOUD.iter().any(|c| n == *c || under(&n, c))
}

pub fn rule_for(path: &str) -> Option<&'static Rule> {
    if in_cloud(path) {
        return None;
    }
    let p = path.replace('/', "\\");
    let r = RULES.iter().find(|r| r.re.is_match(&p))?;
    r.check.as_ref().is_none_or(|c| c(path)).then_some(r)
}

pub fn hint(path: &str) -> String {
    if in_cloud(path) {
        return tr(CLOUD_NOTE);
    }
    rule_for(path).map(|r| tr(r.text)).unwrap_or_default()
}

/// Gốc ổ, symlink, junction, điểm gắn ổ
pub fn is_mount_or_link(path: &str) -> bool {
    let p = Path::new(path);
    let Ok(md) = std::fs::symlink_metadata(p) else { return false };
    if md.is_symlink() || p.parent().is_none() {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(pm) = std::fs::symlink_metadata(p.parent().unwrap()) {
            return md.dev() != pm.dev() || md.ino() == pm.ino();
        }
    }
    false
}

/// manual: user tự chọn trong Cây thư mục, bỏ qua luật nhưng vẫn chặn hệ thống
pub fn can_delete(path: &str, manual: bool) -> bool {
    if in_cloud(path) {
        return false;
    }
    if !manual && !rule_for(path).is_some_and(|r| r.deletable) {
        return false;
    }
    let n = nabs(path);
    let sysd = n.starts_with(&ncase(&system_drive()));
    let depth = n.trim_matches(SEP).matches(SEP).count();
    if NO_DELETE.iter().any(|f| n == *f || under(&n, f)) || depth < if sysd || !manual { 2 } else { 1 } {
        return false;
    }
    if dirname(&n) == *USERS || manual && KEEP.iter().any(|k| *k == n || under(k, &n)) {
        return false;
    }
    if hf::parse_orphan_path(path).is_some() {
        return !is_mount_or_link(hf::display_path(path));
    }
    !is_mount_or_link(path) && Path::new(path).exists()
}

pub struct Suggestion {
    pub path: String,
    pub size: u64,
    pub rule: &'static Rule,
    pub deletable: bool,
    pub default: bool,
    pub why: Why,
    pub note_override: Option<String>,
}

impl Suggestion {
    pub fn note(&self) -> String {
        if let Some(n) = &self.note_override {
            return n.clone();
        }
        let w = if self.why.0.is_empty() { String::new() } else { format!(" · {}", self.why.text()) };
        tr(self.rule.text) + &w
    }
}

/// Chỗ có luật khớp, lớn trước, bỏ mục con nằm trong mục đã lấy
pub fn suggestions(tree: &DiskTree, limit: usize) -> Vec<Suggestion> {
    let mut cands: Vec<(u64, &str, bool)> = tree
        .sizes
        .iter()
        .filter(|(p, _)| **p != tree.root)
        .map(|(p, s)| (*s, p.as_str(), false))
        .chain(tree.big_files.iter().map(|(s, p, _)| (*s, p.as_str(), true)))
        .collect();
    cands.sort_by(|a, b| b.cmp(a));
    let has_hf = cands.iter().any(|(_, p, _)| hf::is_hf_root(p));
    let mut picked: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for (size, path, _) in cands {
        if picked.iter().any(|q| under(path, q)) {
            continue;
        }
        if hf::is_hf_root(path) {
            if let Some(report) = hf::scan_hub(path, STALE_DAYS) {
                picked.push(path);
                for m in &report.models {
                    let display_size = if m.shared_size > 0 { m.exclusive_size } else { m.unique_size };
                    out.push(Suggestion {
                        path: m.path.clone(),
                        size: display_size,
                        rule: &HF_MODEL_RULE,
                        deletable: can_delete(&m.path, false),
                        default: m.stale,
                        why: Why::default(),
                        note_override: Some(hf::format_model_note(m)),
                    });
                }
                if report.orphan_size > 0 && report.orphan_count > 0 {
                    out.push(Suggestion {
                        path: report.orphan_path.clone(),
                        size: report.orphan_size,
                        rule: &HF_ORPHAN_RULE,
                        deletable: can_delete(&report.orphan_path, false),
                        default: report.orphan_stale,
                        why: Why::default(),
                        note_override: Some(hf::format_orphan_note(
                            report.orphan_count,
                            report.orphan_last_used,
                            report.orphan_stale,
                            report.orphan_idle_days,
                        )),
                    });
                }
                continue;
            }
        }
        let Some(r) = rule_for(path) else { continue };
        picked.push(path);
        let (default, why) = r.pick.map_or((r.default, Why::default()), |f| f(path));
        out.push(Suggestion { path: path.to_string(), size, rule: r, deletable: can_delete(path, false), default, why, note_override: None });
        if !has_hf && out.len() >= limit {
            break;
        }
    }
    if has_hf {
        out.sort_by(|a, b| b.size.cmp(&a.size));
        out.truncate(limit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_files_are_not_junk() {
        for p in [
            r"C:\Users\u\AppData\Local\Discord\app-1.0\Discord.exe",
            r"C:\Users\u\AppData\Local\Discord\Update.exe",
            r"C:\Users\u\go\bin\sqlc.exe",
            r"C:\Users\u\.local\bin\claude.exe",
            r"D:\Tools\yt-dlp.exe",
            r"C:\Users\u\AppData\Roaming\App\models\voice.onnx",
            r"C:\Users\u\AppData\Local\App\downloads\pack",
            r"C:\Users\u\AppData\Local\App\cache\intro.mp4",
            "/Applications/Foo.app/Contents/Resources/model.onnx",
            "/Users/u/Library/Application Support/Foo/data.zip",
        ] {
            assert!(rule_for(p).is_none(), "{p}");
        }
        for p in [r"D:\Setup\ChromeSetup.exe", r"D:\AI\models\sdxl.safetensors", r"D:\Videos\trip.mp4", "/Users/u/Downloads/Foo.dmg"] {
            assert!(rule_for(p).is_some(), "{p}");
        }
    }

    #[test]
    fn user_files() {
        for p in [
            r"C:\pagefile.sys",
            r"C:\$Recycle.Bin\S-1\$R1.mp4",
            r"D:\SteamLibrary\steamapps\common\G\a.pak",
            r"D:\Epic Games\Fortnite\FortniteGame\Content\Paks\a.pak",
            r"C:\Users\u\AppData\Local\Docker\wsl\disk\docker_data.vhdx",
            r"C:\Users\u\.android\avd\x.img",
            r"C:\Users\u\KICK-AI\venv-x\Lib\site-packages\torch\lib\dnnl.lib",
            r"D:\w\node-gpu\node_modules\ort\x64\nvinfer_10.dll",
            r"D:\w\ort\lib\onnxruntime.pdb",
        ] {
            assert!(!user_file(p), "{p}");
        }
        let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("user_file_test.bin");
        std::fs::write(&f, b"x").unwrap();
        assert!(user_file(&f.to_string_lossy()));
        let _ = std::fs::remove_file(f);
    }
}
