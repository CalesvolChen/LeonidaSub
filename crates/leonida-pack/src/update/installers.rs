use super::transaction::{replace_staged_inner, transaction_id, UPDATER};
use super::{is_pengvin_target, plugin_dest_for_mods, read_receipt};
use crate::discovery;
use crate::fetch::{
    locate_central_directory, parse_central_directory, write_decoded_entry, ZipCdEntry,
};
use crate::program::{self, parse_semver, Snapshot, RECEIPT};
use crate::TempFileGuard;
use anyhow::{bail, Context, Result};
use flate2::read::GzDecoder;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

const WINDOWS_PROGRAM_FILES: &[&str] = &[
    "LeonidaSub.asi",
    UPDATER,
    "install-subtitles.bat",
    "update-leonidasub.bat",
    "uninstall-leonidasub.bat",
    "LeonidaSub.example.toml",
    "LeonidaSub.toml",
];

#[derive(Debug)]
pub(super) enum InstallOutcome {
    Updated { restart_required: bool },
    Skipped { detail: String },
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn install_archive(mods_dir: &Path, zip_bytes: &[u8], version: &str) -> Result<()> {
    match install_windows_archive(mods_dir, zip_bytes, version, false, false)? {
        InstallOutcome::Updated { .. } => Ok(()),
        InstallOutcome::Skipped { detail } => bail!("{detail}"),
    }
}

pub(super) fn install_windows_archive(
    mods_dir: &Path,
    zip_bytes: &[u8],
    version: &str,
    auto_mode: bool,
    quiet: bool,
) -> Result<InstallOutcome> {
    fs::create_dir_all(mods_dir)?;
    let _lock = program::lock(mods_dir)?;
    install_windows_archive_locked(mods_dir, zip_bytes, version, auto_mode, quiet)
}

pub(super) fn install_windows_archive_locked(
    mods_dir: &Path,
    zip_bytes: &[u8],
    version: &str,
    auto_mode: bool,
    quiet: bool,
) -> Result<InstallOutcome> {
    let (cd_off, cd_size) = locate_central_directory(zip_bytes)?;
    let cd_start = usize::try_from(cd_off).context("ZIP central directory offset overflow")?;
    let cd_len = usize::try_from(cd_size).context("ZIP central directory size overflow")?;
    let cd_end = cd_start
        .checked_add(cd_len)
        .context("ZIP central directory end overflow")?;
    let cd_slice = zip_bytes
        .get(cd_start..cd_end)
        .context("ZIP central directory out of bounds")?;
    let entries = parse_central_directory(cd_slice)?;
    let before = Snapshot::read(mods_dir)?;
    let mut next = before.recorded.clone();
    if let Some(installed) = &before.version {
        if parse_semver(installed).context("Invalid version in LeonidaSub.install.json")?
            > parse_semver(version).context("Invalid update version")?
        {
            bail!("Installed version {installed} is newer than {version}. Download the latest installer.");
        }
    }

    let id = transaction_id()?;
    let mut staged = Vec::new();
    for &name in WINDOWS_PROGRAM_FILES {
        let mut matches = entries.iter().filter(|entry| entry.name == name);
        let entry = matches.next().with_context(|| format!("missing {name}"))?;
        if matches.next().is_some() {
            bail!("duplicate entry for {name}");
        }
        let dst = if name == "LeonidaSub.asi" {
            plugin_dest_for_mods(mods_dir)
        } else {
            mods_dir.join(name)
        };
        if program::exists(&dst, false)? && name == "LeonidaSub.toml" {
            if !quiet {
                println!("  [keep]   {name} (user config preserved)");
            }
            continue;
        }
        let stage_dir = dst.parent().unwrap_or(mods_dir);
        let stage_name = dst.file_name().and_then(|n| n.to_str()).unwrap_or(name);
        let part = stage_dir.join(format!("{stage_name}.part_{id}"));
        let file = File::create_new(&part)?;
        let guard = TempFileGuard(part);
        extract_entry(zip_bytes, entry, file).with_context(|| format!("extracting {name}"))?;
        if name != "LeonidaSub.toml" {
            let hash = program::digest(&guard.0)?;
            if before.changed(name, Some(&hash)) {
                let detail = format!(
                    "Local changes in {name}. Move the file out of the mods folder or run Setup --repair --save-changes before updating."
                );
                if auto_mode {
                    return Ok(InstallOutcome::Skipped { detail });
                }
                bail!("{detail}");
            }
            next.insert(name.to_owned(), hash.clone());
            if before.files.get(name) == Some(&hash) {
                continue;
            }
        }
        staged.push((dst, guard));
    }
    let part = mods_dir.join(format!("{RECEIPT}.part_{id}"));
    let mut receipt = File::create_new(&part)?;
    let guard = TempFileGuard(part);
    std::io::Write::write_all(&mut receipt, &program::receipt(version, &next)?)?;
    drop(receipt);
    staged.push((mods_dir.join(RECEIPT), guard));
    before.recheck(mods_dir)?;
    let restart_required =
        replace_staged_inner(staged, &id, next.get(UPDATER).map(String::as_str), quiet)
            .context("Close the game and any other installers, then retry the update")?;
    Ok(InstallOutcome::Updated { restart_required })
}

fn set_executable_if_unix(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn is_regular_file(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                bail!("refusing symlink in release archive: {}", path.display());
            }
            Ok(meta.is_file())
        }
    }
}

