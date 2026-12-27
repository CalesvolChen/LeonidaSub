use super::{
    is_safe_filename, is_windows_reserved_device_name, BaselineAsset, BundleZip,
    InstalledPackSummary, PackEntry, PatchAsset, TranslationsIndex,
};
use crate::{http_agent_builder_for_url, parse_retry_after, request_error, TempFileGuard};
use anyhow::{bail, ensure, Context, Result};
use flate2::read::GzDecoder;
use rusqlite::{params, Connection, OpenFlags, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap, HashMap, HashSet},
    fs::{self, File},
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

pub(super) const SUPPORTED_PLAYER_API: u32 = 1;
const MAX_DOWNLOAD_ATTEMPTS: usize = 3;
const MAX_PATCH_COMP_BYTES: u64 = 128 * 1024 * 1024;
const MAX_PATCH_UNCOMP_BYTES: u64 = 128 * 1024 * 1024;
const MAX_BASELINE_COMP_BYTES: u64 = 256 * 1024 * 1024;
const MAX_BASELINE_UNCOMP_BYTES: u64 = 768 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub(super) struct LocalChannelMeta {
    pub subtitle_db_format: Option<String>,
    pub language: Option<String>,
    pub resource_id: Option<String>,
    pub audio_revision: Option<String>,
    pub structure_sha256: Option<String>,
    pub resource_revision: Option<u64>,
    #[allow(dead_code)]
    pub subtitle_revision: Option<String>,
    pub pack_tier: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SubtitlePatch {
    patch_format: u32,
    locale: String,
    resource_id: String,
    #[serde(default)]
    pack_tier: String,
    audio_revision: String,
    structure_sha256: String,
    from_revision: u64,
    to_revision: u64,
    changes: Vec<PatchChange>,
}

#[derive(Debug, Deserialize)]
struct PatchChange {
    op: String,
    cue_id: String,
    source_rev: i64,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Serialize)]
struct PackManifest {
    schema_version: u32,
    locale: String,
    native_name: String,
    pack_tier: String,
    subtitle_revision: String,
}

enum ChannelPlan<'a> {
    Skip {
        local_newer: bool,
    },
    PatchChain {
        entry: &'a PackEntry,
        local_rev: u64,
        remote_rev: u64,
        chain: Vec<&'a PatchAsset>,
        bytes: u64,
    },
    Baseline {
        entry: &'a PackEntry,
        baseline: &'a BaselineAsset,
    },
    NeedsBundle,
}

pub(super) fn is_safe_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && !is_windows_reserved_device_name(segment)
}

pub(super) fn build_http_agent(url: &str) -> ureq::Agent {
    let https_only = {
        #[cfg(test)]
        {
            !url.starts_with("http://127.0.0.1:") && !url.starts_with("http://[::1]:")
        }
        #[cfg(not(test))]
        {
            true
        }
    };
    http_agent_builder_for_url(url)
        .https_only(https_only)
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .build()
}

pub(super) fn probe_local_channel(path: &Path) -> Option<LocalChannelMeta> {
    if !path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let map = read_meta_map(&conn).ok()?;
    Some(meta_from_map(&map))
}

fn read_meta_columns(conn: &Connection) -> Result<(&'static str, &'static str)> {
    let mut stmt = conn.prepare("PRAGMA table_info(meta)")?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<_, _>>()?;
    let has = |name: &str| cols.iter().any(|c| c.eq_ignore_ascii_case(name));
    if has("key") && has("value") {
        return Ok(("key", "value"));
    }
    if has("k") && has("v") {
        return Ok(("k", "v"));
    }
    bail!("meta table missing (key, value) or (k, v) columns")
}

fn read_meta_map(conn: &Connection) -> Result<BTreeMap<String, String>> {
    let (kcol, vcol) = read_meta_columns(conn)?;
    let sql = format!("SELECT {kcol}, {vcol} FROM meta");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut out = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let val = match row.get_ref(1)? {
            rusqlite::types::ValueRef::Text(b) => std::str::from_utf8(b)?.to_owned(),
            rusqlite::types::ValueRef::Integer(i) => i.to_string(),
            rusqlite::types::ValueRef::Null => String::new(),
            _ => continue,
        };
        out.insert(key, val);
    }
    Ok(out)
}

