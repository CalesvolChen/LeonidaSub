//! Pure-Rust multilingual text shaping and straight-RGBA8 outline/shadow rasterizer.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use cosmic_text::{
    fontdb::{Database, Source},
    Align, Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap,
};
use leonida_core::i18n::Locale;

const MAX_FALLBACK_FONT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 8;
const MAX_SCAN_FILES: usize = 2048;
const HOST_RUNTIME_FONT_DIRS: &[&str] = &[
    "/run/host/fonts",
    "/run/host/usr/share/fonts",
    "/run/host/local-fonts",
    "/usr/share/steam/fonts",
    "/usr/share/fonts",
    "/usr/local/share/fonts",
];
const WINDOWS_CORE_FONTS: &[(&str, &str)] = &[
    ("msyh.ttc", "Microsoft YaHei"),
    ("msjh.ttc", "Microsoft JhengHei"),
    ("YuGothM.ttc", "Yu Gothic"),
    ("malgun.ttf", "Malgun Gothic"),
    ("leelawui.ttf", "Leelawadee UI"),
    ("segoeui.ttf", "Segoe UI"),
    ("tahoma.ttf", "Tahoma"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FontRole {
    #[default]
    NativeSubtitle,
    Ui,
}

#[derive(Debug, Clone)]
pub struct StyledLine {
    pub text: String,
    pub font_size: f32,
    pub line_height: f32,
    pub color: [u8; 4],
    pub bold: bool,
    pub align: TextAlign,
    pub font_role: FontRole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl From<TextAlign> for Align {
    fn from(value: TextAlign) -> Self {
        match value {
            TextAlign::Left => Align::Left,
            TextAlign::Center => Align::Center,
            TextAlign::Right => Align::Right,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct OutlineStyle {
    pub radius_px: i32,
    pub color: [u8; 4],
    pub shadow_dx: i32,
    pub shadow_dy: i32,
    pub shadow_color: [u8; 4],
}

impl Default for OutlineStyle {
    fn default() -> Self {
        Self {
            radius_px: 2,
            color: [0, 0, 0, 220],
            shadow_dx: 1,
            shadow_dy: 2,
            shadow_color: [0, 0, 0, 140],
        }
    }
}

#[derive(Debug, Clone)]
pub struct RasterBitmap {
    pub width: u32,
    pub height: u32,
    /// Tight bounding-box straight (non-premultiplied) RGBA8 pixels, row-major.
    pub rgba: Vec<u8>,
}

pub struct TextRasterizer {
    locale: String,
    native_font_path: Option<PathBuf>,
    native_font_family: Option<String>,
    ui_font_family: Option<String>,
    loaded_custom_family: Option<String>,
    font_system: FontSystem,
    swash_cache: SwashCache,
}

impl Default for TextRasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl TextRasterizer {
    pub fn new() -> Self {
        Self::with_locale("en")
    }

    pub fn with_locale(language: &str) -> Self {
        let locale = map_language_to_bcp47(language).to_owned();
        let (db, loaded_custom_family) = build_font_database(None);
        let font_system = FontSystem::new_with_locale_and_db(locale.clone(), db);
        Self {
            locale,
            native_font_path: None,
            native_font_family: None,
            ui_font_family: None,
            loaded_custom_family,
            font_system,
            swash_cache: SwashCache::new(),
        }
    }

    pub fn locale(&self) -> &str {
        &self.locale
    }

    pub fn loaded_custom_family(&self) -> Option<&str> {
        self.loaded_custom_family.as_deref()
    }

    pub fn set_locale(&mut self, language: &str) -> bool {
        let target = map_language_to_bcp47(language);
        if self.locale == target {
            return false;
        }
        let db = std::mem::replace(self.font_system.db_mut(), Database::new());
        self.font_system = FontSystem::new_with_locale_and_db(target.to_owned(), db);
        self.swash_cache = SwashCache::new();
        self.locale = target.to_owned();
        true
    }

    pub fn set_fonts(
        &mut self,
        native_path: Option<&Path>,
        native_family: Option<&str>,
        ui_family: Option<&str>,
    ) -> bool {
        let native_path = normalize_path_opt(native_path);
        let native_family = normalize_opt(native_family);
        let ui_family = normalize_opt(ui_family);
        let path_changed = self.native_font_path != native_path;
        let family_changed =
            self.native_font_family != native_family || self.ui_font_family != ui_family;
        if !path_changed && !family_changed {
            return false;
        }
        if path_changed {
            let (db, loaded_custom_family) = build_font_database(native_path.as_deref());
            self.font_system = FontSystem::new_with_locale_and_db(self.locale.clone(), db);
            self.native_font_path = native_path;
            self.loaded_custom_family = loaded_custom_family;
        }
        self.swash_cache = SwashCache::new();
        self.native_font_family = native_family;
        self.ui_font_family = ui_family;
        true
    }

    pub fn rasterize_lines(
        &mut self,
        lines: &[StyledLine],
        max_width: f32,
        outline: OutlineStyle,
    ) -> Option<RasterBitmap> {
        if lines.is_empty() || lines.iter().all(|l| l.text.trim().is_empty()) {
            return None;
        }

        let max_w = max_width.max(32.0);
        let pad_x = outline.radius_px.max(0) + outline.shadow_dx.abs() + 2;
        let pad_y = outline.radius_px.max(0) + outline.shadow_dy.abs() + 2;

        let mut buffers = Vec::with_capacity(lines.len());
        let mut max_line_w: f32 = 0.0;

        for line in lines {
            if line.text.is_empty() {
                continue;
            }
            let font_size = line.font_size.clamp(10.0, 96.0);
            let line_height = line.line_height.max(font_size * 1.25);
            let mut buffer =
                Buffer::new(&mut self.font_system, Metrics::new(font_size, line_height));
            buffer.set_wrap(&mut self.font_system, Wrap::WordOrGlyph);
            buffer.set_size(&mut self.font_system, Some(max_w), None);

            let family = match line.font_role {
                FontRole::NativeSubtitle => self
                    .native_font_family
                    .as_deref()
                    .or(self.loaded_custom_family.as_deref())
                    .map(Family::Name)
                    .unwrap_or(Family::SansSerif),
                FontRole::Ui => self
                    .ui_font_family
                    .as_deref()
                    .map(Family::Name)
                    .unwrap_or(Family::SansSerif),
            };
            let attrs = Attrs::new()
                .family(family)
                .weight(if line.bold {
                    Weight::SEMIBOLD
                } else {
                    Weight::NORMAL
                })
                .color(Color::rgba(
                    line.color[0],
                    line.color[1],
                    line.color[2],
                    line.color[3],
                ));
            buffer.set_text(&mut self.font_system, &line.text, attrs, Shaping::Advanced);
            for line_buf in buffer.lines.iter_mut() {
                line_buf.set_align(Some(line.align.into()));
            }
            buffer.shape_until_scroll(&mut self.font_system, false);

            for run in buffer.layout_runs() {
                max_line_w = max_line_w.max(run.line_w);
            }
            buffers.push((buffer, line.color, line_height, line.align));
        }

        if buffers.is_empty() {
            return None;
        }

        let content_w = max_line_w.ceil().clamp(1.0, max_w) as i32;

        let mut total_h: f32 = 0.0;
        let mut positioned = Vec::with_capacity(buffers.len());
        for (mut buffer, color, line_height, align) in buffers {
            if align != TextAlign::Left {
                buffer.set_size(&mut self.font_system, Some(content_w as f32), None);
                buffer.shape_until_scroll(&mut self.font_system, false);
            }
            let run_count = buffer.layout_runs().count().max(1);
            let block_h = (run_count as f32) * line_height;
            positioned.push((buffer, color, total_h));
            total_h += block_h;
        }

        let content_h = total_h.ceil().max(1.0) as i32;
        let width = (content_w + pad_x * 2).clamp(1, 4096) as usize;
        let height = (content_h + pad_y * 2).clamp(1, 4096) as usize;

        let mut fg = vec![0u8; width * height * 4];
        for (buffer, color, y_offset) in positioned {
            let base_y = pad_y + y_offset.round() as i32;
            let default_color = Color::rgba(color[0], color[1], color[2], color[3]);
            buffer.draw(
                &mut self.font_system,
                &mut self.swash_cache,
                default_color,
                |x, y, w, h, c| {
                    let a = c.a();
                    if a == 0 {
                        return;
                    }
                    let px_start = pad_x + x;
                    let py_start = base_y + y;
                    for dy in 0..h as i32 {
                        let py = py_start + dy;
                        if py < 0 || py >= height as i32 {
                            continue;
                        }
                        for dx in 0..w as i32 {
                            let px = px_start + dx;
                            if px < 0 || px >= width as i32 {
                                continue;
                            }
                            let idx = (py as usize * width + px as usize) * 4;
                            blend_straight_over(&mut fg[idx..idx + 4], [c.r(), c.g(), c.b(), a]);
                        }
                    }
                },
            );
        }

        let mut out = vec![0u8; width * height * 4];

        // 1. Soft drop shadow.
        if outline.shadow_color[3] > 0 && (outline.shadow_dx != 0 || outline.shadow_dy != 0) {
            for y in 0..height as i32 {
                let sy = y - outline.shadow_dy;
                if sy < 0 || sy >= height as i32 {
                    continue;
                }
                for x in 0..width as i32 {
                    let sx = x - outline.shadow_dx;
                    if sx < 0 || sx >= width as i32 {
                        continue;
                    }
                    let src_a = fg[(sy as usize * width + sx as usize) * 4 + 3];
                    if src_a == 0 {
                        continue;
                    }
                    let a = ((src_a as u32 * outline.shadow_color[3] as u32) / 255) as u8;
                    let idx = (y as usize * width + x as usize) * 4;
                    blend_straight_over(
                        &mut out[idx..idx + 4],
                        [
                            outline.shadow_color[0],
                            outline.shadow_color[1],
                            outline.shadow_color[2],
                            a,
                        ],
                    );
                }
            }
        }

        // 2. 8-direction soft dark outline.
        let r = outline.radius_px.clamp(0, 4);
        if r > 0 && outline.color[3] > 0 {
            const DIRS: [(i32, i32); 8] = [
                (-1, 0),
                (1, 0),
                (0, -1),
                (0, 1),
                (-1, -1),
                (1, -1),
                (-1, 1),
                (1, 1),
            ];
            for y in 0..height as i32 {
                for x in 0..width as i32 {
                    let mut max_a = 0u8;
                    for step in 1..=r {
                        for &(dx, dy) in &DIRS {
                            let sx = x + dx * step;
                            let sy = y + dy * step;
                            if sx >= 0 && sx < width as i32 && sy >= 0 && sy < height as i32 {
                                let a = fg[(sy as usize * width + sx as usize) * 4 + 3];
                                if a > max_a {
                                    max_a = a;
                                }
                            }
                        }
                    }
                    if max_a == 0 {
                        continue;
                    }
                    let a = ((max_a as u32 * outline.color[3] as u32) / 255) as u8;
                    let idx = (y as usize * width + x as usize) * 4;
                    blend_straight_over(
                        &mut out[idx..idx + 4],
                        [outline.color[0], outline.color[1], outline.color[2], a],
                    );
                }
            }
        }

        // 3. Composite foreground glyphs over outline & shadow.
        for i in (0..out.len()).step_by(4) {
            let a = fg[i + 3];
            if a > 0 {
                blend_straight_over(&mut out[i..i + 4], [fg[i], fg[i + 1], fg[i + 2], a]);
            }
        }

        Some(RasterBitmap {
            width: width as u32,
            height: height as u32,
            rgba: out,
        })
    }
}

pub fn map_language_to_bcp47(language: &str) -> &'static str {
    match Locale::resolve(language, "en") {
        Locale::ZhHans => "zh-CN",
        Locale::ZhHant => "zh-TW",
        Locale::Ja => "ja-JP",
        Locale::Ko => "ko-KR",
        Locale::Ru => "ru-RU",
        Locale::Th => "th-TH",
        Locale::Fr => "fr-FR",
        Locale::De => "de-DE",
        Locale::It => "it-IT",
        Locale::Pl => "pl-PL",
        Locale::PtBr => "pt-BR",
        Locale::Es => "es-ES",
        Locale::Es419 => "es-419",
        Locale::Tr => "tr-TR",
        Locale::En => "en-US",
    }
}

struct FontScanState {
    visited_dirs: HashSet<PathBuf>,
    loaded_files: HashSet<PathBuf>,
    files_loaded: usize,
}

impl FontScanState {
    fn from_db(db: &Database) -> Self {
        let mut loaded_files = HashSet::new();
        for face in db.faces() {
            if let Source::File(path) = &face.source {
                loaded_files.insert(path.clone());
                if let Ok(canon) = fs::canonicalize(path) {
                    loaded_files.insert(canon);
                }
            }
        }
        Self {
            visited_dirs: HashSet::new(),
            loaded_files,
            files_loaded: 0,
        }
    }
}

fn normalize_opt(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn normalize_path_opt(value: Option<&Path>) -> Option<PathBuf> {
    let path = value?;
    if path.as_os_str().is_empty() {
        return None;
    }
    match path.to_str() {
        Some(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(PathBuf::from(trimmed))
            }
        }
        None => Some(path.to_path_buf()),
    }
}

fn build_font_database(native_font_path: Option<&Path>) -> (Database, Option<String>) {
    let mut db = Database::new();
    let loaded_custom_family = native_font_path.and_then(|path| {
        let mut scan = FontScanState::from_db(&db);
        load_font_path(&mut db, path, &mut scan);
        if !path.is_file() {
            return None;
        }
        db.faces().find_map(|face| {
            face.families
                .iter()
                .map(|(name, _)| name.trim())
                .find(|name| !name.is_empty())
                .map(str::to_owned)
        })
    });
    db.load_system_fonts();
    load_fallback_fonts(&mut db);
    (db, loaded_custom_family)
}

fn load_fallback_fonts(db: &mut Database) {
    let mut scan = FontScanState::from_db(db);

    if let Some(custom) = std::env::var_os("LEONIDASUB_FONT_PATH") {
        if !custom.is_empty() {
            load_font_path(db, Path::new(&custom), &mut scan);
        }
    }

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg_config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    let xdg_data = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));

    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in HOST_RUNTIME_FONT_DIRS {
        dirs.push(PathBuf::from(dir));
    }
    if let Some(ref home_path) = home {
        dirs.push(home_path.join(".steam/root/fonts"));
        dirs.push(home_path.join(".local/share/Steam/fonts"));
        dirs.push(home_path.join(".fonts"));
    }
    if let Some(ref data_dir) = xdg_data {
        dirs.push(data_dir.join("fonts"));
    }
    dirs.extend(collect_fontconfig_dirs(
        home.as_deref(),
        xdg_config.as_deref(),
        xdg_data.as_deref(),
    ));

    for dir in dirs {
        load_font_dir_recursive(db, &dir, 0, &mut scan);
    }

    let win_fonts = Path::new("/mnt/c/Windows/Fonts");
    if win_fonts.is_dir() {
        for &(filename, family) in WINDOWS_CORE_FONTS {
            if !db_has_family(db, family) {
                load_font_file_if_reasonable(db, &win_fonts.join(filename), &mut scan);
            }
        }
    }
}

fn collect_fontconfig_dirs(
    home: Option<&Path>,
    xdg_config: Option<&Path>,
    xdg_data: Option<&Path>,
) -> Vec<PathBuf> {
    let mut conf_files = vec![
        PathBuf::from("/etc/fonts/fonts.conf"),
        PathBuf::from("/etc/fonts/local.conf"),
    ];
    if let Ok(entries) = fs::read_dir("/etc/fonts/conf.d") {
        let mut conf_d: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("conf"))
            .collect();
        conf_d.sort();
        conf_files.extend(conf_d);
    }
    if let Some(cfg) = xdg_config {
        conf_files.push(cfg.join("fontconfig/fonts.conf"));
    }

    let mut out = Vec::new();
    for conf in conf_files {
        let Ok(xml) = fs::read_to_string(&conf) else {
            continue;
        };
        let conf_dir = conf.parent();
        out.extend(parse_fontconfig_dir_tags(&xml, home, xdg_data, conf_dir));
    }
    out
}

fn parse_fontconfig_dir_tags(
    xml: &str,
    home: Option<&Path>,
    xdg_data: Option<&Path>,
    conf_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let cleaned = strip_xml_comments(xml);
    let mut out = Vec::new();
    let mut rest = cleaned.as_str();

    while let Some(open_idx) = rest.find("<dir") {
        let after_tag = &rest[open_idx + 4..];
        let Some(first_ch) = after_tag.chars().next() else {
            break;
        };
        if !matches!(first_ch, '>' | ' ' | '\t' | '\r' | '\n' | '/') {
            rest = after_tag;
            continue;
        }
        let Some(gt_idx) = after_tag.find('>') else {
            break;
        };
        let attrs = &after_tag[..gt_idx];
        let after_open = &after_tag[gt_idx + 1..];
        if attrs.trim_end().ends_with('/') {
            rest = after_open;
            continue;
        }
        let Some(close_idx) = after_open.find("</dir>") else {
            break;
        };
        let raw_path = after_open[..close_idx].trim();
        rest = &after_open[close_idx + 6..];
        if raw_path.is_empty() {
            continue;
        }
        let prefix = extract_xml_attr(attrs, "prefix");
        if let Some(resolved) =
            resolve_fontconfig_dir(raw_path, prefix.as_deref(), home, xdg_data, conf_dir)
        {
            out.push(resolved);
        }
    }
    out
}

fn strip_xml_comments(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        if let Some(end) = after.find("-->") {
            rest = &after[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn extract_xml_attr(attrs: &str, name: &str) -> Option<String> {
    let mut rest = attrs;
    while let Some(idx) = rest.find(name) {
        let before_ok = idx == 0
            || rest[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_whitespace());
        let after = &rest[idx + name.len()..];
        if !before_ok {
            rest = after;
            continue;
        }
        let trimmed = after.trim_start();
        let Some(after_eq) = trimmed.strip_prefix('=') else {
            rest = after;
            continue;
        };
        let val_start = after_eq.trim_start();
        let quote = val_start.chars().next()?;
        if quote != '"' && quote != '\'' {
            rest = after;
            continue;
        }
        let inner = &val_start[1..];
        let end = inner.find(quote)?;
        return Some(inner[..end].to_owned());
    }
    None
}

fn resolve_fontconfig_dir(
    raw: &str,
    prefix: Option<&str>,
    home: Option<&Path>,
    xdg_data: Option<&Path>,
    conf_dir: Option<&Path>,
) -> Option<PathBuf> {
    match prefix {
        Some("xdg") => xdg_data.map(|base| base.join(raw.trim_start_matches('/'))),
        Some("home") => home.map(|base| base.join(raw.trim_start_matches('/'))),
        Some("relative") => conf_dir.map(|base| base.join(raw)),
        _ => {
            if let Some(stripped) = raw.strip_prefix("~/") {
                home.map(|h| h.join(stripped))
            } else if raw == "~" {
                home.map(Path::to_path_buf)
            } else {
                Some(PathBuf::from(raw))
            }
        }
    }
}

fn load_font_path(db: &mut Database, path: &Path, scan: &mut FontScanState) {
    if path.is_file() {
        load_font_file_if_reasonable(db, path, scan);
    } else if path.is_dir() {
        load_font_dir_recursive(db, path, 0, scan);
    }
}

fn load_font_dir_recursive(db: &mut Database, dir: &Path, depth: usize, scan: &mut FontScanState) {
    if depth > MAX_SCAN_DEPTH || scan.files_loaded >= MAX_SCAN_FILES {
        return;
    }
    let Ok(canon) = fs::canonicalize(dir) else {
        return;
    };
    if !scan.visited_dirs.insert(canon) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if scan.files_loaded >= MAX_SCAN_FILES {
            return;
        }
        let path = entry.path();
        if path.is_dir() {
            load_font_dir_recursive(db, &path, depth + 1, scan);
        } else if is_font_file(&path) {
            load_font_file_if_reasonable(db, &path, scan);
        }
    }
}

fn load_font_file_if_reasonable(db: &mut Database, path: &Path, scan: &mut FontScanState) {
    if scan.files_loaded >= MAX_SCAN_FILES {
        return;
    }
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_FALLBACK_FONT_BYTES {
        return;
    }
    let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !scan.loaded_files.insert(key) {
        return;
    }
    if db.load_font_file(path).is_ok() {
        scan.files_loaded += 1;
    }
}

fn is_font_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("ttf")
                || ext.eq_ignore_ascii_case("otf")
                || ext.eq_ignore_ascii_case("ttc")
                || ext.eq_ignore_ascii_case("otc")
        })
}

fn db_has_family(db: &Database, family: &str) -> bool {
    db.faces().any(|face| {
        face.families
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(family))
    })
}