fn merge_pengvin_mod_toml(src_text: &str, existing_path: &Path) -> String {
    let keep_enabled = fs::read_to_string(existing_path)
        .ok()
        .is_some_and(|existing| {
            existing.lines().any(|line| {
                line.trim()
                    .strip_prefix("enabled")
                    .and_then(|r| r.trim_start().strip_prefix('='))
                    .is_some_and(|v| v.trim() == "true")
            })
        });
    if !keep_enabled {
        return src_text.to_owned();
    }
    let mut out = String::with_capacity(src_text.len());
    for line in src_text.split_inclusive('\n') {
        if line
            .trim()
            .strip_prefix("enabled")
            .and_then(|r| r.trim_start().strip_prefix('='))
            .is_some()
        {
            out.push_str("enabled = true");
            if line.ends_with("\r\n") {
                out.push_str("\r\n");
            } else if line.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str(line);
        }
    }
    out
}

fn check_no_downgrade(mods_dir: &Path, version: &str) -> Result<()> {
    if let Some(receipt) = read_receipt(mods_dir)? {
        if parse_semver(&receipt.version).context("Invalid version in LeonidaSub.install.json")?
            > parse_semver(version).context("Invalid update version")?
        {
            bail!(
                "Installed version {} is newer than {version}. Download the latest installer.",
                receipt.version
            );
        }
    }
    Ok(())
}