fn meta_from_map(map: &BTreeMap<String, String>) -> LocalChannelMeta {
    let get = |k: &str| {
        map.get(k)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    LocalChannelMeta {
        subtitle_db_format: get("subtitle_db_format"),
        language: get("language"),
        resource_id: get("resource_id"),
        audio_revision: get("audio_revision"),
        structure_sha256: get("structure_sha256"),
        resource_revision: get("resource_revision").and_then(|v| v.parse::<u64>().ok()),
        subtitle_revision: get("subtitle_revision"),
        pack_tier: get("pack_tier"),
    }
}

pub(super) fn find_cheapest_patch_chain<'a>(
    patches: &'a [PatchAsset],
    local_rev: u64,
    target_rev: u64,
) -> Option<(Vec<&'a PatchAsset>, u64)> {
    if local_rev >= target_rev {
        return None;
    }

    let mut adj: HashMap<u64, Vec<&'a PatchAsset>> = HashMap::new();
    for patch in patches {
        if patch.from_revision >= local_rev
            && patch.to_revision <= target_rev
            && patch.from_revision < patch.to_revision
        {
            adj.entry(patch.from_revision).or_default().push(patch);
        }
    }

    let mut best: HashMap<u64, (u64, usize)> = HashMap::new();
    let mut prev: HashMap<u64, (u64, &'a PatchAsset)> = HashMap::new();
    let mut heap: BinaryHeap<Reverse<(u64, usize, u64)>> = BinaryHeap::new();

    best.insert(local_rev, (0, 0));
    heap.push(Reverse((0, 0, local_rev)));

    while let Some(Reverse((cost, hops, rev))) = heap.pop() {
        if best.get(&rev).copied() != Some((cost, hops)) {
            continue;
        }
        if rev == target_rev {
            break;
        }
        let Some(edges) = adj.get(&rev) else {
            continue;
        };
        for &edge in edges {
            let Some(next_cost) = cost.checked_add(edge.bytes) else {
                continue;
            };
            let next_hops = hops + 1;
            let next_rev = edge.to_revision;
            let better = best
                .get(&next_rev)
                .is_none_or(|&(c, h)| (next_cost, next_hops) < (c, h));
            if better {
                best.insert(next_rev, (next_cost, next_hops));
                prev.insert(next_rev, (rev, edge));
                heap.push(Reverse((next_cost, next_hops, next_rev)));
            }
        }
    }

    let (total_bytes, _) = best.get(&target_rev).copied()?;
    let mut chain = Vec::new();
    let mut cur = target_rev;
    while cur != local_rev {
        let &(parent, edge) = prev.get(&cur)?;
        chain.push(edge);
        cur = parent;
    }
    chain.reverse();
    Some((chain, total_bytes))
}

fn select_channel_entries<'a>(entries: &[&'a PackEntry]) -> Vec<&'a PackEntry> {
    let mut by_resource: BTreeMap<&'a str, &'a PackEntry> = BTreeMap::new();
    for &entry in entries {
        if !is_safe_segment(&entry.resource_id) {
            continue;
        }
        match by_resource.get(entry.resource_id.as_str()) {
            None => {
                by_resource.insert(entry.resource_id.as_str(), entry);
            }
            Some(&existing) => {
                if !existing.tier.eq_ignore_ascii_case("approved")
                    && entry.tier.eq_ignore_ascii_case("approved")
                {
                    by_resource.insert(entry.resource_id.as_str(), entry);
                }
            }
        }
    }
    by_resource.into_values().collect()
}

fn structure_matches(local: &LocalChannelMeta, entry: &PackEntry) -> bool {
    let Some(local_struct) = local.structure_sha256.as_deref() else {
        return false;
    };
    let Some(remote_struct) = entry.structure_sha256.as_deref() else {
        return false;
    };
    let audio_ok = entry.audio_revision.is_empty()
        || local.audio_revision.as_deref() == Some(entry.audio_revision.as_str());
    let resource_ok = local
        .resource_id
        .as_deref()
        .is_none_or(|id| id == entry.resource_id);
    let tier_ok =
        entry.tier.is_empty() || local.pack_tier.as_deref().is_none_or(|t| t == entry.tier);
    audio_ok && resource_ok && tier_ok && local_struct.eq_ignore_ascii_case(remote_struct)
}

