mod delta;

use crate::{
    fetch::{locate_central_directory, parse_central_directory, write_decoded_entry},
    http_agent_builder_for_url, parse_retry_after,
    program::sha256_hex,
    request_error, TempFileGuard,
};
use anyhow::{bail, ensure, Context, Result};
use delta::{build_http_agent, is_safe_segment, try_update_locale_delta, LocaleDeltaOutcome};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    thread,
    time::Duration,
};

pub const UPSTREAM_INDEX_URL: &str =
    "https://github.com/liusihang/GTAVI-LocalizationPlus-Translations/releases/latest/download/index.json";

const FALLBACK_INDEX_JSON: &str = include_str!("../../translations-index.v1.4.2.json");
const MAX_CD_SIZE: u64 = 16 * 1024 * 1024;
const MAX_PACK_ENTRIES: usize = 256;
const MAX_ENTRY_UNCOMP_SIZE: u64 = 768 * 1024 * 1024;
const MAX_TOTAL_UNCOMP_SIZE: u64 = 1536 * 1024 * 1024;
const MAX_BUNDLE_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
const MAX_DOWNLOAD_ATTEMPTS: usize = 3;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create_in(parent: &Path) -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = parent.join(format!(".leonida-extract-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TranslationsIndex {
    pub schema_version: u32,
    pub release_tag: String,
    #[serde(default)]
    pub update_format: Option<u32>,
    #[serde(default)]
    pub minimum_player_api: Option<u32>,
    #[serde(default)]
    pub locales: BTreeMap<String, String>,
    #[serde(default)]
    pub locale_fallbacks: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub packs: Vec<PackEntry>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PackEntry {
    pub locale: String,
    #[serde(default)]
    pub native_name: String,
    pub resource_id: String,
    #[serde(default)]
    pub audio_revision: String,
    #[serde(default)]
    pub subtitle_revision: String,
    #[serde(default)]
    pub tier: String,
    #[serde(default)]
    pub coverage: Coverage,
    pub bundle_zip: Option<BundleZip>,
    #[serde(default)]
    pub resource_revision: Option<u64>,
    #[serde(default)]
    pub structure_sha256: Option<String>,
    #[serde(default)]
    pub baseline: Option<BaselineAsset>,
    #[serde(default)]
    pub patches: Vec<PatchAsset>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BaselineAsset {
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
    pub from_revision: u64,
    pub to_revision: u64,
    pub uncompressed_bytes: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PatchAsset {
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
    pub from_revision: u64,
    pub to_revision: u64,
    #[serde(default)]
    pub changes: u64,
    pub uncompressed_bytes: u64,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Coverage {
    pub approved: u64,
    pub draft: u64,
    pub outdated: u64,
    pub untranslated: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BundleZip {
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstalledPackSummary {
    pub locale: String,
    pub source: String,
    pub files: Vec<String>,
}

pub fn load_fallback_index() -> Result<TranslationsIndex> {
    serde_json::from_str(FALLBACK_INDEX_JSON).context("parsing bundled translations index")
}

pub fn fetch_index() -> Result<(TranslationsIndex, bool)> {
    let agent = http_agent_builder_for_url(UPSTREAM_INDEX_URL)
        .https_only(true)
        .timeout(Duration::from_secs(10))
        .build();
    match agent
        .get(UPSTREAM_INDEX_URL)
        .set(
            "User-Agent",
            concat!("LeonidaSub/", env!("CARGO_PKG_VERSION")),
        )
        .call()
    {
        Ok(resp) => {
            let text = resp.into_string().context("reading upstream index.json")?;
            let index: TranslationsIndex =
                serde_json::from_str(&text).context("parsing upstream index.json")?;
            Ok((index, true))
        }
        Err(_) => Ok((load_fallback_index()?, false)),
    }
}

pub fn find_bundle_for_locale<'a>(
    index: &'a TranslationsIndex,
    locale: &str,
) -> Option<&'a BundleZip> {
    index
        .packs
        .iter()
        .find(|p| p.locale.eq_ignore_ascii_case(locale))
        .and_then(|p| p.bundle_zip.as_ref())
}

pub(crate) fn is_windows_reserved_device_name(stem: &str) -> bool {
    match stem.len() {
        3 => {
            stem.eq_ignore_ascii_case("CON")
                || stem.eq_ignore_ascii_case("PRN")
                || stem.eq_ignore_ascii_case("AUX")
                || stem.eq_ignore_ascii_case("NUL")
        }
        4 => {
            let prefix_ok =
                stem[..3].eq_ignore_ascii_case("COM") || stem[..3].eq_ignore_ascii_case("LPT");
            prefix_ok && matches!(stem.as_bytes()[3], b'1'..=b'9')
        }
        _ => false,
    }
}

pub fn is_safe_filename(name: &str) -> bool {
    if name.is_empty() || name.starts_with('.') {
        return false;
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("");
    !is_windows_reserved_device_name(stem)
}

fn find_local_zip(filename: &str, search_dirs: &[PathBuf]) -> Option<PathBuf> {
    if !is_safe_filename(filename) {
        return None;
    }
    for dir in search_dirs {
        let candidate = dir.join(filename);
        if candidate.is_file() {
            return Some(candidate);
        }
        if let Some(parent) = dir.parent() {
            let parent_cand = parent.join(filename);
            if parent_cand.is_file() {
                return Some(parent_cand);
            }
        }
    }
    None
}

fn safe_rel_path(name: &str) -> Result<PathBuf> {
    ensure!(!name.contains('\0'), "NUL byte in zip archive path");
    ensure!(
        !name.starts_with('/') && !name.starts_with('\\'),
        "absolute path inside zip archive: {name}"
    );
    let normalized = name.replace('\\', "/");
    let mut out = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(part) => {
                if part.to_string_lossy().contains(':') {
                    bail!("colon or drive prefix inside zip archive: {name}");
                }
                out.push(part);
            }
            Component::CurDir => {}
            _ => bail!("unsafe path inside zip archive: {name}"),
        }
    }
    ensure!(!out.as_os_str().is_empty(), "empty path in zip archive");
    Ok(out)
}

pub fn extract_pack_zip(zip_path: &Path, languages_dir: &Path) -> Result<Vec<String>> {
    fs::create_dir_all(languages_dir)?;
    let mut file = File::open(zip_path)
        .with_context(|| format!("opening language pack {}", zip_path.display()))?;
    let file_len = file.metadata()?.len();
    let tail_len = file_len.min(128 * 1024);
    file.seek(SeekFrom::Start(file_len - tail_len))?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail)?;

    let (cd_off, cd_size) = locate_central_directory(&tail)?;
    ensure!(
        cd_size <= MAX_CD_SIZE,
        "ZIP central directory exceeds size limit ({cd_size} bytes)"
    );
    ensure!(
        cd_off
            .checked_add(cd_size)
            .is_some_and(|end| end <= file_len),
        "ZIP central directory out of bounds"
    );
    file.seek(SeekFrom::Start(cd_off))?;
    let mut cd = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd)?;
    let entries = parse_central_directory(&cd)?;
    ensure!(
        entries.len() <= MAX_PACK_ENTRIES,
        "ZIP archive contains too many entries ({})",
        entries.len()
    );

    let stage = TempDirGuard::create_in(languages_dir)?;
    let mut staged: Vec<(PathBuf, PathBuf, String)> = Vec::new();
    let mut seen_paths: BTreeSet<String> = BTreeSet::new();
    let mut total_uncomp: u64 = 0;

    for entry in &entries {
        if entry.name.ends_with('/') || entry.name.ends_with('\\') {
            continue;
        }
        let rel = safe_rel_path(&entry.name)?;
        let rel = rel.strip_prefix("languages").unwrap_or(&rel).to_path_buf();
        ensure!(
            !rel.as_os_str().is_empty(),
            "empty relative path after stripping prefix: {}",
            entry.name
        );
        let display = rel.to_string_lossy().replace('\\', "/");
        ensure!(
            seen_paths.insert(display.to_ascii_lowercase()),
            "duplicate entry inside zip archive: {}",
            entry.name
        );
        ensure!(
            entry.uncomp_size <= MAX_ENTRY_UNCOMP_SIZE,
            "ZIP entry {} exceeds max uncompressed size ({})",
            entry.name,
            entry.uncomp_size
        );
        total_uncomp = total_uncomp
            .checked_add(entry.uncomp_size)
            .context("ZIP total uncompressed size overflow")?;
        ensure!(
            total_uncomp <= MAX_TOTAL_UNCOMP_SIZE,
            "ZIP archive exceeds max total uncompressed size ({total_uncomp})"
        );

        file.seek(SeekFrom::Start(entry.lfh_offset))?;
        let mut lfh = [0u8; 30];
        file.read_exact(&mut lfh)?;
        ensure!(&lfh[0..4] == b"PK\x03\x04", "invalid ZIP local file header");
        let fn_len = u16::from_le_bytes([lfh[26], lfh[27]]) as usize;
        let ex_len = u16::from_le_bytes([lfh[28], lfh[29]]) as u64;
        let mut lfh_name = vec![0u8; fn_len];
        file.read_exact(&mut lfh_name)?;
        ensure!(
            lfh_name == entry.name.as_bytes(),
            "ZIP local header filename mismatch for {}",
            entry.name
        );
        let data_off = entry
            .lfh_offset
            .checked_add(30 + fn_len as u64 + ex_len)
            .context("ZIP data offset overflow")?;
        ensure!(
            data_off
                .checked_add(entry.comp_size)
                .is_some_and(|end| end <= file_len),
            "ZIP entry {} data out of bounds",
            entry.name
        );
        ensure!(
            entry.comp_size <= MAX_ENTRY_UNCOMP_SIZE,
            "ZIP entry {} compressed size exceeds limit",
            entry.name
        );
        file.seek(SeekFrom::Start(data_off))?;
        let mut comp = vec![0u8; entry.comp_size as usize];
        file.read_exact(&mut comp)?;

        let stage_dst = stage.0.join(&rel);
        if let Some(parent) = stage_dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out_file = File::create(&stage_dst)?;
        write_decoded_entry(comp.as_slice(), entry, false, &mut out_file)
            .with_context(|| format!("extracting {}", entry.name))?;
        drop(out_file);

        let final_dst = languages_dir.join(&rel);
        staged.push((stage_dst, final_dst, display));
    }

    let tx_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut committed: Vec<(PathBuf, Option<PathBuf>)> = Vec::with_capacity(staged.len());
    let mut extracted = Vec::with_capacity(staged.len());
    let commit_result: Result<()> = (|| {
        for (stage_dst, final_dst, display) in &staged {
            if let Some(parent) = final_dst.parent() {
                fs::create_dir_all(parent)?;
            }
            let backup = if final_dst.exists() {
                let bak = final_dst.with_file_name(format!(
                    "{}.bak_{}_{tx_id}",
                    final_dst
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file"),
                    std::process::id()
                ));
                fs::rename(final_dst, &bak)
                    .with_context(|| format!("backing up {}", final_dst.display()))?;
                Some(bak)
            } else {
                None
            };
            committed.push((final_dst.clone(), backup));
            fs::rename(stage_dst, final_dst)
                .with_context(|| format!("installing {}", final_dst.display()))?;
            extracted.push(display.clone());
        }
        Ok(())
    })();

    if let Err(err) = commit_result {
        for (final_dst, backup) in committed.iter().rev() {
            let _ = match backup {
                Some(bak) => fs::rename(bak, final_dst),
                None => fs::remove_file(final_dst),
            };
        }
        return Err(err);
    }

    for (_, backup) in committed {
        if let Some(bak) = backup {
            let _ = fs::remove_file(bak);
        }
    }
    Ok(extracted)
}

pub fn load_local_index(search_dirs: &[PathBuf]) -> Option<TranslationsIndex> {
    for dir in search_dirs {
        let candidate = dir.join("index.json");
        if candidate.is_file() {
            if let Ok(text) = fs::read_to_string(&candidate) {
                if let Ok(index) = serde_json::from_str::<TranslationsIndex>(&text) {
                    return Some(index);
                }
            }
        }
        if let Some(parent) = dir.parent() {
            let parent_cand = parent.join("index.json");
            if parent_cand.is_file() {
                if let Ok(text) = fs::read_to_string(&parent_cand) {
                    if let Ok(index) = serde_json::from_str::<TranslationsIndex>(&text) {
                        return Some(index);
                    }
                }
            }
        }
    }
    None
}

pub fn fetch_index_with_search(search_dirs: &[PathBuf]) -> Result<(TranslationsIndex, bool)> {
    let (index, online) = fetch_index()?;
    if online {
        return Ok((index, true));
    }
    if let Some(local) = load_local_index(search_dirs) {
        return Ok((local, false));
    }
    Ok((index, false))
}

pub fn fetch_language_packs(
    dst_db_dir: &Path,
    locales: &[String],
    local_search_dirs: &[PathBuf],
    force: bool,
) -> Result<Vec<InstalledPackSummary>> {
    if locales.is_empty() {
        return Ok(Vec::new());
    }
    let mut search = vec![dst_db_dir.to_path_buf()];
    search.extend(local_search_dirs.iter().cloned());
    if let Ok(cwd) = std::env::current_dir() {
        search.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            search.push(parent.to_path_buf());
        }
    }
    let (index, _) = fetch_index_with_search(&search)?;
    fetch_language_packs_with_index(dst_db_dir, locales, &search, force, &index)
}

fn dir_has_sqlite(dir: &Path) -> bool {
    dir.is_dir()
        && fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
            e.path()
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sqlite"))
        })
}

