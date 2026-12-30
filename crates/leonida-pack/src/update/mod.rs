//! Self-updater for LeonidaSub (`leonidasub-pack update [mods_dir] [--check] [--auto] [--force] [--json]`).
//!
//! Queries GitHub Releases (`Rakanrkk/LeonidaSub`), verifies `SHA256SUMS.txt` against the
//! platform release archive, and atomically updates the plugin and helper binaries while
//! preserving the user's `LeonidaSub.toml` and `LeonidaSub/db/` untouched.

mod installers;
mod release;
mod transaction;

use crate::discovery;
use crate::index_radio::index_radio_best_effort;
pub use crate::program::sha256_hex;
use crate::program::{self, parse_semver, RECEIPT};
use crate::request_error;
use anyhow::{bail, Context, Result};
use installers::{
    install_linux_tar_gz_locked, install_macos_archive_locked, install_windows_archive_locked,
    InstallOutcome,
};
use release::{
    is_up_to_date, parse_sha256_for, release_endpoints, resolve_latest_release,
    validate_release_url,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
#[cfg(windows)]
pub use transaction::finish_update;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const AUTO_THROTTLE_SECS: u64 = 6 * 3600;
const MAX_RELEASE_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SHA256SUMS_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, Default)]
pub struct UpdateOptions {
    pub check_only: bool,
    pub auto: bool,
    pub force: bool,
    pub json: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateReport {
    pub ok: bool,
    pub status: String,
    pub current: String,
    pub latest: String,
    pub restart_required: bool,
    pub languages_updated: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct UpdateState {
    last_checked_unix: u64,
    last_status: String,
    current: String,
    latest: String,
    #[serde(default)]
    lang_sha256: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum TargetPlatform {
    WindowsX64,
    LinuxX64,
    MacosArm64,
}

impl TargetPlatform {
    fn asset_name(self) -> &'static str {
        match self {
            Self::WindowsX64 => "LeonidaSub-windows-x64.zip",
            Self::LinuxX64 => "LeonidaSub-linux-x64.tar.gz",
            Self::MacosArm64 => "LeonidaSub-macos-arm64.zip",
        }
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_pengvin_mod_toml(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|text| text.contains(discovery::PENGVIN_LIBRARY))
}

fn is_pengvin_target(mods_dir: &Path) -> bool {
    mods_dir.join(discovery::PENGVIN_LIBRARY).is_file()
        || mods_dir
            .join(discovery::PENGVIN_MOD_ID)
            .join(discovery::PENGVIN_LIBRARY)
            .is_file()
        || mods_dir.join(".pengvin").is_dir()
        || is_pengvin_mod_toml(&mods_dir.join("mod.toml"))
        || is_pengvin_mod_toml(&mods_dir.join(discovery::PENGVIN_MOD_ID).join("mod.toml"))
}

fn normalize_update_mods_dir(mods_dir: &Path) -> PathBuf {
    let mods_dir = std::path::absolute(mods_dir).unwrap_or_else(|_| mods_dir.to_path_buf());
    let is_pengvin_subdir = mods_dir
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(discovery::PENGVIN_MOD_ID))
        && (mods_dir.join(discovery::PENGVIN_LIBRARY).is_file()
            || is_pengvin_mod_toml(&mods_dir.join("mod.toml")));
    if is_pengvin_subdir {
        if let Some(parent) = mods_dir.parent() {
            if !parent.as_os_str().is_empty() && parent.is_dir() {
                return parent.to_path_buf();
            }
        }
    }
    mods_dir
}

fn detect_target_platform(mods_dir: &Path) -> TargetPlatform {
    if is_pengvin_target(mods_dir) {
        return TargetPlatform::LinuxX64;
    }
    #[cfg(target_os = "macos")]
    {
        TargetPlatform::MacosArm64
    }
    #[cfg(target_os = "linux")]
    {
        TargetPlatform::LinuxX64
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        TargetPlatform::WindowsX64
    }
}

fn plugin_dest_for_mods(mods_dir: &Path) -> PathBuf {
    program::plugin_dest_for_mods(mods_dir)
}

/// Remove stale `*.old_*` backup files left behind by previous in-use hot updates.
/// Silently ignores files that are still locked by a running process.
pub fn cleanup_old_files(dir: &Path) -> usize {
    let mut removed = 0usize;
    let candidates = [
        dir.to_path_buf(),
        dir.join("plugins"),
        dir.join("leonidasub"),
        dir.join("LeonidaSub"),
    ];
    let mut visited = Vec::new();
    for subdir in candidates {
        if !subdir.is_dir() {
            continue;
        }
        let canon = subdir.canonicalize().unwrap_or_else(|_| subdir.clone());
        if visited.contains(&canon) {
            continue;
        }
        visited.push(canon);
        let Ok(entries) = fs::read_dir(&subdir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_file() {
                continue;
            }
            let name = entry.file_name();
            if name.to_string_lossy().contains(".old_") && fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

fn update_state_path(mods_dir: &Path) -> PathBuf {
    let sub = mods_dir.join("LeonidaSub");
    if sub.is_dir() {
        sub.join(".update-state.json")
    } else {
        mods_dir.join(".LeonidaSub-update-state.json")
    }
}

fn read_update_state(mods_dir: &Path) -> Option<UpdateState> {
    let path = update_state_path(mods_dir);
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_update_state(mods_dir: &Path, state: &UpdateState) {
    let path = update_state_path(mods_dir);
    if let Ok(bytes) = serde_json::to_vec_pretty(state) {
        let _ = fs::write(path, bytes);
    }
}

fn check_throttle(mods_dir: &Path, current: &str, now: u64) -> Option<UpdateReport> {
    let state = read_update_state(mods_dir)?;
    let elapsed = now.saturating_sub(state.last_checked_unix);
    if elapsed < AUTO_THROTTLE_SECS {
        let remaining = AUTO_THROTTLE_SECS - elapsed;
        let latest = if state.latest.is_empty() {
            current.to_string()
        } else {
            state.latest
        };
        return Some(UpdateReport {
            ok: true,
            status: "throttled".to_string(),
            current: current.to_string(),
            latest,
            restart_required: false,
            languages_updated: Vec::new(),
            detail: format!("Checked {elapsed}s ago; next auto-check in {remaining}s"),
        });
    }
    None
}

struct ReceiptInfo {
    version: String,
    files: program::Files,
}

fn read_receipt(dir: &Path) -> Result<Option<ReceiptInfo>> {
    let path = dir.join(RECEIPT);
    if !program::exists(&path, false)? {
        return Ok(None);
    }
    let value: Value = serde_json::from_slice(&fs::read(&path)?)
        .with_context(|| format!("请将损坏的安装记录 {} 移出插件目录后重试", path.display()))?;
    let files: program::Files = serde_json::from_value(value["sha256"].clone())
        .context("安装记录缺少文件校验值，请将 LeonidaSub.install.json 移出插件目录后重试")?;
    if value["product"] != "LeonidaSub"
        || value["schema"] != 1
        || files.is_empty()
        || !files
            .values()
            .all(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        bail!(
            "无法识别 {}，请使用原安装程序或先将该文件移出插件目录",
            path.display()
        );
    }
    let version = value["version"]
        .as_str()
        .context("安装记录缺少版本，请检查 LeonidaSub.install.json")?
        .to_owned();
    Ok(Some(ReceiptInfo { version, files }))
}

fn parse_mod_toml_version(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("version") else {
            continue;
        };
        let rest = rest.trim_start().strip_prefix('=')?.trim();
        let val = rest.strip_prefix('"')?.split('"').next()?.trim();
        if parse_semver(val).is_some() {
            return Some(val.to_owned());
        }
    }
    None
}

fn installed_version(dir: &Path) -> Result<String> {
    if !program::exists(dir, true)? {
        bail!("插件目录不存在：{}", dir.display());
    }
    let receipt = read_receipt(dir)?;

    let pengvin_candidates = [
        (
            dir.join(discovery::PENGVIN_MOD_ID)
                .join(discovery::PENGVIN_LIBRARY),
            format!(
                "{}/{}",
                discovery::PENGVIN_MOD_ID,
                discovery::PENGVIN_LIBRARY
            ),
            dir.join(discovery::PENGVIN_MOD_ID).join("mod.toml"),
        ),
        (
            dir.join(discovery::PENGVIN_LIBRARY),
            discovery::PENGVIN_LIBRARY.to_owned(),
            dir.join("mod.toml"),
        ),
    ];
    for (so_path, key, toml_path) in pengvin_candidates {
        if program::exists(&so_path, false)? {
            let hash = program::digest(&so_path)?;
            if let Some(ref r) = receipt {
                if r.files.get(&key) == Some(&hash)
                    || r.files.get(discovery::PENGVIN_LIBRARY) == Some(&hash)
                {
                    return Ok(r.version.clone());
                }
            }
            if let Some(ver) = parse_mod_toml_version(&toml_path) {
                return Ok(ver);
            }
        }
    }

    let plugin_path = plugin_dest_for_mods(dir);
    if program::exists(&plugin_path, false)? {
        let hash = program::digest(&plugin_path)?;
        if let Some(ref r) = receipt {
            if r.files.get("LeonidaSub.asi") == Some(&hash) {
                return Ok(r.version.clone());
            }
        }
        let previous: BTreeMap<String, program::Files> =
            serde_json::from_str(include_str!("../legacy-files.json"))?;
        if let Some((version, _)) = previous
            .into_iter()
            .find(|(_, files)| files.get("LeonidaSub.asi") == Some(&hash))
        {
            return Ok(version);
        }
    }

    if let Some(ref r) = receipt {
        let pack_candidates = [
            (
                dir.join(discovery::PENGVIN_MOD_ID).join("leonidasub-pack"),
                format!("{}/leonidasub-pack", discovery::PENGVIN_MOD_ID),
            ),
            (dir.join("leonidasub-pack"), "leonidasub-pack".to_owned()),
        ];
        for (pack_path, key) in pack_candidates {
            if program::exists(&pack_path, false)? {
                let digest = program::digest(&pack_path).ok();
                if digest.as_ref() == r.files.get(&key)
                    || digest.as_ref() == r.files.get("leonidasub-pack")
                {
                    return Ok(r.version.clone());
                }
            }
        }
    }

    Ok(CURRENT_VERSION.to_owned())
}

fn find_db_dir_with_languages(mods_dir: &Path) -> Option<PathBuf> {
    let candidates = crate::agent_cli::db_dir_candidates(mods_dir);
    candidates
        .iter()
        .find(|db| !installed_community_locales(db).is_empty())
        .or_else(|| candidates.iter().find(|db| db.join("languages").is_dir()))
        .cloned()
}

fn installed_community_locales(db_dir: &Path) -> Vec<String> {
    let langs_dir = db_dir.join("languages");
    let Ok(entries) = fs::read_dir(langs_dir) else {
        return Vec::new();
    };
    let mut locales = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let has_sqlite = fs::read_dir(&path)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                e.path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("sqlite"))
            });
        if has_sqlite {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                locales.push(name.to_string());
            }
        }
    }
    locales.sort();
    locales
}