fn plan_channel<'a>(
    entry: &'a PackEntry,
    local: Option<&LocalChannelMeta>,
    force: bool,
) -> ChannelPlan<'a> {
    if let (Some(meta), Some(remote_rev)) = (local, entry.resource_revision) {
        if structure_matches(meta, entry) {
            if let Some(local_rev) = meta.resource_revision {
                let has_format_v1 = meta.subtitle_db_format.as_deref() == Some("1");
                if local_rev >= remote_rev && (has_format_v1 || !force) {
                    return ChannelPlan::Skip {
                        local_newer: local_rev > remote_rev,
                    };
                }
                if has_format_v1 && local_rev < remote_rev {
                    if let Some((chain, bytes)) =
                        find_cheapest_patch_chain(&entry.patches, local_rev, remote_rev)
                    {
                        if entry.baseline.as_ref().is_none_or(|b| bytes < b.bytes) {
                            return ChannelPlan::PatchChain {
                                entry,
                                local_rev,
                                remote_rev,
                                chain,
                                bytes,
                            };
                        }
                    }
                }
            }
        }
    }

    match entry.baseline.as_ref() {
        Some(baseline) => ChannelPlan::Baseline { entry, baseline },
        None => ChannelPlan::NeedsBundle,
    }
}

pub(super) enum LocaleDeltaOutcome {
    Done(InstalledPackSummary),
    FallbackToBundle,
    ProtocolUnsupported,
}

pub(super) fn try_update_locale_delta(
    dst_db_dir: &Path,
    locale: &str,
    raw_entries: &[&PackEntry],
    bundle_zip: Option<&BundleZip>,
    force: bool,
    index: &TranslationsIndex,
) -> Result<LocaleDeltaOutcome> {
    if index.update_format != Some(1)
        || index.minimum_player_api.unwrap_or(1) > SUPPORTED_PLAYER_API
    {
        return Ok(LocaleDeltaOutcome::ProtocolUnsupported);
    }
    ensure!(is_safe_segment(locale), "invalid locale name: {locale}");

    let entries = select_channel_entries(raw_entries);
    if entries.is_empty() {
        return Ok(LocaleDeltaOutcome::ProtocolUnsupported);
    }

    let languages_dir = dst_db_dir.join("languages");
    let target_locale_dir = languages_dir.join(locale);

    let mut any_local_exists = false;
    let mut any_local_newer = false;
    let mut plans = Vec::with_capacity(entries.len());

    for &entry in &entries {
        let target_path = target_locale_dir.join(format!("{}.sqlite", entry.resource_id));
        if target_path.is_file() {
            any_local_exists = true;
        }
        let local = probe_local_channel(&target_path);
        let plan = plan_channel(entry, local.as_ref(), force);
        if let ChannelPlan::Skip { local_newer: true } = plan {
            any_local_newer = true;
        }
        plans.push(plan);
    }

    let mut planned_bytes: u64 = 0;
    let mut needs_update = false;
    let mut needs_bundle = false;
    for plan in &plans {
        match plan {
            ChannelPlan::Skip { .. } => {}
            ChannelPlan::PatchChain { bytes, .. } => {
                needs_update = true;
                planned_bytes = planned_bytes.saturating_add(*bytes);
            }
            ChannelPlan::Baseline { baseline, .. } => {
                needs_update = true;
                planned_bytes = planned_bytes.saturating_add(baseline.bytes);
            }
            ChannelPlan::NeedsBundle => {
                needs_update = true;
                needs_bundle = true;
            }
        }
    }

    if !needs_update {
        return Ok(LocaleDeltaOutcome::Done(InstalledPackSummary {
            locale: locale.to_string(),
            source: "up-to-date".to_string(),
            files: Vec::new(),
        }));
    }

    if let Some(bundle) = bundle_zip {
        if needs_bundle || !any_local_exists || (!any_local_newer && planned_bytes >= bundle.bytes)
        {
            return Ok(LocaleDeltaOutcome::FallbackToBundle);
        }
    } else if needs_bundle {
        if locale.eq_ignore_ascii_case("zh-Hans") {
            return Ok(LocaleDeltaOutcome::FallbackToBundle);
        }
        bail!(
            "language pack '{locale}' is missing baseline and bundle_zip descriptors ({})",
            index.release_tag
        );
    }

    fs::create_dir_all(&target_locale_dir)?;
    let mut staged: Vec<(TempFileGuard, PathBuf, String)> = Vec::new();
    let mut used_patch = false;
    let mut used_baseline = false;

    for plan in plans {
        match plan {
            ChannelPlan::Skip { .. } | ChannelPlan::NeedsBundle => {}
            ChannelPlan::PatchChain {
                entry,
                local_rev,
                remote_rev,
                chain,
                ..
            } => {
                let target_path = target_locale_dir.join(format!("{}.sqlite", entry.resource_id));
                let display = format!("{locale}/{}.sqlite", entry.resource_id);
                match stage_patched_channel(&target_path, entry, local_rev, remote_rev, &chain) {
                    Ok(guard) => {
                        used_patch = true;
                        staged.push((guard, target_path, display));
                    }
                    Err(patch_err) => {
                        let Some(baseline) = entry.baseline.as_ref() else {
                            return Err(patch_err).with_context(|| {
                                format!(
                                    "incremental patch failed for {locale}/{} with no baseline fallback",
                                    entry.resource_id
                                )
                            });
                        };
                        let guard = stage_baseline_channel(&target_path, entry, baseline)
                            .with_context(|| {
                                format!(
                                    "baseline fallback failed for {locale}/{} after patch error: {patch_err:#}",
                                    entry.resource_id
                                )
                            })?;
                        used_baseline = true;
                        staged.push((guard, target_path, display));
                    }
                }
            }
            ChannelPlan::Baseline { entry, baseline } => {
                let target_path = target_locale_dir.join(format!("{}.sqlite", entry.resource_id));
                let display = format!("{locale}/{}.sqlite", entry.resource_id);
                let guard = stage_baseline_channel(&target_path, entry, baseline)?;
                used_baseline = true;
                staged.push((guard, target_path, display));
            }
        }
    }

    let manifest_dst = target_locale_dir.join("pack.json");
    let manifest_guard = stage_pack_manifest(&manifest_dst, locale, entries[0], index)?;
    staged.push((manifest_guard, manifest_dst, format!("{locale}/pack.json")));

    let files = atomic_replace_files(staged)?;
    let source = match (used_patch, used_baseline) {
        (true, false) => "delta-patch",
        (false, true) => "delta-baseline",
        (true, true) => "delta-mixed",
        (false, false) => "up-to-date",
    };

    Ok(LocaleDeltaOutcome::Done(InstalledPackSummary {
        locale: locale.to_string(),
        source: source.to_string(),
        files,
    }))
}