fn has_all_expected_channels(dir: &Path, locale_entries: &[&PackEntry]) -> bool {
    let expected: BTreeSet<&str> = locale_entries
        .iter()
        .map(|e| e.resource_id.as_str())
        .filter(|id| is_safe_segment(id))
        .collect();
    if expected.is_empty() {
        return dir_has_sqlite(dir);
    }
    expected
        .into_iter()
        .all(|id| dir.join(format!("{id}.sqlite")).is_file())
}

pub fn fetch_language_packs_with_index(
    dst_db_dir: &Path,
    locales: &[String],
    search: &[PathBuf],
    force: bool,
    index: &TranslationsIndex,
) -> Result<Vec<InstalledPackSummary>> {
    if locales.is_empty() {
        return Ok(Vec::new());
    }
    let languages_dir = dst_db_dir.join("languages");
    let mut results = Vec::new();

    for raw_locale in locales {
        let raw_locale = raw_locale.trim();
        if raw_locale.is_empty() || raw_locale.eq_ignore_ascii_case("en") {
            continue;
        }
        ensure!(
            is_safe_segment(raw_locale),
            "invalid locale name: {raw_locale}"
        );
        let locale_entries: Vec<&PackEntry> = index
            .packs
            .iter()
            .filter(|p| p.locale.eq_ignore_ascii_case(raw_locale))
            .collect();
        if locale_entries.is_empty() {
            if raw_locale.eq_ignore_ascii_case("zh-Hans") {
                continue;
            }
            bail!(
                "no language pack available for '{raw_locale}' in upstream index ({})",
                index.release_tag
            );
        }
        let locale = locale_entries[0].locale.as_str();
        ensure!(
            is_safe_segment(locale),
            "invalid locale name in upstream index: {locale}"
        );
        let target_locale_dir = languages_dir.join(locale);

        let bundle = locale_entries.iter().find_map(|p| p.bundle_zip.as_ref());
        let has_local_sqlite = dir_has_sqlite(&target_locale_dir);
        if !has_local_sqlite {
            if let Some(bundle) = bundle {
                if let Some(local) = find_local_zip(&bundle.filename, search) {
                    let bytes = fs::read(&local)?;
                    if sha256_hex(&bytes).eq_ignore_ascii_case(&bundle.sha256) {
                        let files = extract_pack_zip(&local, &languages_dir)?;
                        results.push(InstalledPackSummary {
                            locale: locale.to_string(),
                            source: "local-zip".to_string(),
                            files,
                        });
                        continue;
                    }
                }
            }
        }

        match try_update_locale_delta(dst_db_dir, locale, &locale_entries, bundle, force, index)? {
            LocaleDeltaOutcome::Done(summary) => {
                results.push(summary);
                continue;
            }
            LocaleDeltaOutcome::FallbackToBundle => {}
            LocaleDeltaOutcome::ProtocolUnsupported => {
                if !force && has_all_expected_channels(&target_locale_dir, &locale_entries) {
                    results.push(InstalledPackSummary {
                        locale: locale.to_string(),
                        source: "already-installed".to_string(),
                        files: Vec::new(),
                    });
                    continue;
                }
            }
        }

        let Some(bundle) = bundle else {
            if locale.eq_ignore_ascii_case("zh-Hans") {
                continue;
            }
            bail!(
                "no language pack bundle available for '{locale}' in upstream index ({})",
                index.release_tag
            );
        };

        let (zip_path, source, _temp_guard) =
            if let Some(local) = find_local_zip(&bundle.filename, search) {
                let bytes = fs::read(&local)?;
                let digest = sha256_hex(&bytes);
                if digest.eq_ignore_ascii_case(&bundle.sha256) {
                    (local, "local-zip".to_string(), None)
                } else {
                    download_bundle(bundle, dst_db_dir)?
                }
            } else {
                download_bundle(bundle, dst_db_dir)?
            };

        let files = extract_pack_zip(&zip_path, &languages_dir)?;
        results.push(InstalledPackSummary {
            locale: locale.to_string(),
            source,
            files,
        });
    }
    Ok(results)
}