fn locale_sync_fingerprint(
    index: &crate::langs::TranslationsIndex,
    locale: &str,
) -> Option<String> {
    if let Some(bundle) = crate::langs::find_bundle_for_locale(index, locale) {
        return Some(bundle.sha256.clone());
    }
    let mut channels: BTreeMap<&str, (Option<u64>, Option<&str>, bool)> = BTreeMap::new();
    for entry in index
        .packs
        .iter()
        .filter(|p| p.locale.eq_ignore_ascii_case(locale))
    {
        let approved = entry.tier.eq_ignore_ascii_case("approved");
        match channels.get(entry.resource_id.as_str()) {
            None => {
                channels.insert(
                    entry.resource_id.as_str(),
                    (
                        entry.resource_revision,
                        entry.structure_sha256.as_deref(),
                        approved,
                    ),
                );
            }
            Some(&(_, _, existing_approved)) if !existing_approved && approved => {
                channels.insert(
                    entry.resource_id.as_str(),
                    (
                        entry.resource_revision,
                        entry.structure_sha256.as_deref(),
                        approved,
                    ),
                );
            }
            _ => {}
        }
    }
    if channels.is_empty() {
        return None;
    }
    let mut raw = format!("release={}\n", index.release_tag);
    for (resource_id, (rev, structure_sha, _)) in channels {
        use std::fmt::Write as _;
        let _ = writeln!(
            raw,
            "{resource_id}:{}:{}",
            rev.map(|v| v.to_string()).unwrap_or_default(),
            structure_sha.unwrap_or_default()
        );
    }
    Some(sha256_hex(raw.as_bytes()))
}