fn download_verified_to_temp(
    url: &str,
    filename: &str,
    expected_sha256: &str,
    max_bytes: u64,
    dir: &Path,
) -> Result<TempFileGuard> {
    ensure!(
        is_safe_filename(filename),
        "unsafe asset filename: {filename}"
    );
    let dst = dir.join(filename);
    let (guard, mut file) = TempFileGuard::create(&dst)?;
    let agent = build_http_agent(url);
    let mut last_err = None;
    let mut resp_opt = None;

    for attempt in 0..MAX_DOWNLOAD_ATTEMPTS {
        match agent
            .get(url)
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
                return Err(request_error(err)).with_context(|| format!("downloading {filename}"));
            }
        }
    }

    let resp = resp_opt
        .ok_or_else(|| last_err.unwrap_or_else(|| anyhow::anyhow!("download failed")))
        .with_context(|| format!("downloading {filename}"))?;

    let mut reader = resp.into_reader().take(max_bytes + 1);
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
            total <= max_bytes,
            "downloaded asset {filename} exceeds maximum allowed size ({max_bytes} bytes)"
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
        digest.eq_ignore_ascii_case(expected_sha256),
        "SHA-256 mismatch for {filename}: expected {expected_sha256}, got {digest}"
    );
    Ok(guard)
}