fn download_bundle(
    bundle: &BundleZip,
    dst_db_dir: &Path,
) -> Result<(PathBuf, String, Option<TempFileGuard>)> {
    ensure!(
        is_safe_filename(&bundle.filename),
        "unsafe bundle filename: {}",
        bundle.filename
    );
    fs::create_dir_all(dst_db_dir)?;
    let dst = dst_db_dir.join(&bundle.filename);
    let (guard, mut file) = TempFileGuard::create(&dst)?;
    let agent = build_http_agent(&bundle.url);
    let mut last_err = None;
    let mut resp_opt = None;
    for attempt in 0..MAX_DOWNLOAD_ATTEMPTS {
        match agent
            .get(&bundle.url)
            .set(
                "User-Agent",
                concat!("LeonidaSub/", env!("CARGO_PKG_VERSION")),
            )
            .call()
        {
            Ok(resp) => {
                resp_opt = Some(resp);
                break;
            }
            Err(ureq::Error::Status(code @ (403 | 429), resp))
                if attempt + 1 < MAX_DOWNLOAD_ATTEMPTS =>
            {
                let wait = parse_retry_after(resp.header("Retry-After"), 30)
                    .unwrap_or_else(|| Duration::from_secs(1u64 << attempt));
                last_err = Some(anyhow::anyhow!("HTTP {code}"));
                thread::sleep(wait);
            }
            Err(err) => {
                return Err(request_error(err))
                    .with_context(|| format!("downloading {}", bundle.filename));
            }
        }
    }
    let resp = resp_opt
        .ok_or_else(|| last_err.unwrap_or_else(|| anyhow::anyhow!("download failed")))
        .with_context(|| format!("downloading {}", bundle.filename))?;

    let mut reader = resp.into_reader().take(MAX_BUNDLE_DOWNLOAD_BYTES + 1);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(
            total <= MAX_BUNDLE_DOWNLOAD_BYTES,
            "downloaded bundle {} exceeds maximum allowed size ({MAX_BUNDLE_DOWNLOAD_BYTES} bytes)",
            bundle.filename
        );
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])?;
    }
    file.flush()?;
    drop(file);
    let digest = {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(64);
        for byte in hasher.finalize() {
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    };
    ensure!(
        digest.eq_ignore_ascii_case(&bundle.sha256),
        "SHA-256 mismatch for {}: expected {}, got {}",
        bundle.filename,
        bundle.sha256,
        digest
    );
    let path = guard.0.clone();
    Ok((path, "downloaded".to_string(), Some(guard)))
}

#[derive(Debug, Serialize)]
struct LangsReport {
    release_tag: String,
    online: bool,
    installed: Vec<String>,
    upstream: Vec<UpstreamLangSummary>,
}

#[derive(Debug, Serialize)]
struct UpstreamLangSummary {
    locale: String,
    native_name: String,
    channels: Vec<ChannelCoverage>,
}

#[derive(Debug, Serialize)]
struct ChannelCoverage {
    resource_id: String,
    approved: u64,
    total: u64,
}