fn stage_receipt(
    mods_dir: &Path,
    id: &str,
    version: &str,
    recorded: &program::Files,
    staged: &mut Vec<(PathBuf, TempFileGuard)>,
) -> Result<()> {
    if recorded.is_empty() {
        return Ok(());
    }
    let part = mods_dir.join(format!("{RECEIPT}.part_{id}"));
    let mut receipt = File::create_new(&part)?;
    let guard = TempFileGuard(part);
    std::io::Write::write_all(&mut receipt, &program::receipt(version, recorded)?)?;
    drop(receipt);
    staged.push((mods_dir.join(RECEIPT), guard));
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn install_macos_archive(
    mods_dir: &Path,
    zip_bytes: &[u8],
    version: &str,
    quiet: bool,
) -> Result<InstallOutcome> {
    fs::create_dir_all(mods_dir)?;
    let _lock = program::lock(mods_dir)?;
    install_macos_archive_locked(mods_dir, zip_bytes, version, quiet)
}

pub(super) fn install_macos_archive_locked(
    mods_dir: &Path,
    zip_bytes: &[u8],
    version: &str,
    quiet: bool,
) -> Result<InstallOutcome> {
    let (cd_off, cd_size) = locate_central_directory(zip_bytes)?;
    let cd_start = usize::try_from(cd_off).context("ZIP central directory offset overflow")?;
    let cd_len = usize::try_from(cd_size).context("ZIP central directory size overflow")?;
    let cd_end = cd_start
        .checked_add(cd_len)
        .context("ZIP central directory end overflow")?;
    let cd_slice = zip_bytes
        .get(cd_start..cd_end)
        .context("ZIP central directory out of bounds")?;
    let entries = parse_central_directory(cd_slice)?;
    let before = Snapshot::read(mods_dir)?;
    check_no_downgrade(mods_dir, version)?;

    let id = transaction_id()?;
    let mut staged = Vec::new();
    let mut recorded = program::Files::new();
    let mut plugin_staged = false;
    for entry in &entries {
        if entry.name.ends_with('/') || entry.name.ends_with('\\') || entry.name.contains('/') {
            continue;
        }
        let name = entry.name.as_str();
        if !matches!(
            name,
            "LeonidaSub.asi" | "leonidasub-pack" | "LeonidaSub.example.toml" | "LeonidaSub.toml"
        ) {
            continue;
        }
        let dst = if name == "LeonidaSub.asi" {
            plugin_staged = true;
            plugin_dest_for_mods(mods_dir)
        } else {
            mods_dir.join(name)
        };
        if program::exists(&dst, false)? && name == "LeonidaSub.toml" {
            if !quiet {
                println!("  [keep]   {name} (user config preserved)");
            }
            continue;
        }
        let stage_dir = dst.parent().unwrap_or(mods_dir);
        fs::create_dir_all(stage_dir)?;
        let stage_name = dst.file_name().and_then(|n| n.to_str()).unwrap_or(name);
        let part = stage_dir.join(format!("{stage_name}.part_{id}"));
        let file = File::create_new(&part)?;
        let guard = TempFileGuard(part);
        extract_entry(zip_bytes, entry, file).with_context(|| format!("extracting {name}"))?;
        if name == "leonidasub-pack" {
            set_executable_if_unix(&guard.0)?;
        }
        if name != "LeonidaSub.toml" {
            let hash = program::digest(&guard.0)?;
            if before.version.is_some() && before.changed(name, Some(&hash)) {
                bail!(
                    "Local changes in {name}. Move the file out of the mods folder or run Setup --repair --save-changes before updating."
                );
            }
            recorded.insert(name.to_owned(), hash);
        }
        staged.push((dst, guard));
    }
    if !plugin_staged {
        bail!("macOS release archive is missing LeonidaSub.asi");
    }
    stage_receipt(mods_dir, &id, version, &recorded, &mut staged)?;
    before.recheck(mods_dir)?;
    let restart_required = replace_staged_inner(staged, &id, None, quiet)?;
    Ok(InstallOutcome::Updated { restart_required })
}

fn parse_tar_octal(field: &[u8]) -> Result<u64> {
    if field.first().is_some_and(|&b| b & 0x80 != 0) {
        bail!("base-256 tar numeric encoding is not supported");
    }
    let trimmed = field
        .iter()
        .copied()
        .take_while(|&b| b != 0)
        .collect::<Vec<_>>();
    let s = std::str::from_utf8(&trimmed)
        .context("non-UTF-8 octal field in tar header")?
        .trim();
    if s.is_empty() {
        return Ok(0);
    }
    if !s.bytes().all(|b| matches!(b, b'0'..=b'7')) {
        bail!("invalid octal field in tar header: {s:?}");
    }
    u64::from_str_radix(s, 8).with_context(|| format!("invalid octal field in tar header: {s:?}"))
}

fn verify_tar_header_checksum(header: &[u8; 512]) -> Result<()> {
    let field = &header[148..156];
    let trimmed = field
        .iter()
        .copied()
        .take_while(|&b| b != 0)
        .collect::<Vec<_>>();
    let s = std::str::from_utf8(&trimmed)
        .context("non-UTF-8 checksum in tar header")?
        .trim();
    if s.is_empty() {
        bail!("missing tar header checksum");
    }
    let expected = parse_tar_octal(field)?;
    let mut unsigned_sum: u64 = 0;
    let mut signed_sum: i64 = 0;
    for (i, &b) in header.iter().enumerate() {
        let byte = if (148..156).contains(&i) { b' ' } else { b };
        unsigned_sum += u64::from(byte);
        signed_sum += i64::from(byte as i8);
    }
    let signed_matches = signed_sum >= 0 && expected == signed_sum as u64;
    if expected != unsigned_sum && !signed_matches {
        bail!("invalid tar header checksum");
    }
    Ok(())
}

fn parse_pax_extended_header(data: &[u8]) -> Result<Option<String>> {
    let mut pos = 0usize;
    let mut pax_path = None;
    while pos < data.len() {
        let rest = &data[pos..];
        let Some(sp) = rest.iter().position(|&b| b == b' ') else {
            bail!("malformed PAX extended header record");
        };
        let len_str =
            std::str::from_utf8(&rest[..sp]).context("non-UTF-8 length in PAX extended header")?;
        if len_str.is_empty() || !len_str.bytes().all(|b| b.is_ascii_digit()) {
            bail!("invalid length in PAX extended header: {len_str:?}");
        }
        let rec_len: usize = len_str
            .parse()
            .with_context(|| format!("invalid length in PAX extended header: {len_str:?}"))?;
        if rec_len <= sp + 2 {
            bail!("truncated PAX extended header record");
        }
        let end = pos
            .checked_add(rec_len)
            .context("PAX extended header length overflow")?;
        if end > data.len() {
            bail!("truncated PAX extended header payload");
        }
        let record = &data[pos..end];
        if record.last() != Some(&b'\n') {
            bail!("PAX extended header record missing trailing newline");
        }
        let body = &record[sp + 1..rec_len - 1];
        let Some(eq) = body.iter().position(|&b| b == b'=') else {
            bail!("PAX extended header record missing '='");
        };
        let key =
            std::str::from_utf8(&body[..eq]).context("non-UTF-8 key in PAX extended header")?;
        let val = &body[eq + 1..];
        match key {
            "linkpath" => bail!("refusing PAX linkpath in release archive"),
            "size" => bail!("refusing PAX size override in release archive"),
            "path" => {
                let path =
                    std::str::from_utf8(val).context("non-UTF-8 path in PAX extended header")?;
                pax_path = Some(path.to_owned());
            }
            _ => {}
        }
        pos = end;
    }
    Ok(pax_path)
}

fn validate_tar_entry_path(name: &str) -> Result<()> {
    if name.contains('\0') {
        bail!("NUL byte in tar archive path");
    }
    if name.starts_with('/') || name.starts_with('\\') {
        bail!("absolute path in tar archive: {name}");
    }
    let normalized = name.replace('\\', "/");
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(part) => {
                if part.to_string_lossy().contains(':') {
                    bail!("colon or drive prefix in tar archive: {name}");
                }
            }
            Component::CurDir => {}
            _ => bail!("unsafe path traversal in tar archive: {name}"),
        }
    }
    Ok(())
}