fn gunzip_bounded<W: Write>(
    gz_path: &Path,
    expected_uncompressed: u64,
    hard_limit: u64,
    out: &mut W,
) -> Result<u64> {
    ensure!(
        expected_uncompressed <= hard_limit,
        "declared uncompressed size ({expected_uncompressed}) exceeds limit ({hard_limit})"
    );
    let cap = if expected_uncompressed > 0 {
        expected_uncompressed
    } else {
        hard_limit
    };
    let file = File::open(gz_path)?;
    let mut decoder = GzDecoder::new(BufReader::new(file));
    let mut buf = [0u8; 64 * 1024];
    let mut written: u64 = 0;

    loop {
        let n = decoder.read(&mut buf)?;
        if n == 0 {
            break;
        }
        written = written
            .checked_add(n as u64)
            .context("decompressed size overflow")?;
        ensure!(
            written <= cap,
            "decompressed stream exceeds allowed size ({cap} bytes)"
        );
        out.write_all(&buf[..n])?;
    }
    out.flush()?;
    if expected_uncompressed > 0 {
        ensure!(
            written == expected_uncompressed,
            "decompressed size mismatch: expected {expected_uncompressed}, got {written}"
        );
    }
    Ok(written)
}

fn fetch_and_validate_patch(
    asset: &PatchAsset,
    entry: &PackEntry,
    expected_structure_sha256: &str,
    work_dir: &Path,
) -> Result<SubtitlePatch> {
    let gz_guard = download_verified_to_temp(
        &asset.url,
        &asset.filename,
        &asset.sha256,
        MAX_PATCH_COMP_BYTES,
        work_dir,
    )?;
    let mut json_bytes = Vec::new();
    gunzip_bounded(
        &gz_guard.0,
        asset.uncompressed_bytes,
        MAX_PATCH_UNCOMP_BYTES,
        &mut json_bytes,
    )
    .with_context(|| format!("decompressing {}", asset.filename))?;

    let patch: SubtitlePatch = serde_json::from_slice(&json_bytes)
        .with_context(|| format!("parsing patch JSON {}", asset.filename))?;
    ensure!(
        patch.patch_format == 1,
        "unsupported patch_format {} in {}",
        patch.patch_format,
        asset.filename
    );
    ensure!(
        patch.locale.eq_ignore_ascii_case(&entry.locale),
        "patch locale mismatch in {}: expected {}, got {}",
        asset.filename,
        entry.locale,
        patch.locale
    );
    ensure!(
        patch.resource_id == entry.resource_id,
        "patch resource_id mismatch in {}: expected {}, got {}",
        asset.filename,
        entry.resource_id,
        patch.resource_id
    );
    if !entry.tier.is_empty() {
        ensure!(
            patch.pack_tier == entry.tier,
            "patch pack_tier mismatch in {}: expected {}, got {}",
            asset.filename,
            entry.tier,
            patch.pack_tier
        );
    }
    if !entry.audio_revision.is_empty() {
        ensure!(
            patch.audio_revision == entry.audio_revision,
            "patch audio_revision mismatch in {}",
            asset.filename
        );
    }
    ensure!(
        patch
            .structure_sha256
            .eq_ignore_ascii_case(expected_structure_sha256),
        "patch structure_sha256 mismatch in {}",
        asset.filename
    );
    ensure!(
        patch.from_revision == asset.from_revision && patch.to_revision == asset.to_revision,
        "patch revision range mismatch in {}: index {}->{}, payload {}->{}",
        asset.filename,
        asset.from_revision,
        asset.to_revision,
        patch.from_revision,
        patch.to_revision
    );
    Ok(patch)
}

fn detect_subtitle_translation_col(conn: &Connection) -> Result<&'static str> {
    let mut stmt = conn.prepare("PRAGMA table_info(subtitle_cue)")?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<_, _>>()?;
    let has = |name: &str| cols.iter().any(|c| c.eq_ignore_ascii_case(name));
    ensure!(
        has("cue_id") && has("source_rev"),
        "subtitle_cue missing cue_id or source_rev columns required for incremental patching"
    );
    if has("zh") {
        return Ok("zh");
    }
    if has("target") {
        return Ok("target");
    }
    bail!("subtitle_cue missing translation column (zh or target)")
}

fn upsert_meta(tx: &Transaction<'_>, kcol: &str, vcol: &str, key: &str, val: &str) -> Result<()> {
    let updated = tx.execute(
        &format!("UPDATE meta SET {vcol} = ?1 WHERE {kcol} = ?2"),
        params![val, key],
    )?;
    if updated == 0 {
        tx.execute(
            &format!("INSERT INTO meta ({kcol}, {vcol}) VALUES (?1, ?2)"),
            params![key, val],
        )?;
    }
    Ok(())
}