fn sync_installed_languages_with_index(
    db_dir: &Path,
    index: &crate::langs::TranslationsIndex,
    state: &mut UpdateState,
) -> Vec<String> {
    let locales = installed_community_locales(db_dir);
    if locales.is_empty() {
        return Vec::new();
    }

    let mut updated = Vec::new();
    for locale in locales {
        let Some(fingerprint) = locale_sync_fingerprint(index, &locale) else {
            continue;
        };
        if state
            .lang_sha256
            .get(&locale)
            .is_some_and(|prev| prev.eq_ignore_ascii_case(&fingerprint))
        {
            continue;
        }
        if let Ok(summaries) = crate::langs::fetch_language_packs_with_index(
            db_dir,
            std::slice::from_ref(&locale),
            &[],
            true,
            index,
        ) {
            state.lang_sha256.insert(locale.clone(), fingerprint);
            if summaries.iter().any(|s| !s.files.is_empty()) {
                updated.push(locale);
            }
        }
    }
    updated
}

fn sync_installed_languages_best_effort(mods_dir: &Path, state: &mut UpdateState) -> Vec<String> {
    let Some(db_dir) = find_db_dir_with_languages(mods_dir) else {
        return Vec::new();
    };
    if installed_community_locales(&db_dir).is_empty() {
        return Vec::new();
    }
    let Ok((index, online)) = crate::langs::fetch_index() else {
        return Vec::new();
    };
    if !online {
        return Vec::new();
    }
    sync_installed_languages_with_index(&db_dir, &index, state)
}

pub fn cmd_update(mods_dir: &Path, check_only: bool) -> Result<()> {
    cmd_update_with_options(
        mods_dir,
        UpdateOptions {
            check_only,
            auto: false,
            force: false,
            json: false,
        },
    )
}

fn emit_report(report: &UpdateReport, opts: UpdateOptions) -> Result<()> {
    if opts.json {
        println!("{}", serde_json::to_string(report)?);
    }
    Ok(())
}