pub(super) fn validate_tar_gz(tar_bytes: &[u8]) -> Result<()> {
    const MAX_TOTAL_TAR_BYTES: u64 = 512 * 1024 * 1024;
    let mut decoder = GzDecoder::new(tar_bytes);
    let mut header = [0u8; 512];
    let mut total_uncomp: u64 = 0;
    let mut long_name: Option<String> = None;
    let mut pax_path: Option<String> = None;
    let mut skip_buf = [0u8; 8192];

    loop {
        match decoder.read_exact(&mut header) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e).context("reading tar.gz header"),
        }
        if header.iter().all(|&b| b == 0) {
            break;
        }
        verify_tar_header_checksum(&header)?;
        let typeflag = header[156];
        let size = parse_tar_octal(&header[124..136])?;
        total_uncomp = total_uncomp
            .checked_add(size)
            .context("tar archive size overflow")?;
        if total_uncomp > MAX_TOTAL_TAR_BYTES {
            bail!("tar archive exceeds maximum allowed uncompressed size");
        }
        let padded = size
            .checked_add((512 - (size % 512)) % 512)
            .context("tar entry padding overflow")?;

        if typeflag == b'L' {
            if size > 64 * 1024 {
                bail!("GNU longname entry too large in tar archive");
            }
            let mut name_bytes = vec![0u8; size as usize];
            decoder.read_exact(&mut name_bytes)?;
            let rem = padded - size;
            if rem > 0 {
                let mut pad = vec![0u8; rem as usize];
                decoder.read_exact(&mut pad)?;
            }
            while name_bytes.last() == Some(&0) {
                name_bytes.pop();
            }
            long_name = Some(
                String::from_utf8(name_bytes).context("non-UTF-8 GNU longname in tar archive")?,
            );
            continue;
        }

        if typeflag == b'x' {
            if size > 64 * 1024 {
                bail!("PAX extended header too large in tar archive");
            }
            let mut pax_bytes = vec![0u8; size as usize];
            decoder.read_exact(&mut pax_bytes)?;
            let rem = padded - size;
            if rem > 0 {
                let mut pad = vec![0u8; rem as usize];
                decoder.read_exact(&mut pad)?;
            }
            if let Some(p) = parse_pax_extended_header(&pax_bytes)? {
                pax_path = Some(p);
            }
            continue;
        }

        if typeflag == b'g' {
            bail!("refusing global PAX header in release archive");
        }

        let pax = pax_path.take();
        let ln = long_name.take();
        let name = if let Some(p) = pax {
            p
        } else if let Some(l) = ln {
            l
        } else {
            let raw_name = header[..100]
                .iter()
                .copied()
                .take_while(|&b| b != 0)
                .collect::<Vec<_>>();
            let base =
                String::from_utf8(raw_name).context("non-UTF-8 entry name in tar archive")?;
            let raw_prefix = header[345..500]
                .iter()
                .copied()
                .take_while(|&b| b != 0)
                .collect::<Vec<_>>();
            if raw_prefix.is_empty() {
                base
            } else {
                let prefix = String::from_utf8(raw_prefix)
                    .context("non-UTF-8 entry prefix in tar archive")?;
                format!("{prefix}/{base}")
            }
        };

        match typeflag {
            0 | b'0' | b'5' => validate_tar_entry_path(&name)?,
            b'1' => bail!("refusing hardlink in release archive: {name}"),
            b'2' => bail!("refusing symlink in release archive: {name}"),
            other => bail!("refusing unsupported tar entry type {other:?}: {name}"),
        }

        let mut remaining = padded;
        while remaining > 0 {
            let chunk = remaining.min(skip_buf.len() as u64) as usize;
            decoder.read_exact(&mut skip_buf[..chunk])?;
            remaining -= chunk as u64;
        }
    }
    Ok(())
}