fn verify_sqlite_quick_check(conn: &Connection) -> Result<()> {
    let check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    ensure!(
        check.eq_ignore_ascii_case("ok"),
        "PRAGMA quick_check failed: {check}"
    );
    Ok(())
}

fn stage_patched_channel(
    target_path: &Path,
    entry: &PackEntry,
    local_rev: u64,
    remote_rev: u64,
    chain: &[&PatchAsset],
) -> Result<TempFileGuard> {
    let expected_struct = entry
        .structure_sha256
        .as_deref()
        .context("missing structure_sha256 on pack entry")?;
    let work_dir = target_path
        .parent()
        .context("missing parent dir for channel sqlite")?;

    let mut patches = Vec::with_capacity(chain.len());
    let mut cursor_rev = local_rev;
    for &asset in chain {
        let patch = fetch_and_validate_patch(asset, entry, expected_struct, work_dir)?;
        ensure!(
            patch.from_revision == cursor_rev,
            "patch chain discontinuity: expected from_revision {}, got {}",
            cursor_rev,
            patch.from_revision
        );
        cursor_rev = patch.to_revision;
        patches.push(patch);
    }
    ensure!(
        cursor_rev == remote_rev,
        "patch chain ended at revision {cursor_rev}, expected {remote_rev}"
    );

    let (stage_guard, mut stage_file) = TempFileGuard::create(target_path)?;
    std::io::copy(&mut File::open(target_path)?, &mut stage_file)
        .with_context(|| format!("staging copy of {}", target_path.display()))?;
    stage_file.flush()?;
    drop(stage_file);

    let mut conn = Connection::open(&stage_guard.0)?;
    let tcol = detect_subtitle_translation_col(&conn)?;
    let (kcol, vcol) = read_meta_columns(&conn)?;

    let tx = conn.transaction()?;
    {
        let set_sql =
            format!("UPDATE subtitle_cue SET {tcol} = ?1 WHERE cue_id = ?2 AND source_rev = ?3");
        let clear_sql =
            format!("UPDATE subtitle_cue SET {tcol} = '' WHERE cue_id = ?1 AND source_rev = ?2");
        let mut set_stmt = tx.prepare(&set_sql)?;
        let mut clear_stmt = tx.prepare(&clear_sql)?;

        for patch in &patches {
            let mut seen_cues: HashSet<&str> = HashSet::with_capacity(patch.changes.len());
            for change in &patch.changes {
                ensure!(
                    !change.cue_id.trim().is_empty(),
                    "patch contains empty cue_id"
                );
                ensure!(
                    seen_cues.insert(change.cue_id.as_str()),
                    "patch contains duplicate cue_id: {}",
                    change.cue_id
                );
                let updated = match change.op.as_str() {
                    "set_translation" => {
                        let text = change
                            .text
                            .as_deref()
                            .context("set_translation change missing text field")?;
                        set_stmt.execute(params![text, change.cue_id, change.source_rev])?
                    }
                    "clear_translation" => {
                        clear_stmt.execute(params![change.cue_id, change.source_rev])?
                    }
                    other => bail!("unsupported patch operation: {other}"),
                };
                ensure!(
                    updated == 1,
                    "patch op '{}' for cue_id={} source_rev={} affected {} rows (expected 1)",
                    change.op,
                    change.cue_id,
                    change.source_rev,
                    updated
                );
            }
        }
    }

    upsert_meta(
        &tx,
        kcol,
        vcol,
        "resource_revision",
        &remote_rev.to_string(),
    )?;
    if !entry.subtitle_revision.is_empty() {
        upsert_meta(
            &tx,
            kcol,
            vcol,
            "subtitle_revision",
            &entry.subtitle_revision,
        )?;
    }
    if !entry.tier.is_empty() {
        upsert_meta(&tx, kcol, vcol, "pack_tier", &entry.tier)?;
    }
    tx.commit()?;
    verify_sqlite_quick_check(&conn)?;
    drop(conn);

    Ok(stage_guard)
}