pub fn cmd_update_with_options(mods_dir: &Path, opts: UpdateOptions) -> Result<()> {
    let normalized = normalize_update_mods_dir(mods_dir);
    let mods_dir = normalized.as_path();

    if !opts.json {
        println!("=== LeonidaSub Updater ===");
        println!("Updater version:   v{CURRENT_VERSION}");
        println!("Target mods dir:   {}", mods_dir.display());
    }
    if !program::exists(mods_dir, true)? {
        bail!("插件目录不存在：{}", mods_dir.display());
    }
    let _lock = program::lock(mods_dir)?;
    cleanup_old_files(mods_dir);
    let installed = installed_version(mods_dir)?;
    let now = now_unix_secs();

    if opts.auto && !opts.force {
        if let Some(report) = check_throttle(mods_dir, &installed, now) {
            if !opts.json {
                println!("{}", report.detail);
            }
            return emit_report(&report, opts);
        }
    }

    let platform = detect_target_platform(mods_dir);
    let asset_name = platform.asset_name();

    let endpoints = release_endpoints()?;
    let proxy_target_url = if endpoints.allow_loopback_http {
        if release::is_loopback_http(&endpoints.api_url) {
            &endpoints.api_url
        } else {
            &endpoints.download_base
        }
    } else {
        &endpoints.api_url
    };
    let agent = crate::http_agent_builder_for_url(proxy_target_url)
        .https_only(!endpoints.allow_loopback_http)
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120))
        .user_agent(&format!("LeonidaSub-Pack/{CURRENT_VERSION}"))
        .build();

    let rel = resolve_latest_release(&agent, &endpoints, asset_name)?;
    let tag = rel.tag.as_str();
    let latest_clean = tag.trim_start_matches(['v', 'V']).to_string();
    if !opts.json {
        println!("Latest release:    {tag}");
    }

    let mut state = read_update_state(mods_dir).unwrap_or_default();
    state.last_checked_unix = now;
    state.current = installed.clone();
    state.latest = latest_clean.clone();

    if is_up_to_date(&installed, tag)? {
        let languages_updated = if !opts.check_only {
            sync_installed_languages_best_effort(mods_dir, &mut state)
        } else {
            Vec::new()
        };
        state.last_status = "up_to_date".to_string();
        write_update_state(mods_dir, &state);
        if !opts.json {
            println!(
                "No newer release than v{installed}. Use Setup to repair missing or edited files."
            );
        }
        let report = UpdateReport {
            ok: true,
            status: "up_to_date".to_string(),
            current: installed,
            latest: latest_clean,
            restart_required: false,
            languages_updated,
            detail: "Already up to date".to_string(),
        };
        return emit_report(&report, opts);
    }

    if opts.check_only {
        state.last_status = "update_available".to_string();
        write_update_state(mods_dir, &state);
        if !opts.json {
            println!("Update available: v{installed} -> {tag}");
            println!(
                "Run `leonidasub-pack update` or double-click `update-leonidasub.bat` to install."
            );
        }
        let report = UpdateReport {
            ok: true,
            status: "update_available".to_string(),
            current: installed.clone(),
            latest: latest_clean,
            restart_required: false,
            languages_updated: Vec::new(),
            detail: format!("Update available: v{installed} -> {tag}"),
        };
        return emit_report(&report, opts);
    }

    let asset_url = rel.asset_url.as_str();
    let sums_url = rel.sums_url.as_str();

    if !opts.json {
        println!("Downloading {asset_name}...");
    }
    let asset_resp = agent
        .get(asset_url)
        .call()
        .map_err(request_error)
        .with_context(|| format!("failed to download {asset_name}"))?;
    validate_release_url(asset_resp.get_url(), endpoints.allow_loopback_http)?;
    let mut archive_bytes = Vec::new();
    asset_resp
        .into_reader()
        .take(MAX_RELEASE_ARCHIVE_BYTES + 1)
        .read_to_end(&mut archive_bytes)?;
    if archive_bytes.len() as u64 > MAX_RELEASE_ARCHIVE_BYTES {
        bail!("{asset_name} exceeds maximum allowed size ({MAX_RELEASE_ARCHIVE_BYTES} bytes)");
    }

    let actual_sha = sha256_hex(&archive_bytes);
    let sums_resp = agent
        .get(sums_url)
        .call()
        .map_err(request_error)
        .context("failed to download SHA256SUMS.txt")?;
    validate_release_url(sums_resp.get_url(), endpoints.allow_loopback_http)?;
    let mut sums_bytes = Vec::new();
    sums_resp
        .into_reader()
        .take(MAX_SHA256SUMS_BYTES + 1)
        .read_to_end(&mut sums_bytes)?;
    if sums_bytes.len() as u64 > MAX_SHA256SUMS_BYTES {
        bail!("SHA256SUMS.txt exceeds maximum allowed size ({MAX_SHA256SUMS_BYTES} bytes)");
    }
    let sums_txt = String::from_utf8(sums_bytes).context("SHA256SUMS.txt is not valid UTF-8")?;
    let expected_sha = parse_sha256_for(&sums_txt, asset_name).with_context(|| {
        format!("SHA256SUMS.txt does not contain a valid SHA-256 entry for {asset_name}")
    })?;
    if !expected_sha.eq_ignore_ascii_case(&actual_sha) {
        bail!("SHA-256 mismatch! expected={expected_sha}, got={actual_sha}");
    }
    if !opts.json {
        println!("SHA-256 verified:  {actual_sha}");
    }

    let outcome = match platform {
        TargetPlatform::WindowsX64 => {
            install_windows_archive_locked(mods_dir, &archive_bytes, tag, opts.auto, opts.json)?
        }
        TargetPlatform::MacosArm64 => {
            install_macos_archive_locked(mods_dir, &archive_bytes, tag, opts.json)?
        }
        TargetPlatform::LinuxX64 => {
            install_linux_tar_gz_locked(mods_dir, &archive_bytes, tag, opts.json)?
        }
    };

    match outcome {
        InstallOutcome::Skipped { detail } => {
            state.last_status = "skipped".to_string();
            write_update_state(mods_dir, &state);
            if !opts.json {
                println!("Skipped update: {detail}");
            }
            let report = UpdateReport {
                ok: true,
                status: "skipped".to_string(),
                current: installed,
                latest: latest_clean,
                restart_required: false,
                languages_updated: Vec::new(),
                detail,
            };
            emit_report(&report, opts)
        }
        InstallOutcome::Updated { restart_required } => {
            let _ = index_radio_best_effort(mods_dir, opts.json);
            let languages_updated = sync_installed_languages_best_effort(mods_dir, &mut state);
            state.current = latest_clean.clone();
            state.last_status = "updated".to_string();
            write_update_state(mods_dir, &state);
            if !opts.json {
                println!("\nUpdated to {tag} successfully!");
                println!(
                    "Start the game to load the updated plugin. Your settings and library were kept."
                );
            }
            let report = UpdateReport {
                ok: true,
                status: "updated".to_string(),
                current: latest_clean.clone(),
                latest: latest_clean,
                restart_required,
                languages_updated,
                detail: format!("Updated to {tag}"),
            };
            emit_report(&report, opts)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index_radio::find_audio_rpf_for_mods;
    use crate::program::Snapshot;
    use crate::TempFileGuard;
    use installers::{install_archive, install_linux_tar_gz, install_macos_archive};
    use release::{extract_tag_from_release_url, is_loopback_http};
    use std::io;
    #[cfg(windows)]
    use transaction::{defer_cleanup, open_running_updater, CLEANUP_ID, UPDATER};
    use transaction::{is_in_use_error, replace_staged, transaction_id};

    mod install;
    #[cfg(windows)]
    pub(super) mod self_update;

    #[test]
    fn parses_sha256sums_line() {
        let txt = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  LeonidaSub-windows-x64.zip\n";
        assert_eq!(
            parse_sha256_for(txt, "LeonidaSub-windows-x64.zip"),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn parses_sha256sums_with_bom_and_blank_lines() {
        let txt = "\u{feff}\n# release checksums\n\nba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *LeonidaSub-windows-x64.zip\n";
        assert_eq!(
            parse_sha256_for(txt, "LeonidaSub-windows-x64.zip"),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn semver_comparison_prevents_downgrade() {
        assert!(is_up_to_date("0.2.0", "0.1.9").unwrap());
        assert!(is_up_to_date("0.1.0", "v0.1.0").unwrap());
        assert!(!is_up_to_date("0.1.0", "v0.1.1").unwrap());
        assert!(!is_up_to_date("0.1.9", "0.2.0").unwrap());
    }

    #[test]
    fn malformed_tags_and_ambiguous_checksums_are_rejected() {
        for tag in [
            "latest",
            "v1",
            "1.2",
            "1.2.3.4",
            "v1.2.3-rc1",
            "vv1.2.3",
            "v1.02.3",
        ] {
            assert!(is_up_to_date("0.1.2", tag).is_err(), "{tag}");
        }
        let hash = "a".repeat(64);
        for sums in [
            format!("{hash}  release.zip\n{hash} *release.zip"),
            format!("{hash}  release.zip another.zip"),
            format!("{hash}  **release.zip"),
        ] {
            assert_eq!(parse_sha256_for(&sums, "release.zip"), None, "{sums}");
        }
    }

    #[test]
    fn extracts_tag_from_github_redirect_url() {
        assert_eq!(
            extract_tag_from_release_url(
                "https://github.com/Rakanrkk/LeonidaSub/releases/tag/v0.1.2"
            ),
            Some("v0.1.2".to_string())
        );
        assert_eq!(
            extract_tag_from_release_url(
                "https://github.com/Rakanrkk/LeonidaSub/releases/tag/v0.2.0/?ref=latest#assets"
            ),
            Some("v0.2.0".to_string())
        );
        assert_eq!(
            extract_tag_from_release_url("https://github.com/Rakanrkk/LeonidaSub/releases"),
            None
        );
    }

    #[test]
    fn find_audio_rpf_for_mods_checks_ancestors_and_game_dir_txt() {
        let id = transaction_id().unwrap();
        let root = std::env::temp_dir().join(format!("leonida_rpf_probe_{id}"));
        let mods = root.join("Larp").join("mods");
        let game = root.join("Game");
        fs::create_dir_all(&mods).unwrap();
        fs::create_dir_all(&game).unwrap();

        assert_eq!(find_audio_rpf_for_mods(&mods), None);

        let rpf = game.join("audio.rpf");
        fs::write(&rpf, b"stub").unwrap();
        fs::write(
            root.join("Larp").join("game-dir.txt"),
            format!("\u{feff}\"{}\"\r\n", game.display()),
        )
        .unwrap();
        assert_eq!(find_audio_rpf_for_mods(&mods), Some(rpf));

        let direct_rpf = root.join("Larp").join("audio.rpf");
        fs::write(&direct_rpf, b"stub").unwrap();
        assert_eq!(find_audio_rpf_for_mods(&mods), Some(direct_rpf));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn index_radio_best_effort_skips_when_db_or_rpf_missing_or_already_indexed() {
        let id = transaction_id().unwrap();
        let root = std::env::temp_dir().join(format!("leonida_rpf_skip_{id}"));
        let mods = root.join("mods");
        let radio = mods.join("db").join("radio");
        fs::create_dir_all(&radio).unwrap();

        assert!(!index_radio_best_effort(&mods, true));

        fs::write(radio.join("tracks.sqlite"), b"not-a-db").unwrap();
        assert!(!index_radio_best_effort(&mods, true));

        fs::write(root.join("audio.rpf"), b"not-an-rpf").unwrap();
        assert!(!index_radio_best_effort(&mods, true));

        fs::write(radio.join("recordings.v1.json"), b"{}").unwrap();
        assert!(!index_radio_best_effort(&mods, true));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cleanup_old_files_removes_stale_backups_in_mods_plugins_and_leonidasub() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("plugins")).unwrap();
        fs::create_dir_all(root.join("leonidasub")).unwrap();

        fs::write(root.join("LeonidaSub.asi.old_1_2"), b"stale1").unwrap();
        fs::write(root.join("plugins/LeonidaSub.asi.old_3_4"), b"stale2").unwrap();
        fs::write(
            root.join("leonidasub/libleonidasub_pengvin.so.old_5_6"),
            b"stale3",
        )
        .unwrap();
        fs::write(root.join("LeonidaSub.asi"), b"active").unwrap();
        fs::write(root.join("LeonidaSub.toml"), b"cfg").unwrap();

        let removed = cleanup_old_files(root);
        assert_eq!(removed, 3);
        assert!(!root.join("LeonidaSub.asi.old_1_2").exists());
        assert!(!root.join("plugins/LeonidaSub.asi.old_3_4").exists());
        assert!(!root
            .join("leonidasub/libleonidasub_pengvin.so.old_5_6")
            .exists());
        assert!(root.join("LeonidaSub.asi").is_file());
        assert!(root.join("LeonidaSub.toml").is_file());
    }

    #[test]
    fn auto_update_throttles_within_six_hours_and_respects_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("LeonidaSub")).unwrap();

        let now = 1_700_000_000u64;
        let state = UpdateState {
            last_checked_unix: now - 3600,
            last_status: "up_to_date".to_string(),
            current: "1.0.0".to_string(),
            latest: "1.0.0".to_string(),
            lang_sha256: BTreeMap::new(),
        };
        write_update_state(root, &state);
        assert!(root.join("LeonidaSub/.update-state.json").is_file());

        let throttled = check_throttle(root, "1.0.0", now).expect("should throttle within 6h");
        assert!(throttled.ok);
        assert_eq!(throttled.status, "throttled");
        assert_eq!(throttled.current, "1.0.0");
        assert_eq!(throttled.latest, "1.0.0");
        assert!(!throttled.restart_required);

        // After 6 hours, throttle expires.
        assert!(check_throttle(root, "1.0.0", now + AUTO_THROTTLE_SECS).is_none());
    }

    #[test]
    fn update_report_json_contract_matches_plugin_parsers() {
        for status in [
            "updated",
            "update_available",
            "up_to_date",
            "throttled",
            "skipped",
        ] {
            let report = UpdateReport {
                ok: true,
                status: status.to_string(),
                current: "1.0.0".to_string(),
                latest: "1.1.0".to_string(),
                restart_required: status == "updated",
                languages_updated: vec!["ko".to_string()],
                detail: format!("status={status}"),
            };
            let raw = serde_json::to_string(&report).unwrap();
            assert!(!raw.contains('\n'), "JSON report must stay single-line");
            let parsed: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(parsed["ok"], Value::Bool(true));
            assert_eq!(parsed["status"], status);
            assert_eq!(parsed["current"], "1.0.0");
            assert_eq!(parsed["latest"], "1.1.0");
            assert_eq!(parsed["restart_required"], Value::Bool(status == "updated"));
            assert_eq!(parsed["languages_updated"], serde_json::json!(["ko"]));
            assert!(raw.contains(&format!("\"status\":\"{status}\"")));
            assert!(raw.contains("\"latest\":\"1.1.0\""));
        }
        assert!(validate_release_url("https://api.github.com/repos/x/y", false).is_ok());
        assert!(validate_release_url("http://127.0.0.1:8080/latest", true).is_ok());
        assert!(validate_release_url("http://localhost:8080/latest", true).is_ok());
        assert!(validate_release_url("http://127.0.0.1:8080/latest", false).is_err());
        assert!(validate_release_url("http://example.com/latest", true).is_err());
    }

    #[test]
    fn in_use_error_detection_recognizes_permission_denied_and_sharing_violation() {
        assert!(is_in_use_error(&io::Error::new(
            io::ErrorKind::PermissionDenied,
            "in use"
        )));
        assert!(is_in_use_error(&io::Error::from_raw_os_error(5)));
        assert!(is_in_use_error(&io::Error::from_raw_os_error(32)));
        assert!(!is_in_use_error(&io::Error::new(
            io::ErrorKind::NotFound,
            "missing"
        )));
    }

    #[test]
    fn find_db_dir_with_languages_covers_native_parent_and_config_db_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let plugins = root.join("native/plugins");
        let native_db = root.join("native/LeonidaSub/db");
        fs::create_dir_all(&plugins).unwrap();

        assert_eq!(find_db_dir_with_languages(&plugins), None);

        fs::create_dir_all(native_db.join("languages")).unwrap();
        assert_eq!(find_db_dir_with_languages(&plugins), Some(native_db));

        // A library directly inside plugins/ keeps precedence when both exist.
        let local_db = plugins.join("LeonidaSub/db");
        fs::create_dir_all(local_db.join("languages")).unwrap();
        assert_eq!(find_db_dir_with_languages(&plugins), Some(local_db));

        // Explicit general.db_dir wins over both.
        let custom_db = root.join("custom-library");
        fs::create_dir_all(custom_db.join("languages")).unwrap();
        fs::write(
            plugins.join("LeonidaSub.toml"),
            format!("[general]\ndb_dir = {:?}\n", custom_db.to_string_lossy()),
        )
        .unwrap();
        assert_eq!(find_db_dir_with_languages(&plugins), Some(custom_db));
    }

    #[test]
    fn find_db_dir_with_languages_skips_empty_local_and_respects_explicit_empty_db_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let plugins = root.join("native/plugins");
        let local_db = plugins.join("LeonidaSub/db");
        let native_db = root.join("native/LeonidaSub/db");
        fs::create_dir_all(local_db.join("languages")).unwrap();
        fs::create_dir_all(native_db.join("languages/zh-Hans")).unwrap();
        fs::write(native_db.join("languages/zh-Hans/music.sqlite"), b"stub").unwrap();

        assert_eq!(find_db_dir_with_languages(&plugins), Some(native_db));

        fs::write(
            plugins.join("LeonidaSub.toml"),
            "[general]\ndb_dir = \"custom-empty\"\n",
        )
        .unwrap();
        assert_eq!(find_db_dir_with_languages(&plugins), None);
    }

    #[test]
    fn plugin_dest_uses_vise_plugins_dir_when_pure_vise() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(discovery::VISE_CORE), b"vise").unwrap();
        fs::create_dir_all(root.join("plugins")).unwrap();
        assert_eq!(
            plugin_dest_for_mods(root),
            root.join("plugins").join("LeonidaSub.asi")
        );
    }

    #[test]
    fn sync_installed_languages_skips_up_to_date_and_supports_delta_without_bundle_zip() {
        use crate::langs::{BundleZip, Coverage, PackEntry, PatchAsset, TranslationsIndex};
        use flate2::{write::GzEncoder, Compression};
        use rusqlite::Connection;
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
            sync::{
                atomic::{AtomicBool, Ordering},
                Arc, Mutex,
            },
            thread,
        };

        let mk_sqlite = |path: &Path, locale: &str, rev: u64, struct_sha: &str, text: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let conn = Connection::open(path).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE subtitle_cue (
                     audio_id TEXT, a REAL, b REAL, src TEXT, zh TEXT,
                     speaker TEXT, cue_id TEXT UNIQUE, source_rev INTEGER
                 );",
            )
            .unwrap();
            for (k, v) in [
                ("schema_version", "1"),
                ("subtitle_db_format", "1"),
                ("language", locale),
                ("resource_id", "music"),
                ("pack_tier", "approved"),
                ("audio_revision", "audio_v1"),
                ("structure_sha256", struct_sha),
                ("resource_revision", &rev.to_string()),
                ("subtitle_revision", "1.4.2"),
            ] {
                conn.execute("INSERT INTO meta (key, value) VALUES (?1, ?2)", [k, v])
                    .unwrap();
            }
            conn.execute(
                "INSERT INTO subtitle_cue (audio_id, a, b, src, zh, speaker, cue_id, source_rev)
                 VALUES ('a1', 0.0, 1.0, 'One', ?1, '', 'c1', 1)",
                [text],
            )
            .unwrap();
        };

        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("db");
        let ko_sha = "11".repeat(32);
        let ru_sha = "22".repeat(32);
        let ko_path = db_dir.join("languages/ko/music.sqlite");
        let ru_path = db_dir.join("languages/ru/music.sqlite");
        mk_sqlite(&ko_path, "ko", 2, &ko_sha, "AlreadyLatest");
        mk_sqlite(&ru_path, "ru", 1, &ru_sha, "OldRu");

        let patch_json = serde_json::json!({
            "patch_format": 1,
            "locale": "ru",
            "resource_id": "music",
            "pack_tier": "approved",
            "audio_revision": "audio_v1",
            "structure_sha256": ru_sha,
            "from_revision": 1,
            "to_revision": 2,
            "changes": [
                {"op": "set_translation", "cue_id": "c1", "source_rev": 1, "text": "UpdatedRu"}
            ]
        });
        let raw_patch = serde_json::to_vec(&patch_json).unwrap();
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw_patch).unwrap();
        let patch_gz = enc.finish().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let req_clone = Arc::clone(&requests);
        let stop_clone = Arc::clone(&stop);
        let patch_gz_srv = patch_gz.clone();
        let handle = thread::spawn(move || {
            while !stop_clone.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut reader = BufReader::new(&stream);
                        let mut req_line = String::new();
                        if reader.read_line(&mut req_line).is_ok() {
                            let path = req_line
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or("/")
                                .to_string();
                            let mut hdr = String::new();
                            while reader.read_line(&mut hdr).is_ok() {
                                if hdr == "\r\n" || hdr == "\n" || hdr.is_empty() {
                                    break;
                                }
                                hdr.clear();
                            }
                            req_clone.lock().unwrap().push(path.clone());
                            if path == "/subtitles.music.ru.1-2.json.gz" {
                                let head = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    patch_gz_srv.len()
                                );
                                let _ = stream.write_all(head.as_bytes());
                                let _ = stream.write_all(&patch_gz_srv);
                            } else {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                            }
                            let _ = stream.flush();
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let index = TranslationsIndex {
            schema_version: 1,
            release_tag: "v1.4.2".to_string(),
            update_format: Some(1),
            minimum_player_api: Some(1),
            locales: BTreeMap::from([
                ("ko".to_string(), "한국어".to_string()),
                ("ru".to_string(), "Русский".to_string()),
            ]),
            locale_fallbacks: BTreeMap::new(),
            packs: vec![
                PackEntry {
                    locale: "ko".to_string(),
                    native_name: "한국어".to_string(),
                    resource_id: "music".to_string(),
                    audio_revision: "audio_v1".to_string(),
                    subtitle_revision: "1.4.2".to_string(),
                    tier: "approved".to_string(),
                    coverage: Coverage::default(),
                    bundle_zip: Some(BundleZip {
                        filename: "pack.ko.zip".to_string(),
                        url: format!("http://{addr}/pack.ko.zip"),
                        sha256: "aa".repeat(32),
                        bytes: 99_999,
                    }),
                    resource_revision: Some(2),
                    structure_sha256: Some(ko_sha),
                    baseline: None,
                    patches: Vec::new(),
                },
                PackEntry {
                    locale: "ru".to_string(),
                    native_name: "Русский".to_string(),
                    resource_id: "music".to_string(),
                    audio_revision: "audio_v1".to_string(),
                    subtitle_revision: "1.4.2".to_string(),
                    tier: "approved".to_string(),
                    coverage: Coverage::default(),
                    bundle_zip: None,
                    resource_revision: Some(2),
                    structure_sha256: Some(ru_sha),
                    baseline: None,
                    patches: vec![PatchAsset {
                        filename: "subtitles.music.ru.1-2.json.gz".to_string(),
                        url: format!("http://{addr}/subtitles.music.ru.1-2.json.gz"),
                        sha256: sha256_hex(&patch_gz),
                        bytes: patch_gz.len() as u64,
                        from_revision: 1,
                        to_revision: 2,
                        changes: 1,
                        uncompressed_bytes: raw_patch.len() as u64,
                    }],
                },
            ],
        };

        let mut state = UpdateState::default();
        let updated = sync_installed_languages_with_index(&db_dir, &index, &mut state);
        assert_eq!(updated, vec!["ru".to_string()]);
        assert!(state.lang_sha256.contains_key("ko"));
        assert!(state.lang_sha256.contains_key("ru"));

        let ru_text: String = Connection::open(&ru_path)
            .unwrap()
            .query_row("SELECT zh FROM subtitle_cue WHERE cue_id = 'c1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(ru_text, "UpdatedRu");

        // Second sync with identical index must be throttled with zero new HTTP requests.
        let updated_again = sync_installed_languages_with_index(&db_dir, &index, &mut state);
        assert!(updated_again.is_empty());
        assert_eq!(
            *requests.lock().unwrap(),
            vec!["/subtitles.music.ru.1-2.json.gz".to_string()]
        );

        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
    }
}