fn reject_symlinks_in_tree(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            bail!("refusing symlink in release archive: {}", path.display());
        }
        if meta.is_dir() {
            reject_symlinks_in_tree(&path)?;
        }
    }
    Ok(())
}

fn stage_copied_file(src: &Path, dst: &Path, id: &str, executable: bool) -> Result<TempFileGuard> {
    let stage_dir = dst
        .parent()
        .context("destination has no parent directory")?;
    fs::create_dir_all(stage_dir)?;
    let stage_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .context("invalid destination file name")?;
    let part = stage_dir.join(format!("{stage_name}.part_{id}"));
    let mut out = File::create_new(&part)?;
    let guard = TempFileGuard(part);
    let mut input = File::open(src)?;
    io::copy(&mut input, &mut out)?;
    out.sync_all()?;
    drop(out);
    if executable {
        set_executable_if_unix(&guard.0)?;
    }
    Ok(guard)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn install_linux_tar_gz(
    mods_dir: &Path,
    tar_bytes: &[u8],
    version: &str,
    quiet: bool,
) -> Result<InstallOutcome> {
    fs::create_dir_all(mods_dir)?;
    let _lock = program::lock(mods_dir)?;
    install_linux_tar_gz_locked(mods_dir, tar_bytes, version, quiet)
}

pub(super) fn install_linux_tar_gz_locked(
    mods_dir: &Path,
    tar_bytes: &[u8],
    version: &str,
    quiet: bool,
) -> Result<InstallOutcome> {
    validate_tar_gz(tar_bytes)?;
    let before = Snapshot::read(mods_dir)?;
    check_no_downgrade(mods_dir, version)?;
    let id = transaction_id()?;

    let archive_path = mods_dir.join(format!(".leonidasub-update-{id}.tar.gz"));
    let _archive_guard = TempFileGuard(archive_path.clone());
    fs::write(&archive_path, tar_bytes)?;

    let extract_dir = mods_dir.join(format!(".leonidasub-extract-{id}"));
    fs::create_dir_all(&extract_dir)?;
    struct DirCleanup(PathBuf);
    impl Drop for DirCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _extract_guard = DirCleanup(extract_dir.clone());

    let status = Command::new("tar")
        .arg("-xzf")
        .arg(&archive_path)
        .arg("-C")
        .arg(&extract_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("failed to invoke system `tar` to extract Linux release archive")?;
    if !status.success() {
        bail!("system `tar -xzf` exited with {status}");
    }
    reject_symlinks_in_tree(&extract_dir)?;

    let pengvin_target = is_pengvin_target(mods_dir);
    let pengvin_dir = if mods_dir
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(discovery::PENGVIN_MOD_ID))
        || mods_dir.join(discovery::PENGVIN_LIBRARY).is_file()
    {
        mods_dir.to_path_buf()
    } else if mods_dir.join(discovery::PENGVIN_MOD_ID).is_dir() {
        mods_dir.join(discovery::PENGVIN_MOD_ID)
    } else {
        mods_dir.to_path_buf()
    };

    let mut staged = Vec::new();
    let mut recorded = program::Files::new();
    let mut plugin_staged = false;

    if pengvin_target {
        let nested_pengvin = extract_dir.join("pengvin").join(discovery::PENGVIN_MOD_ID);
        let so_src = [
            nested_pengvin.join(discovery::PENGVIN_LIBRARY),
            extract_dir.join(discovery::PENGVIN_LIBRARY),
        ]
        .into_iter()
        .find(|p| fs::symlink_metadata(p).is_ok());
        if let Some(src) = so_src {
            if is_regular_file(&src)? {
                let dst = pengvin_dir.join(discovery::PENGVIN_LIBRARY);
                let guard = stage_copied_file(&src, &dst, &id, true)?;
                let key = if pengvin_dir == mods_dir {
                    discovery::PENGVIN_LIBRARY.to_owned()
                } else {
                    format!(
                        "{}/{}",
                        discovery::PENGVIN_MOD_ID,
                        discovery::PENGVIN_LIBRARY
                    )
                };
                let hash = program::digest(&guard.0)?;
                if before.version.is_some() && before.changed(&key, Some(&hash)) {
                    bail!(
                        "Local changes in {key}. Move the file out of the mods folder or run Setup --repair --save-changes before updating."
                    );
                }
                recorded.insert(key, hash);
                staged.push((dst, guard));
                plugin_staged = true;
            }
        }

        let toml_src = [
            nested_pengvin.join("mod.toml"),
            extract_dir.join("mod.toml"),
        ]
        .into_iter()
        .find(|p| fs::symlink_metadata(p).is_ok());
        if let Some(src) = toml_src {
            if is_regular_file(&src)? {
                fs::create_dir_all(&pengvin_dir)?;
                let dst = pengvin_dir.join("mod.toml");
                let merged = merge_pengvin_mod_toml(&fs::read_to_string(&src)?, &dst);
                let part = pengvin_dir.join(format!("mod.toml.part_{id}"));
                let mut out = File::create_new(&part)?;
                let guard = TempFileGuard(part);
                std::io::Write::write_all(&mut out, merged.as_bytes())?;
                out.sync_all()?;
                drop(out);
                staged.push((dst, guard));
            }
        }
    } else {
        let asi_src = extract_dir.join("LeonidaSub.asi");
        if is_regular_file(&asi_src)? {
            let dst = plugin_dest_for_mods(mods_dir);
            let guard = stage_copied_file(&asi_src, &dst, &id, false)?;
            let hash = program::digest(&guard.0)?;
            if before.version.is_some() && before.changed("LeonidaSub.asi", Some(&hash)) {
                bail!(
                    "Local changes in LeonidaSub.asi. Move the file out of the mods folder or run Setup --repair --save-changes before updating."
                );
            }
            recorded.insert("LeonidaSub.asi".to_owned(), hash);
            staged.push((dst, guard));
            plugin_staged = true;
        }
    }

    if !plugin_staged {
        if pengvin_target {
            bail!(
                "Linux release archive is missing {}",
                discovery::PENGVIN_LIBRARY
            );
        }
        bail!("Linux release archive is missing LeonidaSub.asi");
    }

    for name in [
        "leonidasub-pack",
        "LeonidaSub.example.toml",
        "LeonidaSub.toml",
    ] {
        let src = extract_dir.join(name);
        if !is_regular_file(&src)? {
            continue;
        }
        if name == "leonidasub-pack" && pengvin_target && pengvin_dir != mods_dir {
            let nested_dst = pengvin_dir.join(name);
            let nested_guard = stage_copied_file(&src, &nested_dst, &id, true)?;
            let nested_key = format!("{}/{name}", discovery::PENGVIN_MOD_ID);
            let nested_hash = program::digest(&nested_guard.0)?;
            if before.version.is_some() && before.changed(&nested_key, Some(&nested_hash)) {
                bail!(
                    "Local changes in {nested_key}. Move the file out of the mods folder or run Setup --repair --save-changes before updating."
                );
            }
            recorded.insert(nested_key, nested_hash);
            staged.push((nested_dst, nested_guard));

            let root_dst = mods_dir.join(name);
            if program::exists(&root_dst, false)? {
                let root_guard = stage_copied_file(&src, &root_dst, &id, true)?;
                let root_hash = program::digest(&root_guard.0)?;
                if before.version.is_some() && before.changed(name, Some(&root_hash)) {
                    bail!(
                        "Local changes in {name}. Move the file out of the mods folder or run Setup --repair --save-changes before updating."
                    );
                }
                recorded.insert(name.to_owned(), root_hash);
                staged.push((root_dst, root_guard));
            }
            continue;
        }
        let dst = mods_dir.join(name);
        if program::exists(&dst, false)? && name == "LeonidaSub.toml" {
            if !quiet {
                println!("  [keep]   {name} (user config preserved)");
            }
            continue;
        }
        let guard = stage_copied_file(&src, &dst, &id, name == "leonidasub-pack")?;
        if name != "LeonidaSub.toml" {
            let hash = program::digest(&guard.0)?;
            if before.version.is_some() && before.changed(name, Some(&hash)) {
                bail!(
                    "Local changes in {name}. Move the file out of the mods folder or run Setup --repair --save-changes before updating."
                );
            }
            recorded.insert(name.to_owned(), hash);
        }
        staged.push((dst, guard));
    }

    stage_receipt(mods_dir, &id, version, &recorded, &mut staged)?;
    before.recheck(mods_dir)?;
    let restart_required = replace_staged_inner(staged, &id, None, quiet)?;
    Ok(InstallOutcome::Updated { restart_required })
}

fn extract_entry(zip: &[u8], entry: &ZipCdEntry, file: File) -> Result<()> {
    let lfh = usize::try_from(entry.lfh_offset)?;
    let header = zip
        .get(lfh..lfh.saturating_add(30))
        .context("truncated ZIP header")?;
    if &header[..4] != b"PK\x03\x04" || entry.uncomp_size == 0 {
        bail!("invalid ZIP entry");
    }
    let name_len = u16::from_le_bytes([header[26], header[27]]) as usize;
    let extra_len = u16::from_le_bytes([header[28], header[29]]) as usize;
    let name_start = lfh.checked_add(30).context("ZIP header offset overflow")?;
    let name_end = name_start
        .checked_add(name_len)
        .context("ZIP filename offset overflow")?;
    if zip.get(name_start..name_end) != Some(entry.name.as_bytes()) {
        bail!("ZIP filename mismatch");
    }
    let start = name_end
        .checked_add(extra_len)
        .context("ZIP data offset overflow")?;
    let end = start
        .checked_add(usize::try_from(entry.comp_size)?)
        .context("ZIP size overflow")?;
    let compressed = zip.get(start..end).context("truncated ZIP entry")?;
    write_decoded_entry(compressed, entry, false, file)
}
