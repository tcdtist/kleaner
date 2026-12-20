// Copyright (c) 2026 SONBEAT. All rights reserved. Kleaner License, see LICENSE.
//! Dọn chuyên sâu + Cây thư mục
mod api;
mod delete;
pub mod elevated;
mod hf;
mod mft;
mod page;
mod projects;
mod risk;
mod rules;
mod scan;
mod view;

pub fn hf_display_path(path: &str) -> &str {
    hf::display_path(path)
}

use crate::AppWindow;

pub fn init(ui: &AppWindow) {
    page::init(ui);
}

/// Chạy ở chế độ helper (quyền admin): `--helper <port> <token>`, trả mã thoát
pub fn helper_mode() -> Option<i32> {
    let a: Vec<String> = std::env::args().collect();
    let i = a.iter().position(|x| x == "--helper")?;
    Some(match (a.get(i + 1).and_then(|p| p.parse().ok()), a.get(i + 2)) {
        (Some(port), Some(tok)) => elevated::serve(port, tok),
        _ => 2,
    })
}

pub fn shutdown() {
    api::cancel();
    elevated::close();
}