#[inline]
fn blend_straight_over(dst: &mut [u8], src: [u8; 4]) {
    let sa = src[3] as u32;
    if sa == 0 {
        return;
    }
    let da = dst[3] as u32;
    if sa == 255 || da == 0 {
        dst.copy_from_slice(&src);
        return;
    }
    let inv_sa = 255 - sa;
    let out_a = sa + (da * inv_sa + 127) / 255;
    if out_a == 0 {
        dst.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for c in 0..3 {
        let num = src[c] as u32 * sa + ((dst[c] as u32 * da * inv_sa + 127) / 255);
        dst[c] = ((num + out_a / 2) / out_a).min(255) as u8;
    }
    dst[3] = out_a.min(255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_font_loader_ignores_missing_and_invalid_paths() {
        let mut db = Database::new();
        let before = db.faces().count();
        let mut scan = FontScanState::from_db(&db);

        load_font_path(
            &mut db,
            Path::new("nonexistent-leonidasub-font-dir/missing.ttf"),
            &mut scan,
        );
        load_font_file_if_reasonable(
            &mut db,
            Path::new("nonexistent-leonidasub-font-dir/missing.ttc"),
            &mut scan,
        );
        load_font_dir_recursive(
            &mut db,
            Path::new("nonexistent-leonidasub-font-dir"),
            0,
            &mut scan,
        );

        assert_eq!(db.faces().count(), before);
        assert!(is_font_file(Path::new("font.TTF")));
        assert!(is_font_file(Path::new("font.ttc")));
        assert!(!is_font_file(Path::new("readme.txt")));
    }

    #[test]
    fn fontconfig_dir_parser_handles_prefixes_tilde_and_comments() {
        let xml = r#"
            <fontconfig>
                <!-- <dir>/ignored/commented</dir> -->
                <dir>/usr/share/fonts</dir>
                <dir prefix="xdg">fonts</dir>
                <dir prefix='home'>.local/custom-fonts</dir>
                <dir prefix="relative">extra</dir>
                <dir>~/my-fonts</dir>
                <dir/>
                <dir>   </dir>
            </fontconfig>
        "#;
        let home = Path::new("/home/deck");
        let xdg = Path::new("/home/deck/.local/share");
        let conf_dir = Path::new("/etc/fonts");
        let dirs = parse_fontconfig_dir_tags(xml, Some(home), Some(xdg), Some(conf_dir));
        assert_eq!(
            dirs,
            vec![
                PathBuf::from("/usr/share/fonts"),
                xdg.join("fonts"),
                home.join(".local/custom-fonts"),
                conf_dir.join("extra"),
                home.join("my-fonts"),
            ]
        );
    }

    #[test]
    fn locale_mapping_and_refresh_updates_font_system_locale() {
        assert_eq!(map_language_to_bcp47("zh-Hans"), "zh-CN");
        assert_eq!(map_language_to_bcp47("zh-Hant"), "zh-TW");
        assert_eq!(map_language_to_bcp47("ja"), "ja-JP");
        assert_eq!(map_language_to_bcp47("ko"), "ko-KR");
        assert_eq!(map_language_to_bcp47("ru"), "ru-RU");
        assert_eq!(map_language_to_bcp47("th"), "th-TH");
        assert_eq!(map_language_to_bcp47("en"), "en-US");

        let mut raster = TextRasterizer::with_locale("zh-Hans");
        assert_eq!(raster.locale(), "zh-CN");
        assert!(!raster.set_locale("zh-CN"));
        assert!(raster.set_locale("zh-Hant"));
        assert_eq!(raster.locale(), "zh-TW");
    }

    #[test]
    fn rasterizes_multilingual_cjk_cyrillic_korean_thai_with_outline() {
        let mut raster = TextRasterizer::new();
        let samples = [
            "LeonidaSub English Subtitle",
            "简体中文与繁體中文字幕测试",
            "Полиция Леониды: подозреваемый замечен",
            "레오니다 경찰 무전 자막 테스트",
            "ทดสอบซับไตเติลภาษาไทยพร้อมวรรณยุกต์",
        ];

        for text in samples {
            let bmp = raster
                .rasterize_lines(
                    &[StyledLine {
                        text: text.to_owned(),
                        font_size: 24.0,
                        line_height: 32.0,
                        color: [255, 255, 255, 255],
                        bold: false,
                        align: TextAlign::Center,
                        font_role: FontRole::NativeSubtitle,
                    }],
                    640.0,
                    OutlineStyle::default(),
                )
                .expect("non-empty bitmap");

            assert!(bmp.width > 10 && bmp.height > 10, "text={text}");
            assert_eq!(bmp.rgba.len(), (bmp.width * bmp.height * 4) as usize);

            let opaque_pixels = bmp
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0)
                .count();
            assert!(opaque_pixels > 20, "expected visible glyphs for {text}");

            let dark_outline_pixels = bmp
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0 && px[0] < 32 && px[1] < 32 && px[2] < 32)
                .count();
            assert!(
                dark_outline_pixels > 10,
                "expected outline pixels around glyphs for {text}"
            );
        }
    }

    fn find_system_font_file() -> PathBuf {
        let mut probe_db = Database::new();
        probe_db.load_system_fonts();
        load_fallback_fonts(&mut probe_db);
        let found = probe_db
            .faces()
            .find_map(|face| match &face.source {
                Source::File(path) if path.is_file() && is_font_file(path) => Some(path.clone()),
                _ => None,
            })
            .expect("system should expose at least one readable font file");
        found
    }

    #[test]
    fn set_fonts_is_idempotent_and_refreshes_on_change() {
        let mut raster = TextRasterizer::new();
        assert!(!raster.set_fonts(None, None, None));
        assert!(!raster.set_fonts(Some(Path::new("   ")), Some(""), Some("\t")));
        assert!(raster.set_fonts(None, Some("Sans"), None));
        assert!(!raster.set_fonts(None, Some("  Sans  "), Some("")));
        assert!(raster.set_fonts(None, Some("Sans"), Some("Serif")));
        assert!(!raster.set_fonts(None, Some("Sans"), Some("Serif")));
        assert!(raster.set_fonts(None, None, None));
        assert!(!raster.set_fonts(None, None, None));
    }

    #[test]
    fn custom_font_path_registers_family_and_invalid_inputs_fallback_safely() {
        let real_font_path = find_system_font_file();

        let mut raster = TextRasterizer::new();
        assert!(raster.set_fonts(Some(&real_font_path), None, None));
        assert!(
            raster
                .loaded_custom_family()
                .is_some_and(|name| !name.is_empty()),
            "expected loaded_custom_family from {}",
            real_font_path.display()
        );
        assert!(!raster.set_fonts(Some(&real_font_path), None, None));

        for role in [FontRole::NativeSubtitle, FontRole::Ui] {
            let bmp = raster
                .rasterize_lines(
                    &[StyledLine {
                        text: "LeonidaSub Font Test 测试".to_owned(),
                        font_size: 22.0,
                        line_height: 30.0,
                        color: [255, 255, 255, 255],
                        bold: false,
                        align: TextAlign::Left,
                        font_role: role,
                    }],
                    480.0,
                    OutlineStyle::default(),
                )
                .expect("non-empty bitmap with custom font");
            let visible = bmp
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0)
                .count();
            assert!(visible > 20, "expected visible glyphs for role={role:?}");
        }

        assert!(raster.set_fonts(
            Some(Path::new("nonexistent-leonidasub-font-dir/missing.ttf")),
            Some("LeonidaSub_NonExistent_Native_Family_9999"),
            Some("LeonidaSub_NonExistent_Ui_Family_9999"),
        ));
        assert!(raster.loaded_custom_family().is_none());

        for role in [FontRole::NativeSubtitle, FontRole::Ui] {
            let bmp = raster
                .rasterize_lines(
                    &[StyledLine {
                        text: "Fallback Check 字体回退".to_owned(),
                        font_size: 22.0,
                        line_height: 30.0,
                        color: [255, 255, 255, 255],
                        bold: false,
                        align: TextAlign::Center,
                        font_role: role,
                    }],
                    480.0,
                    OutlineStyle::default(),
                )
                .expect("non-empty bitmap on missing family fallback");
            let visible = bmp
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0)
                .count();
            assert!(
                visible > 20,
                "expected fallback glyphs when family is missing for role={role:?}"
            );
        }
    }

    #[test]
    fn family_only_update_skips_database_rebuild_and_preserves_loaded_custom_family() {
        let real_font_path = find_system_font_file();
        let ext = real_font_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("ttf");
        let tmp_dir = std::env::temp_dir().join(format!(
            "leonidasub_pengvin_font_no_rescan_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let tmp_font = tmp_dir.join(format!("custom.{ext}"));
        fs::copy(&real_font_path, &tmp_font).unwrap();

        let mut raster = TextRasterizer::new();
        assert!(raster.set_fonts(Some(&tmp_font), None, None));
        let expected_family = raster
            .loaded_custom_family()
            .expect("loaded_custom_family should be populated for font file")
            .to_owned();

        // Remove the file so a full database rescan would clear loaded_custom_family.
        fs::remove_file(&tmp_font).unwrap();

        assert!(raster.set_fonts(Some(&tmp_font), Some("CustomNativeFamily"), None));
        assert_eq!(
            raster.loaded_custom_family(),
            Some(expected_family.as_str())
        );

        assert!(raster.set_fonts(
            Some(&tmp_font),
            Some("CustomNativeFamily"),
            Some("CustomUiFamily"),
        ));
        assert_eq!(
            raster.loaded_custom_family(),
            Some(expected_family.as_str())
        );

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn directory_native_font_path_does_not_set_loaded_custom_family() {
        let real_font_path = find_system_font_file();
        let ext = real_font_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("ttf");
        let tmp_dir = std::env::temp_dir().join(format!(
            "leonidasub_pengvin_font_dir_path_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        fs::copy(&real_font_path, tmp_dir.join(format!("dir_font.{ext}"))).unwrap();

        let mut raster = TextRasterizer::new();
        assert!(raster.set_fonts(Some(&tmp_dir), None, None));
        assert!(raster.loaded_custom_family().is_none());

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