pub fn cmd_langs(db_dir: Option<&Path>, json_out: bool) -> Result<()> {
    let (index, online) = fetch_index()?;
    let installed = db_dir
        .filter(|d| d.is_dir())
        .map(leonida_db::discover_languages)
        .unwrap_or_default();

    let mut grouped: BTreeMap<String, (String, Vec<ChannelCoverage>)> = BTreeMap::new();
    for pack in &index.packs {
        let entry = grouped
            .entry(pack.locale.clone())
            .or_insert_with(|| (pack.native_name.clone(), Vec::new()));
        entry.1.push(ChannelCoverage {
            resource_id: pack.resource_id.clone(),
            approved: pack.coverage.approved,
            total: pack.coverage.total,
        });
    }
    let upstream: Vec<UpstreamLangSummary> = grouped
        .into_iter()
        .map(|(locale, (native_name, channels))| UpstreamLangSummary {
            locale,
            native_name,
            channels,
        })
        .collect();

    if json_out {
        let report = LangsReport {
            release_tag: index.release_tag,
            online,
            installed,
            upstream,
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }

    println!(
        "Upstream translations index: {} ({})",
        index.release_tag,
        if online { "online" } else { "offline snapshot" }
    );
    if !installed.is_empty() {
        println!("Installed locally: {}", installed.join(", "));
    }
    for lang in &upstream {
        let channels = lang
            .channels
            .iter()
            .map(|c| format!("{}={}/{}", c.resource_id, c.approved, c.total))
            .collect::<Vec<_>>()
            .join(", ");
        println!("  {:8} ({}) -> {}", lang.locale, lang.native_name, channels);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use rusqlite::Connection;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
    };

    struct LoopbackServer {
        base_url: String,
        requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl LoopbackServer {
        fn start(routes: BTreeMap<String, Vec<u8>>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let req_clone = Arc::clone(&requests);
            let stop_clone = Arc::clone(&stop);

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
                                if let Some(body) = routes.get(&path) {
                                    let head = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                        body.len()
                                    );
                                    let _ = stream.write_all(head.as_bytes());
                                    let _ = stream.write_all(body);
                                } else {
                                    let _ = stream.write_all(
                                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                    );
                                }
                                let _ = stream.flush();
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                base_url: format!("http://{addr}"),
                requests,
                stop,
                handle: Some(handle),
            }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for LoopbackServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn gzip_bytes(data: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    struct TestChannelSpec<'a> {
        locale: &'a str,
        resource_id: &'a str,
        audio_rev: &'a str,
        structure_sha: &'a str,
        resource_rev: u64,
        subtitle_rev: &'a str,
    }

    fn create_channel_sqlite(
        path: &Path,
        spec: &TestChannelSpec<'_>,
        cues: &[(&str, i64, &str, &str)],
    ) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let _ = fs::remove_file(path);
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE subtitle_cue (
                 audio_id TEXT,
                 a REAL,
                 b REAL,
                 src TEXT,
                 zh TEXT,
                 speaker TEXT,
                 cue_id TEXT UNIQUE,
                 source_rev INTEGER
             );",
        )
        .unwrap();
        for (k, v) in [
            ("schema_version", "1"),
            ("subtitle_db_format", "1"),
            ("language", spec.locale),
            ("resource_id", spec.resource_id),
            ("pack_tier", "approved"),
            ("audio_revision", spec.audio_rev),
            ("structure_sha256", spec.structure_sha),
            ("resource_revision", &spec.resource_rev.to_string()),
            ("subtitle_revision", spec.subtitle_rev),
        ] {
            conn.execute("INSERT INTO meta (key, value) VALUES (?1, ?2)", [k, v])
                .unwrap();
        }
        for (cue_id, source_rev, src, zh) in cues {
            conn.execute(
                "INSERT INTO subtitle_cue (audio_id, a, b, src, zh, speaker, cue_id, source_rev)
                 VALUES ('a1', 0.0, 1.0, ?1, ?2, '', ?3, ?4)",
                rusqlite::params![src, zh, cue_id, source_rev],
            )
            .unwrap();
        }
    }

    fn read_cue_text(path: &Path, cue_id: &str) -> String {
        let conn = Connection::open(path).unwrap();
        conn.query_row(
            "SELECT zh FROM subtitle_cue WHERE cue_id = ?1",
            [cue_id],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn make_baseline_asset(
        base_url: &str,
        filename: &str,
        sqlite_bytes: &[u8],
        rev: u64,
    ) -> (BaselineAsset, Vec<u8>) {
        let gz = gzip_bytes(sqlite_bytes);
        let asset = BaselineAsset {
            filename: filename.to_string(),
            url: format!("{base_url}/{filename}"),
            sha256: sha256_hex(&gz),
            bytes: gz.len() as u64,
            from_revision: rev,
            to_revision: rev,
            uncompressed_bytes: sqlite_bytes.len() as u64,
        };
        (asset, gz)
    }

    fn make_patch_asset(
        base_url: &str,
        filename: &str,
        payload: &serde_json::Value,
        from_rev: u64,
        to_rev: u64,
        changes: u64,
    ) -> (PatchAsset, Vec<u8>) {
        let raw = serde_json::to_vec(payload).unwrap();
        let gz = gzip_bytes(&raw);
        let asset = PatchAsset {
            filename: filename.to_string(),
            url: format!("{base_url}/{filename}"),
            sha256: sha256_hex(&gz),
            bytes: gz.len() as u64,
            from_revision: from_rev,
            to_revision: to_rev,
            changes,
            uncompressed_bytes: raw.len() as u64,
        };
        (asset, gz)
    }

    #[test]
    fn bundled_translations_index_parses_protocol_v1_baselines_and_patches() {
        let index = load_fallback_index().unwrap();
        assert_eq!(index.schema_version, 1);
        assert_eq!(index.release_tag, "v1.4.2");
        assert_eq!(index.update_format, Some(1));
        assert_eq!(index.minimum_player_api, Some(1));

        for loc in ["ko", "ru", "zh-Hans", "zh-Hant"] {
            assert!(find_bundle_for_locale(&index, loc).is_some(), "{loc}");
            let packs: Vec<_> = index.packs.iter().filter(|p| p.locale == loc).collect();
            assert!(!packs.is_empty(), "no packs for {loc}");
            for p in packs {
                let rev = p.resource_revision.expect("resource_revision");
                assert!(rev >= 1, "{loc}/{}", p.resource_id);
                assert!(
                    p.structure_sha256.as_deref().is_some_and(|s| s.len() == 64),
                    "structure_sha256 for {loc}/{}",
                    p.resource_id
                );
                let baseline = p.baseline.as_ref().expect("baseline");
                assert_eq!(baseline.from_revision, rev);
                assert_eq!(baseline.to_revision, rev);
                assert!(baseline.bytes > 0);
                assert!(baseline.uncompressed_bytes > baseline.bytes);
            }
        }

        let ru_music = index
            .packs
            .iter()
            .find(|p| p.locale == "ru" && p.resource_id == "music")
            .unwrap();
        assert_eq!(ru_music.resource_revision, Some(3));
        assert_eq!(ru_music.patches.len(), 1);
        assert_eq!(ru_music.patches[0].from_revision, 2);
        assert_eq!(ru_music.patches[0].to_revision, 3);
        assert_eq!(ru_music.patches[0].changes, 6194);
        assert_eq!(ru_music.patches[0].bytes, 114309);
        assert_eq!(ru_music.patches[0].uncompressed_bytes, 875878);

        let ru_radio = index
            .packs
            .iter()
            .find(|p| p.locale == "ru" && p.resource_id == "radio")
            .unwrap();
        assert_eq!(ru_radio.resource_revision, Some(2));
        assert_eq!(ru_radio.patches.len(), 1);
        assert_eq!(ru_radio.patches[0].from_revision, 1);
        assert_eq!(ru_radio.patches[0].to_revision, 2);
        assert_eq!(ru_radio.patches[0].changes, 32514);
    }

    #[test]
    fn up_to_date_and_newer_local_channels_skip_download_and_prevent_downgrade() {
        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("db");
        let audio_rev = "audio_v1";
        let struct_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

        create_channel_sqlite(
            &db_dir.join("languages/ru/music.sqlite"),
            &TestChannelSpec {
                locale: "ru",
                resource_id: "music",
                audio_rev,
                structure_sha: struct_sha,
                resource_rev: 3,
                subtitle_rev: "1.4.2",
            },
            &[("c1", 1, "Hi", "Привет")],
        );
        create_channel_sqlite(
            &db_dir.join("languages/ru/radio.sqlite"),
            &TestChannelSpec {
                locale: "ru",
                resource_id: "radio",
                audio_rev,
                structure_sha: struct_sha,
                resource_rev: 5,
                subtitle_rev: "1.5.0",
            },
            &[("r1", 1, "Yo", "Новее")],
        );

        let server = LoopbackServer::start(BTreeMap::new());
        let index = TranslationsIndex {
            schema_version: 1,
            release_tag: "v1.4.2".to_string(),
            update_format: Some(1),
            minimum_player_api: Some(1),
            locales: BTreeMap::from([("ru".to_string(), "Русский".to_string())]),
            locale_fallbacks: BTreeMap::new(),
            packs: vec![
                PackEntry {
                    locale: "ru".to_string(),
                    native_name: "Русский".to_string(),
                    resource_id: "music".to_string(),
                    audio_revision: audio_rev.to_string(),
                    subtitle_revision: "1.4.2".to_string(),
                    tier: "approved".to_string(),
                    coverage: Coverage::default(),
                    bundle_zip: Some(BundleZip {
                        filename: "pack.ru.zip".to_string(),
                        url: format!("{}/pack.ru.zip", server.base_url),
                        sha256: "00".repeat(32),
                        bytes: 100_000_000,
                    }),
                    resource_revision: Some(3),
                    structure_sha256: Some(struct_sha.to_string()),
                    baseline: Some(BaselineAsset {
                        filename: "subtitles.music.ru.3.sqlite.gz".to_string(),
                        url: format!("{}/subtitles.music.ru.3.sqlite.gz", server.base_url),
                        sha256: "00".repeat(32),
                        bytes: 500_000,
                        from_revision: 3,
                        to_revision: 3,
                        uncompressed_bytes: 1_000_000,
                    }),
                    patches: Vec::new(),
                },
                PackEntry {
                    locale: "ru".to_string(),
                    native_name: "Русский".to_string(),
                    resource_id: "radio".to_string(),
                    audio_revision: audio_rev.to_string(),
                    subtitle_revision: "1.4.2".to_string(),
                    tier: "approved".to_string(),
                    coverage: Coverage::default(),
                    bundle_zip: None,
                    resource_revision: Some(2),
                    structure_sha256: Some(struct_sha.to_string()),
                    baseline: Some(BaselineAsset {
                        filename: "subtitles.radio.ru.2.sqlite.gz".to_string(),
                        url: format!("{}/subtitles.radio.ru.2.sqlite.gz", server.base_url),
                        sha256: "00".repeat(32),
                        bytes: 500_000,
                        from_revision: 2,
                        to_revision: 2,
                        uncompressed_bytes: 1_000_000,
                    }),
                    patches: Vec::new(),
                },
            ],
        };

        let summaries =
            fetch_language_packs_with_index(&db_dir, &["ru".to_string()], &[], true, &index)
                .unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].source, "up-to-date");
        assert!(summaries[0].files.is_empty());
        assert!(server.requests().is_empty(), "expected 0 HTTP requests");
        assert_eq!(
            read_cue_text(&db_dir.join("languages/ru/radio.sqlite"), "r1"),
            "Новее"
        );
    }

    #[test]
    fn multi_hop_patch_chain_applies_atomically_and_refreshes_meta_and_pack_json() {
        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("db");
        let audio_rev = "audio_music_v1";
        let struct_sha = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

        let music_path = db_dir.join("languages/ru/music.sqlite");
        create_channel_sqlite(
            &music_path,
            &TestChannelSpec {
                locale: "ru",
                resource_id: "music",
                audio_rev,
                structure_sha: struct_sha,
                resource_rev: 1,
                subtitle_rev: "1.4.0",
            },
            &[
                ("c1", 1, "One", "Один"),
                ("c2", 2, "Two", "Два"),
                ("c3", 1, "Three", "Три"),
            ],
        );

        let p1_json = serde_json::json!({
            "patch_format": 1,
            "locale": "ru",
            "resource_id": "music",
            "pack_tier": "approved",
            "audio_revision": audio_rev,
            "structure_sha256": struct_sha,
            "from_revision": 1,
            "to_revision": 2,
            "changes": [
                {"op": "set_translation", "cue_id": "c1", "source_rev": 1, "text": "Один-v2"},
                {"op": "clear_translation", "cue_id": "c2", "source_rev": 2}
            ]
        });
        let p2_json = serde_json::json!({
            "patch_format": 1,
            "locale": "ru",
            "resource_id": "music",
            "pack_tier": "approved",
            "audio_revision": audio_rev,
            "structure_sha256": struct_sha,
            "from_revision": 2,
            "to_revision": 3,
            "changes": [
                {"op": "set_translation", "cue_id": "c1", "source_rev": 1, "text": "Один-v3"},
                {"op": "set_translation", "cue_id": "c3", "source_rev": 1, "text": "Три-v3"}
            ]
        });

        let mut routes = BTreeMap::new();
        let server_placeholder = "http://127.0.0.1:0";
        let (mut p1, p1_gz) = make_patch_asset(
            server_placeholder,
            "subtitles.music.ru.1-2.json.gz",
            &p1_json,
            1,
            2,
            2,
        );
        let (mut p2, p2_gz) = make_patch_asset(
            server_placeholder,
            "subtitles.music.ru.2-3.json.gz",
            &p2_json,
            2,
            3,
            2,
        );
        routes.insert(format!("/{}", p1.filename), p1_gz);
        routes.insert(format!("/{}", p2.filename), p2_gz);

        let server = LoopbackServer::start(routes);
        p1.url = format!("{}/{}", server.base_url, p1.filename);
        p2.url = format!("{}/{}", server.base_url, p2.filename);

        let index = TranslationsIndex {
            schema_version: 1,
            release_tag: "v1.4.2".to_string(),
            update_format: Some(1),
            minimum_player_api: Some(1),
            locales: BTreeMap::from([("ru".to_string(), "Русский".to_string())]),
            locale_fallbacks: BTreeMap::new(),
            packs: vec![PackEntry {
                locale: "ru".to_string(),
                native_name: "Русский".to_string(),
                resource_id: "music".to_string(),
                audio_revision: audio_rev.to_string(),
                subtitle_revision: "1.4.2".to_string(),
                tier: "approved".to_string(),
                coverage: Coverage::default(),
                bundle_zip: Some(BundleZip {
                    filename: "pack.ru.zip".to_string(),
                    url: format!("{}/pack.ru.zip", server.base_url),
                    sha256: "00".repeat(32),
                    bytes: 139_000_000,
                }),
                resource_revision: Some(3),
                structure_sha256: Some(struct_sha.to_string()),
                baseline: Some(BaselineAsset {
                    filename: "subtitles.music.ru.3.sqlite.gz".to_string(),
                    url: format!("{}/subtitles.music.ru.3.sqlite.gz", server.base_url),
                    sha256: "00".repeat(32),
                    bytes: 2_000_000,
                    from_revision: 3,
                    to_revision: 3,
                    uncompressed_bytes: 7_000_000,
                }),
                patches: vec![p1, p2],
            }],
        };

        let summaries =
            fetch_language_packs_with_index(&db_dir, &["ru".to_string()], &[], true, &index)
                .unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].source, "delta-patch");
        assert_eq!(
            server.requests(),
            vec![
                "/subtitles.music.ru.1-2.json.gz".to_string(),
                "/subtitles.music.ru.2-3.json.gz".to_string(),
            ]
        );
        assert_eq!(read_cue_text(&music_path, "c1"), "Один-v3");
        assert_eq!(read_cue_text(&music_path, "c2"), "");
        assert_eq!(read_cue_text(&music_path, "c3"), "Три-v3");

        let meta = delta::probe_local_channel(&music_path).unwrap();
        assert_eq!(meta.resource_revision, Some(3));
        assert_eq!(meta.subtitle_revision.as_deref(), Some("1.4.2"));
        assert_eq!(meta.pack_tier.as_deref(), Some("approved"));

        let pack_json: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(db_dir.join("languages/ru/pack.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(pack_json["schema_version"], 1);
        assert_eq!(pack_json["locale"], "ru");
        assert_eq!(pack_json["native_name"], "Русский");
        assert_eq!(pack_json["pack_tier"], "approved");
        assert_eq!(pack_json["subtitle_revision"], "1.4.2");
    }

    #[test]
    fn bad_patch_source_rev_or_corrupt_hash_falls_back_to_single_channel_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("db");
        let audio_rev = "audio_music_v1";
        let struct_sha = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

        let music_path = db_dir.join("languages/ru/music.sqlite");
        create_channel_sqlite(
            &music_path,
            &TestChannelSpec {
                locale: "ru",
                resource_id: "music",
                audio_rev,
                structure_sha: struct_sha,
                resource_rev: 1,
                subtitle_rev: "1.4.0",
            },
            &[("c1", 1, "One", "Old")],
        );

        let baseline_src = dir.path().join("baseline_music_rev2.sqlite");
        create_channel_sqlite(
            &baseline_src,
            &TestChannelSpec {
                locale: "ru",
                resource_id: "music",
                audio_rev,
                structure_sha: struct_sha,
                resource_rev: 2,
                subtitle_rev: "1.4.2",
            },
            &[("c1", 1, "One", "RecoveredFromBaseline")],
        );
        let baseline_raw = fs::read(&baseline_src).unwrap();

        // Case 1: source_rev mismatch in patch triggers fallback to baseline.
        let bad_patch_json = serde_json::json!({
            "patch_format": 1,
            "locale": "ru",
            "resource_id": "music",
            "pack_tier": "approved",
            "audio_revision": audio_rev,
            "structure_sha256": struct_sha,
            "from_revision": 1,
            "to_revision": 2,
            "changes": [
                {"op": "set_translation", "cue_id": "c1", "source_rev": 999, "text": "Bad"}
            ]
        });

        let (mut patch_asset, patch_gz) = make_patch_asset(
            "http://127.0.0.1:0",
            "subtitles.music.ru.1-2.json.gz",
            &bad_patch_json,
            1,
            2,
            1,
        );
        let (mut base_asset, base_gz) = make_baseline_asset(
            "http://127.0.0.1:0",
            "subtitles.music.ru.2.sqlite.gz",
            &baseline_raw,
            2,
        );
        // Ensure baseline is reported larger than patch so patch is attempted first.
        base_asset.bytes = patch_asset.bytes + 10_000;

        let mut routes = BTreeMap::new();
        routes.insert(format!("/{}", patch_asset.filename), patch_gz);
        routes.insert(format!("/{}", base_asset.filename), base_gz.clone());
        let server = LoopbackServer::start(routes);
        patch_asset.url = format!("{}/{}", server.base_url, patch_asset.filename);
        base_asset.url = format!("{}/{}", server.base_url, base_asset.filename);

        let index = TranslationsIndex {
            schema_version: 1,
            release_tag: "v1.4.2".to_string(),
            update_format: Some(1),
            minimum_player_api: Some(1),
            locales: BTreeMap::from([("ru".to_string(), "Русский".to_string())]),
            locale_fallbacks: BTreeMap::new(),
            packs: vec![PackEntry {
                locale: "ru".to_string(),
                native_name: "Русский".to_string(),
                resource_id: "music".to_string(),
                audio_revision: audio_rev.to_string(),
                subtitle_revision: "1.4.2".to_string(),
                tier: "approved".to_string(),
                coverage: Coverage::default(),
                bundle_zip: Some(BundleZip {
                    filename: "pack.ru.zip".to_string(),
                    url: format!("{}/pack.ru.zip", server.base_url),
                    sha256: "00".repeat(32),
                    bytes: 139_000_000,
                }),
                resource_revision: Some(2),
                structure_sha256: Some(struct_sha.to_string()),
                baseline: Some(base_asset.clone()),
                patches: vec![patch_asset.clone()],
            }],
        };

        let summaries =
            fetch_language_packs_with_index(&db_dir, &["ru".to_string()], &[], true, &index)
                .unwrap();
        assert_eq!(summaries[0].source, "delta-baseline");
        assert_eq!(read_cue_text(&music_path, "c1"), "RecoveredFromBaseline");
        assert_eq!(
            server.requests(),
            vec![
                "/subtitles.music.ru.1-2.json.gz".to_string(),
                "/subtitles.music.ru.2.sqlite.gz".to_string(),
            ]
        );

        // Case 2: SHA-256 mismatch on patch also falls back to baseline cleanly.
        create_channel_sqlite(
            &music_path,
            &TestChannelSpec {
                locale: "ru",
                resource_id: "music",
                audio_rev,
                structure_sha: struct_sha,
                resource_rev: 1,
                subtitle_rev: "1.4.0",
            },
            &[("c1", 1, "One", "OldAgain")],
        );
        let mut corrupt_routes = BTreeMap::new();
        corrupt_routes.insert(format!("/{}", patch_asset.filename), b"corrupt-gz".to_vec());
        corrupt_routes.insert(format!("/{}", base_asset.filename), base_gz);
        let server2 = LoopbackServer::start(corrupt_routes);
        let mut index2 = index;
        index2.packs[0].patches[0].url = format!("{}/{}", server2.base_url, patch_asset.filename);
        index2.packs[0].baseline.as_mut().unwrap().url =
            format!("{}/{}", server2.base_url, base_asset.filename);

        let summaries2 =
            fetch_language_packs_with_index(&db_dir, &["ru".to_string()], &[], true, &index2)
                .unwrap();
        assert_eq!(summaries2[0].source, "delta-baseline");
        assert_eq!(read_cue_text(&music_path, "c1"), "RecoveredFromBaseline");
    }

    #[test]
    fn structure_change_skips_patches_for_changed_channel_and_leaves_unchanged_channels_untouched()
    {
        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("db");
        let audio_rev = "audio_v1";
        let old_struct = "1111111111111111111111111111111111111111111111111111111111111111";
        let new_struct = "2222222222222222222222222222222222222222222222222222222222222222";
        let npc_struct = "3333333333333333333333333333333333333333333333333333333333333333";

        let music_path = db_dir.join("languages/ru/music.sqlite");
        let npc_path = db_dir.join("languages/ru/npc.sqlite");
        create_channel_sqlite(
            &music_path,
            &TestChannelSpec {
                locale: "ru",
                resource_id: "music",
                audio_rev,
                structure_sha: old_struct,
                resource_rev: 1,
                subtitle_rev: "1.4.0",
            },
            &[("c1", 1, "OldSrc", "OldTr")],
        );
        create_channel_sqlite(
            &npc_path,
            &TestChannelSpec {
                locale: "ru",
                resource_id: "npc",
                audio_rev,
                structure_sha: npc_struct,
                resource_rev: 1,
                subtitle_rev: "1.4.0",
            },
            &[("n1", 1, "Npc", "НПС")],
        );

        let new_music_src = dir.path().join("music_rev2.sqlite");
        create_channel_sqlite(
            &new_music_src,
            &TestChannelSpec {
                locale: "ru",
                resource_id: "music",
                audio_rev,
                structure_sha: new_struct,
                resource_rev: 2,
                subtitle_rev: "1.4.2",
            },
            &[("c1", 2, "NewSrc", "NewTr")],
        );
        let new_music_raw = fs::read(&new_music_src).unwrap();

        let (mut base_asset, base_gz) = make_baseline_asset(
            "http://127.0.0.1:0",
            "subtitles.music.ru.2.sqlite.gz",
            &new_music_raw,
            2,
        );
        let mut routes = BTreeMap::new();
        routes.insert(format!("/{}", base_asset.filename), base_gz);
        let server = LoopbackServer::start(routes);
        base_asset.url = format!("{}/{}", server.base_url, base_asset.filename);

        let index = TranslationsIndex {
            schema_version: 1,
            release_tag: "v1.4.2".to_string(),
            update_format: Some(1),
            minimum_player_api: Some(1),
            locales: BTreeMap::from([("ru".to_string(), "Русский".to_string())]),
            locale_fallbacks: BTreeMap::new(),
            packs: vec![
                PackEntry {
                    locale: "ru".to_string(),
                    native_name: "Русский".to_string(),
                    resource_id: "music".to_string(),
                    audio_revision: audio_rev.to_string(),
                    subtitle_revision: "1.4.2".to_string(),
                    tier: "approved".to_string(),
                    coverage: Coverage::default(),
                    bundle_zip: Some(BundleZip {
                        filename: "pack.ru.zip".to_string(),
                        url: format!("{}/pack.ru.zip", server.base_url),
                        sha256: "00".repeat(32),
                        bytes: 139_000_000,
                    }),
                    resource_revision: Some(2),
                    structure_sha256: Some(new_struct.to_string()),
                    baseline: Some(base_asset),
                    patches: vec![PatchAsset {
                        filename: "subtitles.music.ru.1-2.json.gz".to_string(),
                        url: format!("{}/subtitles.music.ru.1-2.json.gz", server.base_url),
                        sha256: "00".repeat(32),
                        bytes: 100,
                        from_revision: 1,
                        to_revision: 2,
                        changes: 1,
                        uncompressed_bytes: 200,
                    }],
                },
                PackEntry {
                    locale: "ru".to_string(),
                    native_name: "Русский".to_string(),
                    resource_id: "npc".to_string(),
                    audio_revision: audio_rev.to_string(),
                    subtitle_revision: "1.4.2".to_string(),
                    tier: "approved".to_string(),
                    coverage: Coverage::default(),
                    bundle_zip: None,
                    resource_revision: Some(1),
                    structure_sha256: Some(npc_struct.to_string()),
                    baseline: Some(BaselineAsset {
                        filename: "subtitles.npc.ru.1.sqlite.gz".to_string(),
                        url: format!("{}/subtitles.npc.ru.1.sqlite.gz", server.base_url),
                        sha256: "00".repeat(32),
                        bytes: 15_000_000,
                        from_revision: 1,
                        to_revision: 1,
                        uncompressed_bytes: 48_000_000,
                    }),
                    patches: Vec::new(),
                },
            ],
        };

        let summaries =
            fetch_language_packs_with_index(&db_dir, &["ru".to_string()], &[], true, &index)
                .unwrap();
        assert_eq!(summaries[0].source, "delta-baseline");
        assert_eq!(
            server.requests(),
            vec!["/subtitles.music.ru.2.sqlite.gz".to_string()],
            "must skip patch on structure change and never touch unchanged npc channel"
        );
        assert_eq!(read_cue_text(&music_path, "c1"), "NewTr");
        assert_eq!(read_cue_text(&npc_path, "n1"), "НПС");
    }

    #[test]
    fn safe_rel_path_rejects_zip_slip() {
        assert!(safe_rel_path("../evil.sqlite").is_err());
        assert!(safe_rel_path("/etc/passwd").is_err());
        assert!(safe_rel_path("\\windows\\system32").is_err());
        assert!(safe_rel_path("C:/evil.sqlite").is_err());
        assert!(safe_rel_path("ko/radio.sqlite:ads").is_err());
        assert!(safe_rel_path("ko/bad\0.sqlite").is_err());
        assert_eq!(
            safe_rel_path("ko/radio.sqlite").unwrap(),
            PathBuf::from("ko/radio.sqlite")
        );
    }

    fn make_stored_zip(entry_name: &str, data: &[u8]) -> Vec<u8> {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        let crc = !crc;
        let name = entry_name.as_bytes();
        let mut out = Vec::new();
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(data);

        let cd_offset = out.len() as u32;
        out.extend_from_slice(b"PK\x01\x02");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(name);
        let cd_size = out.len() as u32 - cd_offset;

        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn offline_fetch_language_packs_uses_local_index_and_zip() {
        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("db");
        let zip_bytes = make_stored_zip("ko/radio.sqlite", b"sqlite-stub");
        let digest = sha256_hex(&zip_bytes);
        fs::write(dir.path().join("pack.ko.zip"), &zip_bytes).unwrap();

        let index = TranslationsIndex {
            schema_version: 1,
            release_tag: "v-test".to_string(),
            update_format: None,
            minimum_player_api: None,
            locales: BTreeMap::new(),
            locale_fallbacks: BTreeMap::new(),
            packs: vec![PackEntry {
                locale: "ko".to_string(),
                native_name: "한국어".to_string(),
                resource_id: "radio".to_string(),
                audio_revision: String::new(),
                subtitle_revision: String::new(),
                tier: String::new(),
                coverage: Coverage::default(),
                bundle_zip: Some(BundleZip {
                    filename: "pack.ko.zip".to_string(),
                    url: "https://example.invalid/pack.ko.zip".to_string(),
                    sha256: digest,
                    bytes: zip_bytes.len() as u64,
                }),
                resource_revision: None,
                structure_sha256: None,
                baseline: None,
                patches: Vec::new(),
            }],
        };
        fs::write(
            dir.path().join("index.json"),
            serde_json::to_string(&index).unwrap(),
        )
        .unwrap();

        let loaded = load_local_index(&[dir.path().to_path_buf()]).unwrap();
        let installed = fetch_language_packs_with_index(
            &db_dir,
            &["ko".to_string()],
            &[dir.path().to_path_buf()],
            false,
            &loaded,
        )
        .unwrap();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].source, "local-zip");
        assert!(db_dir.join("languages/ko/radio.sqlite").is_file());
    }

    #[test]
    fn patch_chain_planner_chooses_lowest_compressed_bytes_and_minimum_api_gates_delta() {
        let mk = |from: u64, to: u64, bytes: u64| PatchAsset {
            filename: format!("p.{from}-{to}.json.gz"),
            url: String::new(),
            sha256: String::new(),
            bytes,
            from_revision: from,
            to_revision: to,
            changes: 1,
            uncompressed_bytes: bytes * 2,
        };
        let patches = vec![mk(1, 2, 100), mk(2, 3, 150), mk(1, 3, 400)];
        let (chain, total) = delta::find_cheapest_patch_chain(&patches, 1, 3).unwrap();
        assert_eq!(total, 250);
        assert_eq!(chain.len(), 2);
        assert_eq!((chain[0].from_revision, chain[0].to_revision), (1, 2));
        assert_eq!((chain[1].from_revision, chain[1].to_revision), (2, 3));

        // Higher minimum_player_api falls back to bundle_zip instead of delta.
        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("db");
        let zip_bytes = make_stored_zip("ko/radio.sqlite", b"bundle-fallback");
        let digest = sha256_hex(&zip_bytes);
        let mut routes = BTreeMap::new();
        routes.insert("/pack.ko.zip".to_string(), zip_bytes.clone());
        let server = LoopbackServer::start(routes);

        let index = TranslationsIndex {
            schema_version: 1,
            release_tag: "v2.0.0".to_string(),
            update_format: Some(1),
            minimum_player_api: Some(2),
            locales: BTreeMap::new(),
            locale_fallbacks: BTreeMap::new(),
            packs: vec![PackEntry {
                locale: "ko".to_string(),
                native_name: "한국어".to_string(),
                resource_id: "radio".to_string(),
                audio_revision: String::new(),
                subtitle_revision: "2.0.0".to_string(),
                tier: "approved".to_string(),
                coverage: Coverage::default(),
                bundle_zip: Some(BundleZip {
                    filename: "pack.ko.zip".to_string(),
                    url: format!("{}/pack.ko.zip", server.base_url),
                    sha256: digest,
                    bytes: zip_bytes.len() as u64,
                }),
                resource_revision: Some(2),
                structure_sha256: Some("aa".repeat(32)),
                baseline: Some(BaselineAsset {
                    filename: "subtitles.radio.ko.2.sqlite.gz".to_string(),
                    url: format!("{}/subtitles.radio.ko.2.sqlite.gz", server.base_url),
                    sha256: "00".repeat(32),
                    bytes: 10,
                    from_revision: 2,
                    to_revision: 2,
                    uncompressed_bytes: 20,
                }),
                patches: Vec::new(),
            }],
        };

        let summaries =
            fetch_language_packs_with_index(&db_dir, &["ko".to_string()], &[], true, &index)
                .unwrap();
        assert_eq!(summaries[0].source, "downloaded");
        assert_eq!(server.requests(), vec!["/pack.ko.zip".to_string()]);
    }

    fn make_stored_zip_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(entry_name, data) in entries {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            let crc = !crc;
            let name = entry_name.as_bytes();
            let lfh_offset = out.len() as u32;

            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name);
            out.extend_from_slice(data);

            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&lfh_offset.to_le_bytes());
            central.extend_from_slice(name);
        }

        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);

        let count = entries.len() as u16;
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn rejects_malicious_filenames_and_reserved_device_names() {
        for bad in [
            "",
            ".",
            "..",
            ".hidden.zip",
            "../../x",
            "/etc/passwd",
            "a\\b.sqlite",
            "CON.sqlite",
            "con",
            "PrN.zip",
            "AUX.tar.gz",
            "nul",
            "COM1.sqlite",
            "com9.json.gz",
            "LPT1.sqlite",
            "lpt9.zip",
            "a:ads",
            "bad\0name.zip",
        ] {
            assert!(!is_safe_filename(bad), "expected unsafe filename: {bad:?}");
        }
        for good in [
            "pack.ko.zip",
            "subtitles.music.ru.1-2.json.gz",
            "COM0.sqlite",
            "COM10.sqlite",
            "console.sqlite",
        ] {
            assert!(is_safe_filename(good), "expected safe filename: {good:?}");
        }

        for bad_seg in ["", ".", "..", "CON", "nul", "COM1", "lpt9", "../ru", "a/b"] {
            assert!(
                !delta::is_safe_segment(bad_seg),
                "expected unsafe segment: {bad_seg:?}"
            );
        }
        assert!(delta::is_safe_segment("zh-Hans"));
        assert!(delta::is_safe_segment("COM10"));

        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("db");
        let server = LoopbackServer::start(BTreeMap::new());
        assert!(find_local_zip("../../x", &[dir.path().to_path_buf()]).is_none());

        for bad_name in ["../../x", "/etc/passwd", "CON.sqlite", "a:ads"] {
            let bundle = BundleZip {
                filename: bad_name.to_string(),
                url: format!("{}/pack.zip", server.base_url),
                sha256: "00".repeat(32),
                bytes: 128,
            };
            let Err(err) = download_bundle(&bundle, &db_dir) else {
                panic!("expected error for unsafe filename {bad_name}");
            };
            assert!(
                err.to_string().contains("unsafe bundle filename"),
                "unexpected error for {bad_name}: {err:#}"
            );
        }
        assert!(
            server.requests().is_empty(),
            "malicious filenames must be rejected before any HTTP call"
        );
    }

    #[test]
    fn partial_install_with_force_false_falls_back_to_bundle_and_normalizes_locale() {
        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("db");
        let audio_rev = "audio_v1";
        let struct_sha = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

        // Only 2 of 4 channels exist locally under canonical zh-Hans.
        for ch in ["music", "radio"] {
            create_channel_sqlite(
                &db_dir.join(format!("languages/zh-Hans/{ch}.sqlite")),
                &TestChannelSpec {
                    locale: "zh-Hans",
                    resource_id: ch,
                    audio_rev,
                    structure_sha: struct_sha,
                    resource_rev: 2,
                    subtitle_rev: "1.4.2",
                },
                &[("c1", 1, "Hi", "你好")],
            );
        }

        let zip_bytes = make_stored_zip_entries(&[
            ("zh-Hans/music.sqlite", b"music-full"),
            ("zh-Hans/radio.sqlite", b"radio-full"),
            ("zh-Hans/npc.sqlite", b"npc-full"),
            ("zh-Hans/story.sqlite", b"story-full"),
        ]);
        let digest = sha256_hex(&zip_bytes);
        let mut routes = BTreeMap::new();
        routes.insert("/pack.zh-Hans.zip".to_string(), zip_bytes.clone());
        let server = LoopbackServer::start(routes);

        let bundle = BundleZip {
            filename: "pack.zh-Hans.zip".to_string(),
            url: format!("{}/pack.zh-Hans.zip", server.base_url),
            sha256: digest,
            bytes: zip_bytes.len() as u64,
        };
        let mk_entry = |ch: &str, with_bundle: bool| PackEntry {
            locale: "zh-Hans".to_string(),
            native_name: "简体中文".to_string(),
            resource_id: ch.to_string(),
            audio_revision: audio_rev.to_string(),
            subtitle_revision: "1.4.2".to_string(),
            tier: "approved".to_string(),
            coverage: Coverage::default(),
            bundle_zip: with_bundle.then(|| bundle.clone()),
            resource_revision: Some(2),
            structure_sha256: Some(struct_sha.to_string()),
            baseline: None,
            patches: Vec::new(),
        };

        let index = TranslationsIndex {
            schema_version: 1,
            release_tag: "v1.4.2".to_string(),
            update_format: Some(1),
            minimum_player_api: Some(1),
            locales: BTreeMap::from([("zh-Hans".to_string(), "简体中文".to_string())]),
            locale_fallbacks: BTreeMap::new(),
            packs: vec![
                mk_entry("music", true),
                mk_entry("radio", false),
                mk_entry("npc", false),
                mk_entry("story", false),
            ],
        };

        // Pass lowercase "zh-hans" with force = false; must normalize to "zh-Hans" and
        // NOT get swallowed as "already-installed".
        let summaries =
            fetch_language_packs_with_index(&db_dir, &["zh-hans".to_string()], &[], false, &index)
                .unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].locale, "zh-Hans");
        assert_eq!(summaries[0].source, "downloaded");
        assert_eq!(summaries[0].files.len(), 4);
        assert_eq!(server.requests(), vec!["/pack.zh-Hans.zip".to_string()]);
        for ch in ["music", "radio", "npc", "story"] {
            assert!(
                db_dir
                    .join(format!("languages/zh-Hans/{ch}.sqlite"))
                    .is_file(),
                "missing restored channel {ch}"
            );
        }
    }

    #[test]
    fn duplicate_cue_id_in_single_patch_falls_back_to_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("db");
        let audio_rev = "audio_music_v1";
        let struct_sha = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

        let music_path = db_dir.join("languages/ru/music.sqlite");
        create_channel_sqlite(
            &music_path,
            &TestChannelSpec {
                locale: "ru",
                resource_id: "music",
                audio_rev,
                structure_sha: struct_sha,
                resource_rev: 1,
                subtitle_rev: "1.4.0",
            },
            &[("c1", 1, "One", "Old")],
        );

        let baseline_src = dir.path().join("baseline_dup_rev2.sqlite");
        create_channel_sqlite(
            &baseline_src,
            &TestChannelSpec {
                locale: "ru",
                resource_id: "music",
                audio_rev,
                structure_sha: struct_sha,
                resource_rev: 2,
                subtitle_rev: "1.4.2",
            },
            &[("c1", 1, "One", "BaselineAfterDupCue")],
        );
        let baseline_raw = fs::read(&baseline_src).unwrap();

        let dup_patch_json = serde_json::json!({
            "patch_format": 1,
            "locale": "ru",
            "resource_id": "music",
            "pack_tier": "approved",
            "audio_revision": audio_rev,
            "structure_sha256": struct_sha,
            "from_revision": 1,
            "to_revision": 2,
            "changes": [
                {"op": "set_translation", "cue_id": "c1", "source_rev": 1, "text": "First"},
                {"op": "set_translation", "cue_id": "c1", "source_rev": 1, "text": "Duplicate"}
            ]
        });

        let (mut patch_asset, patch_gz) = make_patch_asset(
            "http://127.0.0.1:0",
            "subtitles.music.ru.1-2.json.gz",
            &dup_patch_json,
            1,
            2,
            2,
        );
        let (mut base_asset, base_gz) = make_baseline_asset(
            "http://127.0.0.1:0",
            "subtitles.music.ru.2.sqlite.gz",
            &baseline_raw,
            2,
        );
        base_asset.bytes = patch_asset.bytes + 10_000;

        let mut routes = BTreeMap::new();
        routes.insert(format!("/{}", patch_asset.filename), patch_gz);
        routes.insert(format!("/{}", base_asset.filename), base_gz);
        let server = LoopbackServer::start(routes);
        patch_asset.url = format!("{}/{}", server.base_url, patch_asset.filename);
        base_asset.url = format!("{}/{}", server.base_url, base_asset.filename);

        let index = TranslationsIndex {
            schema_version: 1,
            release_tag: "v1.4.2".to_string(),
            update_format: Some(1),
            minimum_player_api: Some(1),
            locales: BTreeMap::from([("ru".to_string(), "Русский".to_string())]),
            locale_fallbacks: BTreeMap::new(),
            packs: vec![PackEntry {
                locale: "ru".to_string(),
                native_name: "Русский".to_string(),
                resource_id: "music".to_string(),
                audio_revision: audio_rev.to_string(),
                subtitle_revision: "1.4.2".to_string(),
                tier: "approved".to_string(),
                coverage: Coverage::default(),
                bundle_zip: None,
                resource_revision: Some(2),
                structure_sha256: Some(struct_sha.to_string()),
                baseline: Some(base_asset),
                patches: vec![patch_asset],
            }],
        };

        let summaries =
            fetch_language_packs_with_index(&db_dir, &["ru".to_string()], &[], true, &index)
                .unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].source, "delta-baseline");
        assert_eq!(read_cue_text(&music_path, "c1"), "BaselineAfterDupCue");
        assert_eq!(
            server.requests(),
            vec![
                "/subtitles.music.ru.1-2.json.gz".to_string(),
                "/subtitles.music.ru.2.sqlite.gz".to_string(),
            ]
        );
    }
}