fn stage_baseline_channel(
    target_path: &Path,
    entry: &PackEntry,
    baseline: &BaselineAsset,
) -> Result<TempFileGuard> {
    let work_dir = target_path
        .parent()
        .context("missing parent dir for baseline sqlite")?;
    let gz_guard = download_verified_to_temp(
        &baseline.url,
        &baseline.filename,
        &baseline.sha256,
        MAX_BASELINE_COMP_BYTES,
        work_dir,
    )?;

    let (stage_guard, mut stage_file) = TempFileGuard::create(target_path)?;
    gunzip_bounded(
        &gz_guard.0,
        baseline.uncompressed_bytes,
        MAX_BASELINE_UNCOMP_BYTES,
        &mut stage_file,
    )
    .with_context(|| format!("decompressing baseline {}", baseline.filename))?;
    drop(stage_file);
    drop(gz_guard);

    let conn = Connection::open_with_flags(&stage_guard.0, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    verify_sqlite_quick_check(&conn)?;
    detect_subtitle_translation_col(&conn)?;
    let map = read_meta_map(&conn)?;
    let meta = meta_from_map(&map);

    ensure!(
        meta.language
            .as_deref()
            .is_some_and(|lang| lang.eq_ignore_ascii_case(&entry.locale)),
        "baseline language mismatch in {}: expected {}, got {:?}",
        baseline.filename,
        entry.locale,
        meta.language
    );
    ensure!(
        meta.resource_id.as_deref() == Some(entry.resource_id.as_str()),
        "baseline resource_id mismatch in {}",
        baseline.filename
    );
    if !entry.tier.is_empty() {
        ensure!(
            meta.pack_tier.as_deref() == Some(entry.tier.as_str()),
            "baseline pack_tier mismatch in {}: expected {}, got {:?}",
            baseline.filename,
            entry.tier,
            meta.pack_tier
        );
    }
    if !entry.audio_revision.is_empty() {
        ensure!(
            meta.audio_revision.as_deref() == Some(entry.audio_revision.as_str()),
            "baseline audio_revision mismatch in {}",
            baseline.filename
        );
    }
    if let Some(expected_struct) = entry.structure_sha256.as_deref() {
        ensure!(
            meta.structure_sha256
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(expected_struct)),
            "baseline structure_sha256 mismatch in {}",
            baseline.filename
        );
    }
    ensure!(
        meta.resource_revision == Some(baseline.to_revision),
        "baseline resource_revision mismatch in {}: expected {}, got {:?}",
        baseline.filename,
        baseline.to_revision,
        meta.resource_revision
    );
    if let Some(expected_rev) = entry.resource_revision {
        ensure!(
            meta.resource_revision == Some(expected_rev),
            "baseline resource_revision {} does not match pack entry revision {}",
            baseline.to_revision,
            expected_rev
        );
    }
    drop(conn);

    Ok(stage_guard)
}

fn stage_pack_manifest(
    manifest_dst: &Path,
    locale: &str,
    sample_entry: &PackEntry,
    index: &TranslationsIndex,
) -> Result<TempFileGuard> {
    let native_name = if !sample_entry.native_name.is_empty() {
        sample_entry.native_name.clone()
    } else {
        index
            .locales
            .get(locale)
            .or_else(|| {
                index
                    .locales
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(locale))
                    .map(|(_, v)| v)
            })
            .cloned()
            .unwrap_or_else(|| locale.to_string())
    };
    let pack_tier = if !sample_entry.tier.is_empty() {
        sample_entry.tier.clone()
    } else {
        "approved".to_string()
    };
    let subtitle_revision = if !sample_entry.subtitle_revision.is_empty() {
        sample_entry.subtitle_revision.clone()
    } else {
        index.release_tag.trim_start_matches('v').to_string()
    };
    let manifest = PackManifest {
        schema_version: 1,
        locale: sample_entry.locale.clone(),
        native_name,
        pack_tier,
        subtitle_revision,
    };
    let (guard, mut file) = TempFileGuard::create(manifest_dst)?;
    let bytes = serde_json::to_vec_pretty(&manifest)?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.flush()?;
    drop(file);
    Ok(guard)
}

fn atomic_replace_files(staged: Vec<(TempFileGuard, PathBuf, String)>) -> Result<Vec<String>> {
    let tx_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut committed: Vec<(PathBuf, Option<PathBuf>)> = Vec::with_capacity(staged.len());
    let mut installed = Vec::with_capacity(staged.len());

    let commit_result: Result<()> = (|| {
        for (stage_guard, final_dst, display) in &staged {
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
            fs::rename(&stage_guard.0, final_dst)
                .with_context(|| format!("installing {}", final_dst.display()))?;
            installed.push(display.clone());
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
    Ok(installed)
}
