//! User settings (language, theme, hide-empty switch), persisted to
//! `%APPDATA%\JumpListEdit\settings.ini`, plus Windows environment probes
//! (display language, app dark mode) via raw Win32 FFI — the same style
//! as `apps.rs`.

use std::path::PathBuf;

use crate::i18n::Lang;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ThemePref {
    Light,
    Dark,
    System,
}

#[derive(Clone, Copy)]
pub struct Settings {
    pub lang: Lang,
    pub theme: ThemePref,
    pub hide_empty: bool,
    /// Entry-table column widths; all zeros (default) means auto layout
    /// where the two path columns share the leftover width. Written once
    /// the user drags a column boundary in the table header.
    pub col_widths: [f32; 6],
    /// Last window rect [outer_x, outer_y, inner_w, inner_h]; all zeros
    /// (default) means never saved, keep the stock layout.
    pub win_rect: [f32; 4],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            lang: windows_display_lang(),
            theme: ThemePref::System,
            hide_empty: true,
            col_widths: [0.0; 6],
            win_rect: [0.0; 4],
        }
    }
}

fn settings_path() -> PathBuf {
    let mut p = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    p.push("JumpListEdit");
    p.push("settings.ini");
    p
}

/// Settings location used by older builds, read once so existing
/// user preferences survive the rename.
fn legacy_settings_path() -> PathBuf {
    let mut p = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    p.push("jledit");
    p.push("settings.ini");
    p
}

fn lang_str(l: Lang) -> &'static str {
    match l {
        Lang::Zh => "zh",
        Lang::En => "en",
    }
}

fn theme_str(t: ThemePref) -> &'static str {
    match t {
        ThemePref::Light => "light",
        ThemePref::Dark => "dark",
        ThemePref::System => "system",
    }
}

/// Load settings; on first run (no file yet) fall back to the Windows
/// display language for `lang`.
pub fn load() -> Settings {
    let mut path = settings_path();
    if !path.exists() {
        let legacy = legacy_settings_path();
        if legacy.exists() {
            path = legacy;
        }
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return Settings::default();
    };
    let mut s = Settings::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('[') || line.starts_with(';') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        match (k, v) {
            ("lang", "zh") => s.lang = Lang::Zh,
            ("lang", "en") => s.lang = Lang::En,
            ("theme", "light") => s.theme = ThemePref::Light,
            ("theme", "dark") => s.theme = ThemePref::Dark,
            ("theme", "system") => s.theme = ThemePref::System,
            ("hide_empty", "1") => s.hide_empty = true,
            ("hide_empty", "0") => s.hide_empty = false,
            ("col_widths", v) => {
                let vals: Vec<f32> = v.split(',').filter_map(|p| p.trim().parse().ok()).collect();
                if vals.len() == 6 {
                    s.col_widths = [vals[0], vals[1], vals[2], vals[3], vals[4], vals[5]];
                }
            }
            ("win_rect", v) => {
                let vals: Vec<f32> = v.split(',').filter_map(|p| p.trim().parse().ok()).collect();
                if vals.len() == 4 {
                    s.win_rect = [vals[0], vals[1], vals[2], vals[3]];
                }
            }
            _ => {}
        }
    }
    s
}

pub fn save(s: &Settings) {
    let path = settings_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = format!(
        "[general]\nlang = {}\ntheme = {}\nhide_empty = {}\ncol_widths = {}\nwin_rect = {}\n",
        lang_str(s.lang),
        theme_str(s.theme),
        if s.hide_empty { 1 } else { 0 },
        s.col_widths.iter().map(|w| w.to_string()).collect::<Vec<_>>().join(","),
        s.win_rect.iter().map(|w| w.to_string()).collect::<Vec<_>>().join(",")
    );
    let _ = std::fs::write(path, text);
}

// ---------------------------------------------------------------- Windows probes

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetUserDefaultLocaleName(lplocaleidname: *mut u16, cchlocaleidname: i32) -> i32;
}

/// Display language of the current user account: `Lang::Zh` when the
/// locale name starts with "zh", otherwise `Lang::En`.
pub fn windows_display_lang() -> Lang {
    let mut buf = [0u16; 64];
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return Lang::En;
    }
    let name = String::from_utf16_lossy(&buf[..n as usize]);
    if name.to_ascii_lowercase().starts_with("zh") {
        Lang::Zh
    } else {
        Lang::En
    }
}

