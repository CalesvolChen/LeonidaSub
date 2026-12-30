use crate::{
    discovery::{
        self, disable_pengvin_mod, enable_pengvin_mod, ensure_vicehook_in_frame,
        resolve_plugin_dest, Installation, RuntimeKind, PENGVIN_LIBRARY, PENGVIN_MOD_ID,
    },
    fetch, index_radio, langs,
};
use anyhow::{bail, ensure, Context, Result};
use leonida_core::{
    config::LeonidaConfig,
    diag::{format_diagnostic_report, ChannelHealth, DiagnosticReportInput},
};
use leonida_db::{discover_languages, SubtitleDatabase};
use serde::Serialize;
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct DiscoverOutput {
    pub ok: bool,
    pub installations: Vec<Installation>,
}

pub fn cmd_discover(json_out: bool) -> Result<()> {
    let installations = discovery::discover(None)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&DiscoverOutput {
                ok: true,
                installations,
            })?
        );
        return Ok(());
    }
    if installations.is_empty() {
        println!("No supported GTA VI launcher/mods installation detected.");
        return Ok(());
    }
    for (i, inst) in installations.iter().enumerate() {
        println!(
            "[{}] {:?} | launcher={} | mods={}",
            i + 1,
            inst.kind,
            inst.launcher.as_deref().unwrap_or("unknown"),
            inst.mods.display()
        );
        if let Some(game) = &inst.game {
            println!("    game: {}", game.display());
        }
        for hint in &inst.hints {
            println!("    hint: {hint}");
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub healthy: bool,
    pub mods: PathBuf,
    pub kind: RuntimeKind,
    pub db_dir: Option<PathBuf>,
    pub languages: Vec<String>,
    pub checks: Vec<DoctorCheck>,
    pub hints: Vec<String>,
}

fn resolve_single_target(explicit: Option<&Path>) -> Result<Installation> {
    let mut found = discovery::discover(explicit)?;
    ensure!(
        !found.is_empty(),
        "no supported installation found; pass an explicit target directory"
    );
    ensure!(
        found.len() == 1,
        "multiple installations found ({}); pass an explicit target directory",
        found
            .iter()
            .map(|i| i.mods.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(found.remove(0))
}

/// Subtitle library candidates for `mods_dir` in plugin search order: `general.db_dir`
/// from `LeonidaSub.toml` exclusively when configured, otherwise `LeonidaConfig::db_search_paths`
/// (which covers `<parent>/LeonidaSub/db` for `<game>/native/plugins` setups whose library lives
/// beside `plugins/` in `<game>/native/LeonidaSub/db`).
pub fn db_dir_candidates(mods_dir: &Path) -> Vec<PathBuf> {
    let base = std::path::absolute(mods_dir).unwrap_or_else(|_| mods_dir.to_path_buf());
    if let Ok(cfg) = LeonidaConfig::load_or_default(&base.join("LeonidaSub.toml")) {
        if let Some(dir) = cfg.general.db_dir {
            return vec![base.join(dir)];
        }
    }
    LeonidaConfig::db_search_paths(&base).collect()
}

fn existing_db_dir(mods_dir: &Path) -> PathBuf {
    let candidates = db_dir_candidates(mods_dir);
    candidates
        .iter()
        .find(|dir| dir.is_dir() && !discover_languages(dir).is_empty())
        .cloned()
        .unwrap_or_else(|| candidates[0].clone())
}

pub fn run_doctor(target: &Installation) -> DoctorReport {
    let mut checks = Vec::new();
    let mut healthy = true;

    match discovery::validate_installation(target) {
        Ok(()) => checks.push(DoctorCheck {
            name: "runtime".to_string(),
            ok: true,
            detail: format!("{:?} validated", target.kind),
        }),
        Err(e) => {
            healthy = false;
            checks.push(DoctorCheck {
                name: "runtime".to_string(),
                ok: false,
                detail: e.to_string(),
            });
        }
    }

    let plugin_ok = match target.kind {
        RuntimeKind::PengVIn => {
            let mod_dir = target.mods.join(PENGVIN_MOD_ID);
            mod_dir.join("mod.toml").is_file() && mod_dir.join(PENGVIN_LIBRARY).is_file()
        }
        _ => {
            let dest = resolve_plugin_dest(&target.mods, "LeonidaSub.asi");
            dest.is_file()
        }
    };
    if !plugin_ok {
        healthy = false;
    }
    checks.push(DoctorCheck {
        name: "plugin".to_string(),
        ok: plugin_ok,
        detail: if plugin_ok {
            "plugin binary present".to_string()
        } else {
            "plugin binary missing".to_string()
        },
    });

    let cfg_path = target.mods.join("LeonidaSub.toml");
    let cfg = match LeonidaConfig::load_or_default(&cfg_path) {
        Ok(cfg) => Some(cfg),
        Err(e) => {
            healthy = false;
            checks.push(DoctorCheck {
                name: "config".to_string(),
                ok: false,
                detail: format!("Check LeonidaSub.toml: {e}"),
            });
            None
        }
    };
    if discovery::bogdy_manages_plugin(&target.mods) {
        checks.push(DoctorCheck {
            name: "bogdy_import".to_string(),
            ok: false,
            detail: "Disable the imported LeonidaSub in Bogdy Mods, start and exit once, then install into the active version's mods folder.".to_string(),
        });
        healthy = false;
    }
    let db_dir = cfg
        .as_ref()
        .and_then(|c| c.general.db_dir.as_ref().map(|d| target.mods.join(d)))
        .or_else(|| {
            LeonidaConfig::db_search_paths(&target.mods)
                .find(|d| d.is_dir() && !discover_languages(d).is_empty())
        });

    let mut languages = Vec::new();
    if let Some(ref db) = db_dir {
        languages = discover_languages(db);
        let preferred = cfg
            .as_ref()
            .map(|c| c.general.language.as_str())
            .unwrap_or("zh-Hans");
        match SubtitleDatabase::open(db, preferred) {
            Ok(loaded) => {
                let all_ok = loaded.stats.music_tracks > 0
                    && loaded.stats.radio_tracks > 0
                    && loaded.stats.npc_tracks > 0;
                if !all_ok {
                    healthy = false;
                }
                checks.push(DoctorCheck {
                    name: "database".to_string(),
                    ok: all_ok,
                    detail: format!(
                        "music={} radio={} npc={} police={}",
                        loaded.stats.music_tracks,
                        loaded.stats.radio_tracks,
                        loaded.stats.npc_tracks,
                        loaded.stats.police_tracks
                    ),
                });
            }
            Err(e) => {
                healthy = false;
                checks.push(DoctorCheck {
                    name: "database".to_string(),
                    ok: false,
                    detail: format!("failed to open db: {e}"),
                });
            }
        }
    } else {
        healthy = false;
        checks.push(DoctorCheck {
            name: "database".to_string(),
            ok: false,
            detail: "No subtitle library found. Run Setup beside the loaded LeonidaSub.asi or set general.db_dir in LeonidaSub.toml.".to_string(),
        });
    }

    DoctorReport {
        ok: true,
        healthy,
        mods: target.mods.clone(),
        kind: target.kind,
        db_dir,
        languages,
        checks,
        hints: target.hints.clone(),
    }
}

pub fn cmd_doctor(explicit: Option<&Path>, json_out: bool) -> Result<()> {
    let target = resolve_single_target(explicit)?;
    let report = run_doctor(&target);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "LeonidaSub Doctor: {} ({:?}) -> {}",
            report.mods.display(),
            report.kind,
            if report.healthy {
                "HEALTHY"
            } else {
                "ISSUES FOUND"
            }
        );
        for c in &report.checks {
            println!(
                "  [{}] {}: {}",
                if c.ok { "OK" } else { "ERR" },
                c.name,
                c.detail
            );
        }
        for hint in &report.hints {
            println!("  [HINT] {hint}");
        }
    }
    if !report.healthy {
        if json_out {
            return Err(crate::JsonReportedError("doctor reported issues".to_string()).into());
        }
        bail!("doctor reported issues");
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct InstallOutput {
    pub ok: bool,
    pub mods: PathBuf,
    pub kind: RuntimeKind,
    pub db_dir: PathBuf,
    pub plugin_path: PathBuf,
    pub vicehook_ini_updated: bool,
    pub pengvin_enabled: bool,
    pub radio_indexed: bool,
    pub languages: Vec<String>,
    pub hints: Vec<String>,
}

fn same_file_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn copy_file_atomic(src: &Path, dst: &Path, executable: bool) -> Result<()> {
    if same_file_path(src, dst) {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let (guard, mut out) = crate::TempFileGuard::create(dst)?;
    let mut input = fs::File::open(src)?;
    io::copy(&mut input, &mut out)?;
    out.sync_all()?;
    drop(out);
    if executable {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&guard.0, fs::Permissions::from_mode(0o755))?;
        }
    }
    fs::rename(&guard.0, dst)?;
    Ok(())
}

fn write_install_receipt(mods_dir: &Path, files: &crate::program::Files) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let receipt_path = mods_dir.join(crate::program::RECEIPT);
    let bytes = crate::program::receipt(env!("CARGO_PKG_VERSION"), files)?;
    let (guard, mut out) = crate::TempFileGuard::create(&receipt_path)?;
    out.write_all(&bytes)?;
    out.sync_all()?;
    drop(out);
    fs::rename(&guard.0, &receipt_path)?;
    Ok(())
}

fn install_pengvin_plugin(mods_dir: &Path, exe_dir: Option<&Path>) -> Result<PathBuf> {
    let mod_dir = mods_dir.join(PENGVIN_MOD_ID);
    fs::create_dir_all(&mod_dir)?;
    let mod_toml = mod_dir.join("mod.toml");
    let bundled_toml = exe_dir.map(|d| d.join("pengvin").join(PENGVIN_MOD_ID).join("mod.toml"));
    if let Some(src_toml) = bundled_toml.filter(|p| p.is_file()) {
        copy_file_atomic(&src_toml, &mod_toml, false)?;
    } else if !mod_toml.is_file() {
        let (guard, mut out) = crate::TempFileGuard::create(&mod_toml)?;
        out.write_all(
            concat!(
                "name = \"LeonidaSub\"\n",
                "version = \"",
                env!("CARGO_PKG_VERSION"),
                "\"\n",
                "author = \"LeonidaSub Contributors\"\n",
                "description = \"Real-time 4-channel subtitles & tactical police dispatch HUD\"\n",
                "library = \"libleonidasub_pengvin.so\"\n",
                "abi = \"1.8\"\n",
                "enabled = false\n"
            )
            .as_bytes(),
        )?;
        out.sync_all()?;
        drop(out);
        fs::rename(&guard.0, &mod_toml)?;
    }
    let so_dst = mod_dir.join(PENGVIN_LIBRARY);
    if let Some(src_dir) = exe_dir {
        let src_so = [
            src_dir.join(PENGVIN_LIBRARY),
            src_dir
                .join("pengvin")
                .join(PENGVIN_MOD_ID)
                .join(PENGVIN_LIBRARY),
        ]
        .into_iter()
        .find(|p| p.is_file());
        if let Some(src_so) = src_so {
            copy_file_atomic(&src_so, &so_dst, true)?;
        }
    }
    if !so_dst.is_file() {
        bail!("missing libleonidasub_pengvin.so beside leonidasub-pack");
    }
    copy_pack_helper_if_present(exe_dir, &mod_dir)?;
    Ok(so_dst)
}

fn copy_pack_helper_if_present(src_dir: Option<&Path>, dst_dir: &Path) -> Result<()> {
    let Some(src_dir) = src_dir else {
        return Ok(());
    };
    for name in ["leonidasub-pack.exe", "leonidasub-pack"] {
        let src = src_dir.join(name);
        if src.is_file() {
            let dst = dst_dir.join(name);
            copy_file_atomic(&src, &dst, true)?;
        }
    }
    Ok(())
}

pub fn cmd_install(
    explicit: Option<&Path>,
    _yes: bool,
    req_langs: &[String],
    include_police: bool,
    json_out: bool,
    extract_npc_fn: fn(&Path, &Path) -> Result<()>,
) -> Result<()> {
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from));
    let mut stdout = io::stdout().lock();
    let emit = |line: &str| {
        if json_out {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    };
    cmd_install_with_io(
        explicit,
        exe_dir.as_deref(),
        req_langs,
        include_police,
        json_out,
        extract_npc_fn,
        &mut stdout,
        &emit,
    )
}

#[allow(clippy::too_many_arguments)]
fn cmd_install_with_io(
    explicit: Option<&Path>,
    exe_dir: Option<&Path>,
    req_langs: &[String],
    include_police: bool,
    json_out: bool,
    extract_npc_fn: fn(&Path, &Path) -> Result<()>,
    out_writer: &mut dyn Write,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<()> {
    let target = resolve_single_target(explicit)?;
    ensure!(
        !discovery::running(&target),
        "game is currently running; close it before installing"
    );
    fs::create_dir_all(&target.mods)?;
    let _lock = crate::program::lock(&target.mods)?;

    let mut vicehook_ini_updated = false;
    let mut pengvin_enabled = false;
    let mut hints = target.hints;
    let mut recorded = crate::program::Files::new();
    let plugin_path = match target.kind {
        RuntimeKind::PengVIn => {
            let so_dst = install_pengvin_plugin(&target.mods, exe_dir)?;
            enable_pengvin_mod(&target.mods)?;
            pengvin_enabled = true;
            let mod_dir = target.mods.join(PENGVIN_MOD_ID);
            recorded.insert(
                format!("{PENGVIN_MOD_ID}/{PENGVIN_LIBRARY}"),
                crate::program::digest(&so_dst)?,
            );
            let mod_toml = mod_dir.join("mod.toml");
            if mod_toml.is_file() {
                recorded.insert(
                    format!("{PENGVIN_MOD_ID}/mod.toml"),
                    crate::program::digest(&mod_toml)?,
                );
            }
            let pack_helper = mod_dir.join("leonidasub-pack");
            if pack_helper.is_file() {
                recorded.insert(
                    format!("{PENGVIN_MOD_ID}/leonidasub-pack"),
                    crate::program::digest(&pack_helper)?,
                );
            }
            so_dst
        }
        _ => {
            fs::create_dir_all(&target.mods)?;
            let asi_dst = resolve_plugin_dest(&target.mods, "LeonidaSub.asi");
            let mut found_src = false;
            if let Some(src_dir) = exe_dir {
                let src_asi = [
                    src_dir.join("LeonidaSub.asi"),
                    src_dir.join("LeonidaSub.dll"),
                ]
                .into_iter()
                .find(|p| p.is_file());
                if let Some(src_asi) = src_asi {
                    found_src = true;
                    copy_file_atomic(&src_asi, &asi_dst, false)?;
                }
            }
            if !found_src {
                if !asi_dst.is_file() {
                    bail!("missing LeonidaSub.asi beside leonidasub-pack");
                }
                hints.push(
                    "no new LeonidaSub.asi payload found beside leonidasub-pack; kept existing plugin binary".to_string(),
                );
            }
            if matches!(target.kind, RuntimeKind::WineProton | RuntimeKind::WinMac) {
                vicehook_ini_updated = ensure_vicehook_in_frame(&target.mods.join("ViceHook.ini"))?;
            }
            copy_pack_helper_if_present(exe_dir, &target.mods)?;
            recorded.insert(
                "LeonidaSub.asi".to_string(),
                crate::program::digest(&asi_dst)?,
            );
            for helper in ["leonidasub-pack.exe", "leonidasub-pack"] {
                let helper_path = target.mods.join(helper);
                if helper_path.is_file() {
                    recorded.insert(helper.to_string(), crate::program::digest(&helper_path)?);
                }
            }
            asi_dst
        }
    };
    write_install_receipt(&target.mods, &recorded)?;

    let db_dir = existing_db_dir(&target.mods);
    fetch::cmd_fetch_with_sink(
        &db_dir,
        include_police,
        false,
        extract_npc_fn,
        json_out,
        progress,
    )?;
    if !req_langs.is_empty() {
        let mut search_dirs = Vec::new();
        if let Some(d) = exe_dir {
            search_dirs.push(d.to_path_buf());
        }
        langs::fetch_language_packs(&db_dir, req_langs, &search_dirs, false)?;
    }

    let cfg_path = target.mods.join("LeonidaSub.toml");
    if !cfg_path.is_file() && !req_langs.is_empty() {
        let template = include_str!("../../../LeonidaSub.example.toml");
        let mut doc = template
            .parse::<toml_edit::DocumentMut>()
            .context("parsing default LeonidaSub.toml template")?;
        doc["general"]["language"] = toml_edit::value(req_langs[0].trim());
        let (guard, mut out) = crate::TempFileGuard::create(&cfg_path)?;
        out.write_all(doc.to_string().as_bytes())?;
        out.sync_all()?;
        drop(out);
        fs::rename(&guard.0, &cfg_path)?;
    }

    let mut radio_indexed = false;
    let archive = target
        .game
        .as_ref()
        .map(|game| game.join("audio.rpf"))
        .filter(|rpf| rpf.is_file())
        .or_else(|| index_radio::find_audio_rpf_for_mods(&target.mods));
    if let Some(rpf) = archive {
        if !db_dir.join("radio/recordings.v1.json").is_file() {
            radio_indexed = index_radio::run_with_progress(&rpf, &db_dir, json_out).is_ok();
        }
    }

    let out = InstallOutput {
        ok: true,
        mods: target.mods,
        kind: target.kind,
        db_dir: db_dir.clone(),
        plugin_path,
        vicehook_ini_updated,
        pengvin_enabled,
        radio_indexed,
        languages: discover_languages(&db_dir),
        hints,
    };

    if json_out {
        writeln!(out_writer, "{}", serde_json::to_string_pretty(&out)?)?;
    } else {
        writeln!(
            out_writer,
            "Installed LeonidaSub into {}",
            out.mods.display()
        )?;
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct UninstallOutput {
    pub ok: bool,
    pub mods: PathBuf,
    pub kind: RuntimeKind,
    pub check_only: bool,
    pub purge: bool,
    pub removed: Vec<String>,
    pub custom: Vec<String>,
    pub preserved: Vec<String>,
    pub pengvin_disabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferred_self: Option<PathBuf>,
}

struct StageDir {
    path: PathBuf,
    keep: bool,
}

impl StageDir {
    fn create_in(parent: &Path) -> Result<Self> {
        let pid = std::process::id();
        for attempt in 0..32u32 {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let path = parent.join(format!(".LeonidaSub-uninstall-{pid}-{stamp}-{attempt}"));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path, keep: false }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        bail!(
            "failed to create uninstall staging directory in {}",
            parent.display()
        )
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn keep(mut self) -> PathBuf {
        self.keep = true;
        self.path.clone()
    }
}

impl Drop for StageDir {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn resolve_uninstall_target(explicit: Option<&Path>) -> Result<Installation> {
    let discover_err = match discovery::discover(explicit) {
        Ok(mut found) => {
            if found.len() == 1 {
                return Ok(found.remove(0));
            }
            if found.len() > 1 {
                bail!(
                    "multiple installations found ({}); pass an explicit target directory",
                    found
                        .iter()
                        .map(|i| i.mods.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            None
        }
        Err(err) => Some(err),
    };

    let Some(path) = explicit else {
        if let Some(err) = discover_err {
            return Err(err.into());
        }
        bail!("no supported installation found; pass an explicit target directory");
    };

    if let Ok(Some(inst)) = discovery::orphan(path) {
        return Ok(inst);
    }

    let abs_path = std::path::absolute(path)?;
    if discovery::regular(&abs_path, true) {
        let has_pengvin =
            discovery::regular(&abs_path.join(PENGVIN_MOD_ID).join(PENGVIN_LIBRARY), false)
                || discovery::regular(&abs_path.join(".pengvin").join("state.toml"), false);
        let has_plugins_asi = [
            "plugins/LeonidaSub.asi",
            "plugins/LeonidaSub.asi.off",
            "plugins/LeonidaSub.asi.disabled",
            "plugins/.disabled/LeonidaSub.asi",
        ]
        .iter()
        .any(|rel| discovery::regular(&abs_path.join(rel), false));
        let has_artifact = has_pengvin
            || has_plugins_asi
            || [
                "LeonidaSub.asi",
                "LeonidaSub.asi.off",
                "LeonidaSub.asi.disabled",
                ".disabled/LeonidaSub.asi",
                crate::program::RECEIPT,
                "LeonidaSub.toml",
            ]
            .iter()
            .any(|rel| discovery::regular(&abs_path.join(rel), false))
            || discovery::regular(&abs_path.join("LeonidaSub").join("db"), true);

        if has_artifact {
            let kind = if has_pengvin {
                RuntimeKind::PengVIn
            } else if has_plugins_asi || discovery::is_pure_vise_dir(&abs_path) {
                RuntimeKind::VisePure
            } else {
                RuntimeKind::ViceHook
            };
            return Ok(Installation {
                game: discovery::associated_game(&abs_path),
                mods: abs_path,
                kind,
                launcher: None,
                hints: Vec::new(),
            });
        }
    }

    if let Some(err) = discover_err {
        return Err(err.into());
    }
    bail!("no LeonidaSub installation found in {}", path.display())
}

const UNINSTALL_METADATA_FILES: &[&str] = &[
    "install-subtitles.bat",
    "update-leonidasub.bat",
    "uninstall-leonidasub.bat",
    "LeonidaSub.example.toml",
    "LeonidaSub/LICENSE",
    "LeonidaSub/NOTICE.md",
    "LeonidaSub/THIRD-PARTY-LICENSES.txt",
    "leonidasub/mod.toml",
];

fn is_leonida_old_backup(file_name: &str) -> bool {
    let Some((prefix, _)) = file_name.split_once(".old_") else {
        return false;
    };
    matches!(
        prefix.to_ascii_lowercase().as_str(),
        "leonidasub.asi"
            | "leonidasub.asi.off"
            | "leonidasub.asi.disabled"
            | "leonidasub-pack.exe"
            | "leonidasub-pack"
            | "libleonidasub_pengvin.so"
            | "mod.toml"
            | "install-subtitles.bat"
            | "update-leonidasub.bat"
            | "uninstall-leonidasub.bat"
            | "leonidasub.example.toml"
            | "leonidasub.install.json"
    )
}

pub fn cmd_uninstall(
    explicit: Option<&Path>,
    purge: bool,
    check_only: bool,
    _yes: bool,
    json_out: bool,
) -> Result<()> {
    let current_exe = env::current_exe().ok();
    let mut stdout = io::stdout().lock();
    cmd_uninstall_with_io(
        explicit,
        current_exe.as_deref(),
        purge,
        check_only,
        json_out,
        &mut stdout,
    )?;
    Ok(())
}

fn cmd_uninstall_with_io(
    explicit: Option<&Path>,
    current_exe: Option<&Path>,
    purge: bool,
    check_only: bool,
    json_out: bool,
    out_writer: &mut dyn Write,
) -> Result<UninstallOutput> {
    let target = resolve_uninstall_target(explicit)?;
    let _lock = if check_only {
        None
    } else {
        ensure!(
            !discovery::running(&target),
            "game is currently running; close it before uninstalling"
        );
        Some(crate::program::lock(&target.mods)?)
    };

    let snapshot = crate::program::Snapshot::read(&target.mods)?;
    let mut custom: Vec<String> = Vec::new();
    let mut custom_paths: Vec<PathBuf> = Vec::new();
    let mut remove_items: Vec<(String, PathBuf)> = Vec::new();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut deferred_self: Option<PathBuf> = None;

    #[cfg(not(windows))]
    let _ = current_exe;

    let mut add_remove = |label: String, path: PathBuf, custom_paths: &[PathBuf]| {
        if custom_paths.iter().any(|cp| same_file_path(cp, &path)) {
            return;
        }
        if remove_items
            .iter()
            .any(|(_, existing)| same_file_path(existing, &path))
        {
            return;
        }
        #[cfg(windows)]
        if current_exe.is_some_and(|exe| same_file_path(exe, &path)) {
            deferred_self = Some(path);
            return;
        }
        remove_items.push((label, path));
    };

    let resolve_key_path = |key: &str| -> PathBuf {
        if key == "LeonidaSub.asi" {
            crate::program::plugin_dest_for_mods(&target.mods)
        } else {
            target.mods.join(key)
        }
    };

    if snapshot.version.is_some() {
        for key in snapshot.files.keys() {
            let path = resolve_key_path(key);
            if !snapshot.changed(key, None) || UNINSTALL_METADATA_FILES.contains(&key.as_str()) {
                add_remove(key.clone(), path, &custom_paths);
            } else {
                custom.push(key.clone());
                custom_paths.push(path);
            }
        }
    } else {
        for key in snapshot.files.keys() {
            let path = resolve_key_path(key);
            add_remove(key.clone(), path, &custom_paths);
        }
        for rel in [
            "LeonidaSub.asi",
            "plugins/LeonidaSub.asi",
            "leonidasub/libleonidasub_pengvin.so",
            "libleonidasub_pengvin.so",
            "leonidasub/leonidasub-pack",
            "leonidasub-pack",
            "leonidasub-pack.exe",
        ] {
            let path = target.mods.join(rel);
            if discovery::regular(&path, false) {
                add_remove(rel.to_string(), path, &custom_paths);
            }
        }
    }

    for &name in UNINSTALL_METADATA_FILES {
        let path = target.mods.join(name);
        if discovery::regular(&path, false) {
            add_remove(name.to_string(), path, &custom_paths);
        }
    }

    for &name in &[
        "LeonidaSub.asi.off",
        "LeonidaSub.asi.disabled",
        ".disabled/LeonidaSub.asi",
        "plugins/LeonidaSub.asi.off",
        "plugins/LeonidaSub.asi.disabled",
        "plugins/.disabled/LeonidaSub.asi",
    ] {
        let path = target.mods.join(name);
        if discovery::regular(&path, false) {
            add_remove(name.to_string(), path, &custom_paths);
        }
    }

    for (prefix, dir) in [
        ("", target.mods.clone()),
        ("plugins/", target.mods.join("plugins")),
        ("leonidasub/", target.mods.join(PENGVIN_MOD_ID)),
    ] {
        if !discovery::regular(&dir, true) {
            continue;
        }
        for entry in fs::read_dir(&dir)?.flatten() {
            let path = entry.path();
            if !discovery::regular(&path, false) {
                continue;
            }
            let file_name = entry.file_name().to_string_lossy().to_string();
            if is_leonida_old_backup(&file_name) {
                add_remove(format!("{prefix}{file_name}"), path, &custom_paths);
            }
        }
    }

    let receipt_path = target.mods.join(crate::program::RECEIPT);
    if discovery::regular(&receipt_path, false) {
        add_remove(
            crate::program::RECEIPT.to_string(),
            receipt_path,
            &custom_paths,
        );
    }

    let mut preserved: Vec<String> = Vec::new();
    if purge {
        for &name in &[
            "LeonidaSub.toml",
            "LeonidaSub.probe.log",
            "LeonidaSub.diag.txt",
        ] {
            let path = target.mods.join(name);
            if discovery::regular(&path, false) {
                add_remove(name.to_string(), path, &custom_paths);
            }
        }
        let db_dir = target.mods.join("LeonidaSub").join("db");
        if discovery::regular(&db_dir, true) {
            add_remove("LeonidaSub/db".to_string(), db_dir, &custom_paths);
        }
        let owned_dir = target.mods.join("LeonidaSub");
        if discovery::regular(&owned_dir, true) {
            for entry in fs::read_dir(&owned_dir)?.flatten() {
                let path = entry.path();
                if !discovery::regular(&path, true) {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with("backup-") || name.starts_with("recovered-") {
                    add_remove(format!("LeonidaSub/{name}"), path, &custom_paths);
                }
            }
        }
    } else {
        if target.mods.join("LeonidaSub.toml").exists() {
            preserved.push("LeonidaSub.toml".to_string());
        }
        let default_db = target.mods.join("LeonidaSub").join("db");
        if default_db.exists() {
            preserved.push("LeonidaSub/db".to_string());
        }
        if let Some(active_db) = db_dir_candidates(&target.mods)
            .into_iter()
            .find(|d| d.is_dir() && !discover_languages(d).is_empty())
            .filter(|d| !same_file_path(d, &default_db))
        {
            preserved.push(active_db.display().to_string());
        }
    }

    let mut pengvin_disabled = false;
    if !check_only {
        if !remove_items.is_empty() {
            let stage = StageDir::create_in(&target.mods)?;
            let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
            for (_, from) in &remove_items {
                let to = stage.path().join(done.len().to_string());
                if let Err(err) = fs::rename(from, &to) {
                    let mut failed = false;
                    for (saved, original) in done.into_iter().rev() {
                        failed |= fs::rename(saved, original).is_err();
                    }
                    if failed {
                        bail!(
                            "uninstall rollback failed; original files preserved in {}",
                            stage.keep().display()
                        );
                    }
                    return Err(err).with_context(|| {
                        format!(
                            "close the game and updater before uninstalling {}",
                            from.display()
                        )
                    });
                }
                done.push((to, from.clone()));
            }
        }
        if target.kind == RuntimeKind::PengVIn
            || discovery::regular(&target.mods.join(".pengvin").join("state.toml"), false)
        {
            pengvin_disabled = disable_pengvin_mod(&target.mods)?;
        }
        let _ = fs::remove_dir(target.mods.join(PENGVIN_MOD_ID));
        let _ = fs::remove_dir(target.mods.join("LeonidaSub"));
        let _ = fs::remove_dir(target.mods.join(".disabled"));
        let _ = fs::remove_dir(target.mods.join("plugins").join(".disabled"));
    }

    let out = UninstallOutput {
        ok: true,
        mods: target.mods,
        kind: target.kind,
        check_only,
        purge,
        removed: remove_items.into_iter().map(|(label, _)| label).collect(),
        custom,
        preserved,
        pengvin_disabled,
        deferred_self,
    };

    if json_out {
        writeln!(out_writer, "{}", serde_json::to_string_pretty(&out)?)?;
    } else {
        let verb = if out.check_only {
            "Would remove"
        } else {
            "Uninstalled"
        };
        writeln!(
            out_writer,
            "{verb} LeonidaSub from {} ({:?})",
            out.mods.display(),
            out.kind
        )?;
        if !out.removed.is_empty() {
            writeln!(out_writer, "  removed: {}", out.removed.join(", "))?;
        }
        if out.pengvin_disabled {
            writeln!(out_writer, "  pengvin: disabled leonidasub in state.toml")?;
        }
        if !out.custom.is_empty() {
            writeln!(out_writer, "  custom (kept): {}", out.custom.join(", "))?;
        }
        if !out.preserved.is_empty() {
            writeln!(
                out_writer,
                "  preserved: {} (pass --purge to remove)",
                out.preserved.join(", ")
            )?;
        }
        if let Some(ref self_path) = out.deferred_self {
            writeln!(
                out_writer,
                "  note: {} is currently running; run uninstall-leonidasub.bat or delete it manually",
                self_path.display()
            )?;
        }
    }

    Ok(out)
}

pub fn build_diagnostic_text(target: Option<&Installation>) -> String {
    let mut input = DiagnosticReportInput {
        version: env!("CARGO_PKG_VERSION").to_string(),
        os_summary: format!("{} {}", env::consts::OS, env::consts::ARCH),
        host_loader: target
            .and_then(|t| t.launcher.clone())
            .unwrap_or_else(|| "unknown".to_string()),
        requested_backend: "auto".to_string(),
        active_backend: "offline-cli".to_string(),
        ui_language: "auto".to_string(),
        subtitle_language: "zh-Hans".to_string(),
        issues_url: "https://github.com/Rakanrkk/LeonidaSub/issues".to_string(),
        ..Default::default()
    };

    if let Some(inst) = target {
        input
            .known_paths
            .push((inst.mods.display().to_string(), "<MODS_DIR>".to_string()));
        if let Some(game) = &inst.game {
            input
                .known_paths
                .push((game.display().to_string(), "<GAME_DIR>".to_string()));
        }
        let cfg_path = inst.mods.join("LeonidaSub.toml");
        if let Ok(cfg) = LeonidaConfig::load_or_default(&cfg_path) {
            input.requested_backend = format!("{:?}", cfg.render.backend);
            input.ui_language = cfg.general.ui_language.clone();
            input.subtitle_language = cfg.general.language.clone();
        }
        let report = run_doctor(inst);
        for check in &report.checks {
            let health = if check.ok {
                ChannelHealth::Active
            } else {
                ChannelHealth::Degraded(check.detail.clone())
            };
            input
                .channels
                .push((check.name.clone(), check.detail.clone(), health));
        }
        let log_path = inst.mods.join("LeonidaSub.probe.log");
        if let Ok(text) = fs::read_to_string(log_path) {
            let lines: Vec<String> = text.lines().map(String::from).collect();
            let start = lines.len().saturating_sub(40);
            input.probe_log_tail = lines[start..].to_vec();
        }
    }

    format_diagnostic_report(&input)
}

pub fn cmd_diag(explicit: Option<&Path>, out_path: Option<&Path>) -> Result<()> {
    let target = discovery::discover(explicit).ok().and_then(|mut v| {
        if v.len() == 1 {
            Some(v.remove(0))
        } else {
            None
        }
    });
    let report = build_diagnostic_text(target.as_ref());
    let dest = out_path.map(PathBuf::from).unwrap_or_else(|| {
        target
            .as_ref()
            .map(|t| t.mods.join("LeonidaSub.diag.txt"))
            .unwrap_or_else(|| PathBuf::from("LeonidaSub.diag.txt"))
    });
    fs::write(&dest, report).with_context(|| format!("writing {}", dest.display()))?;
    println!("Wrote diagnostic report to {}", dest.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::{Installation, RuntimeKind};
    use tempfile::tempdir;

    fn write_source_sqlite(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE subtitle_cue (
                 audio_id TEXT, a REAL, b REAL, src TEXT, zh TEXT,
                 speaker TEXT, cue_id TEXT UNIQUE, source_rev INTEGER
             );
             INSERT INTO meta (key, value) VALUES
                 ('schema_version', '1'),
                 ('subtitle_db_format', '1'),
                 ('language', 'zh-Hans'),
                 ('resource_id', 'music'),
                 ('subtitle_revision', '1.4.1');
             INSERT INTO subtitle_cue (audio_id, a, b, src, zh, speaker, cue_id, source_rev)
             VALUES ('a1', 0.0, 1.0, 'One', '一', '', 'c1', 1);",
        )
        .unwrap();
    }

    #[test]
    fn db_dir_candidates_and_selection_cover_native_wrapper_library() {
        let temp = tempdir().unwrap();
        let game = temp.path().join("GTAVI");
        let native = game.join("native");
        let plugins = native.join("plugins");
        let native_db = native.join("LeonidaSub/db");
        fs::create_dir_all(&plugins).unwrap();

        let candidates = db_dir_candidates(&plugins);
        assert_eq!(candidates[0], plugins.join("LeonidaSub/db"));
        assert_eq!(candidates[1], plugins.join("db"));
        assert_eq!(candidates[2], native_db);

        // With no populated library anywhere, fall back to the default mods/LeonidaSub/db path.
        assert_eq!(existing_db_dir(&plugins), plugins.join("LeonidaSub/db"));

        // A populated library beside native/plugins (native/LeonidaSub/db) wins over an
        // empty default directory, matching runtime and doctor.
        fs::create_dir_all(plugins.join("LeonidaSub/db")).unwrap();
        write_source_sqlite(&native_db.join("languages/zh-Hans/music.sqlite"));
        assert_eq!(existing_db_dir(&plugins), native_db);
        assert!(!discover_languages(&native_db).is_empty());

        // Explicit general.db_dir is exclusive even when empty and never falls through
        // to native/LeonidaSub/db.
        let custom = plugins.join("custom-db");
        fs::write(
            plugins.join("LeonidaSub.toml"),
            "[general]\ndb_dir = 'custom-db'\n",
        )
        .unwrap();
        assert_eq!(db_dir_candidates(&plugins), vec![custom.clone()]);
        assert_eq!(existing_db_dir(&plugins), custom);

        write_source_sqlite(&custom.join("languages/zh-Hans/music.sqlite"));
        assert_eq!(db_dir_candidates(&plugins), vec![custom.clone()]);
        assert_eq!(existing_db_dir(&plugins), custom);
    }

    #[test]
    fn diag_sanitizes_mods_and_game_paths() {
        let dir = tempdir().unwrap();
        let game = dir.path().join("GTA6_SecretGame");
        let mods = game.join("mods_secret");
        fs::create_dir_all(&mods).unwrap();
        let probe_log = mods.join("LeonidaSub.probe.log");
        fs::write(
            &probe_log,
            format!(
                "loaded plugin from {}\ngame root {}\n",
                mods.join("LeonidaSub.asi").display(),
                game.join("game_scarlett_master.exe").display()
            ),
        )
        .unwrap();

        let inst = Installation {
            game: Some(game.clone()),
            mods: mods.clone(),
            kind: RuntimeKind::ViceHook,
            launcher: Some("ViceHook".to_string()),
            hints: Vec::new(),
        };
        let report = build_diagnostic_text(Some(&inst));
        assert!(report.contains("<MODS_DIR>"), "{report}");
        assert!(report.contains("<GAME_DIR>"), "{report}");
        assert!(!report.contains("mods_secret"), "{report}");
        assert!(!report.contains("GTA6_SecretGame"), "{report}");
    }

    #[test]
    fn install_pengvin_copies_nested_bundle_layout_and_rejects_missing_so() {
        let dir = tempdir().unwrap();
        let exe_dir = dir.path().join("bin");
        let mods_dir = dir.path().join("mods");
        let err = install_pengvin_plugin(&mods_dir, Some(&exe_dir)).unwrap_err();
        assert!(err.to_string().contains("libleonidasub_pengvin.so"));

        let nested = exe_dir.join("pengvin").join(PENGVIN_MOD_ID);
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join(PENGVIN_LIBRARY), b"fake-so").unwrap();
        fs::write(exe_dir.join("leonidasub-pack"), b"fake-pack").unwrap();
        fs::write(
            nested.join("mod.toml"),
            "name = \"LeonidaSub\"\nenabled = false\n",
        )
        .unwrap();

        let so_dst = install_pengvin_plugin(&mods_dir, Some(&exe_dir)).unwrap();
        assert_eq!(fs::read(&so_dst).unwrap(), b"fake-so");
        assert!(mods_dir.join(PENGVIN_MOD_ID).join("mod.toml").is_file());
        assert_eq!(
            fs::read(mods_dir.join(PENGVIN_MOD_ID).join("leonidasub-pack")).unwrap(),
            b"fake-pack"
        );
    }

    fn seed_minimal_db(db_dir: &Path) {
        for (rel, sql) in [
            (
                "music/tracks.sqlite",
                "CREATE TABLE tracks (n INTEGER PRIMARY KEY, id TEXT, title TEXT, duration REAL, info TEXT);
                 INSERT INTO tracks VALUES (1, 'm1', 'Song', 10.0, '{}');",
            ),
            (
                "music/subtitles.zh-Hans.sqlite",
                "CREATE TABLE subtitle_cue (audio_id TEXT, a REAL, b REAL, src TEXT, zh TEXT, speaker TEXT);
                 INSERT INTO subtitle_cue VALUES ('m1', 0.0, 2.0, 'Hi', '嗨', NULL);",
            ),
            (
                "radio/tracks.sqlite",
                "CREATE TABLE tracks (n INTEGER PRIMARY KEY, id TEXT, title TEXT, duration REAL, info TEXT);
                 INSERT INTO tracks VALUES (1, 'r1', 'Show', 10.0, '{}');",
            ),
            (
                "radio/subtitles.zh-Hans.sqlite",
                "CREATE TABLE subtitle_cue (audio_id TEXT, a REAL, b REAL, src TEXT, zh TEXT, speaker TEXT);
                 INSERT INTO subtitle_cue VALUES ('r1', 0.0, 2.0, 'Yo', '哟', 'DJ');",
            ),
            (
                "npc/tracks.sqlite",
                "CREATE TABLE tracks (n INTEGER PRIMARY KEY, id TEXT, title TEXT, duration REAL, info TEXT);
                 INSERT INTO tracks VALUES (1, 'n1', 'Ped', 5.0, '{}');",
            ),
            (
                "npc/subtitles.zh-Hans.sqlite",
                "CREATE TABLE subtitle_cue (audio_id TEXT, a REAL, b REAL, src TEXT, zh TEXT, speaker TEXT);
                 INSERT INTO subtitle_cue VALUES ('n1', 0.0, 2.0, 'Hey', '嘿', NULL);",
            ),
            (
                "npc/conversations.json",
                "",
            ),
        ] {
            let p = db_dir.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            if rel.ends_with(".json") {
                fs::write(&p, b"{}").unwrap();
            } else {
                let conn = rusqlite::Connection::open(&p).unwrap();
                conn.execute_batch(sql).unwrap();
            }
        }
    }

    #[test]
    fn install_json_emits_pure_json_stdout_and_routes_verify_to_progress() {
        let dir = tempdir().unwrap();
        let exe_dir = dir.path().join("release");
        let mods_dir = dir.path().join("pengvin-mods");
        fs::create_dir_all(mods_dir.join(".pengvin")).unwrap();
        let nested = exe_dir.join("pengvin").join(PENGVIN_MOD_ID);
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join(PENGVIN_LIBRARY), b"fake-so").unwrap();
        fs::write(
            nested.join("mod.toml"),
            "name = \"LeonidaSub\"\nlibrary = \"libleonidasub_pengvin.so\"\nabi = \"1.8\"\nenabled = false\n",
        )
        .unwrap();

        let db_dir = mods_dir.join("LeonidaSub").join("db");
        seed_minimal_db(&db_dir);

        let mut stdout_buf = Vec::new();
        let progress_lines = std::sync::Mutex::new(Vec::<String>::new());
        let capture = |line: &str| {
            progress_lines.lock().unwrap().push(line.to_string());
        };

        cmd_install_with_io(
            Some(&mods_dir),
            Some(&exe_dir),
            &[],
            false,
            true,
            crate::extract_npc_tracks_sqlite,
            &mut stdout_buf,
            &capture,
        )
        .unwrap();

        let stdout_str = String::from_utf8(stdout_buf).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&stdout_str)
            .unwrap_or_else(|e| panic!("stdout must be pure JSON, got: {stdout_str}\nerr: {e}"));
        assert_eq!(parsed["ok"], serde_json::Value::Bool(true));
        assert_eq!(parsed["kind"], "peng_v_in");
        assert_eq!(parsed["pengvin_enabled"], serde_json::Value::Bool(true));
        assert!(!stdout_str.contains("[verify]"));
        assert!(mods_dir.join(crate::program::RECEIPT).is_file());
        let receipt: serde_json::Value =
            serde_json::from_slice(&fs::read(mods_dir.join(crate::program::RECEIPT)).unwrap())
                .unwrap();
        assert_eq!(receipt["version"], env!("CARGO_PKG_VERSION"));
        assert!(receipt["sha256"]["leonidasub/libleonidasub_pengvin.so"].is_string());

        let captured = progress_lines.lock().unwrap();
        assert!(captured.iter().any(|l| l == "[verify]"), "{captured:?}");
        assert!(
            captured.iter().any(|l| l.starts_with("Verified in ")),
            "{captured:?}"
        );
    }

    #[test]
    fn uninstall_vicehook_default_preserves_user_data_and_purge_removes_it() {
        let dir = tempdir().unwrap();
        let mods = dir.path().join("mods");
        fs::create_dir_all(mods.join("LeonidaSub/db/music")).unwrap();
        fs::create_dir_all(mods.join("LeonidaSub/backup-1")).unwrap();
        fs::write(mods.join("ViceHook.dll"), b"hook").unwrap();
        fs::write(mods.join("ViceHook.ini"), b"[overlay]\nin_frame=1\n").unwrap();
        fs::write(mods.join("other.asi"), b"other-mod").unwrap();
        fs::write(mods.join("LeonidaSub.asi"), b"asi-bin").unwrap();
        fs::write(mods.join("uninstall-leonidasub.bat"), b"@echo off\n").unwrap();
        fs::write(mods.join("LeonidaSub.toml"), b"[general]\n").unwrap();
        fs::write(mods.join("LeonidaSub.probe.log"), b"probe\n").unwrap();
        fs::write(mods.join("LeonidaSub/db/music/tracks.sqlite"), b"db").unwrap();
        fs::write(mods.join("LeonidaSub/backup-1/LeonidaSub.toml"), b"bak").unwrap();

        let files = crate::program::Files::from([(
            "LeonidaSub.asi".to_string(),
            crate::program::digest(&mods.join("LeonidaSub.asi")).unwrap(),
        )]);
        fs::write(
            mods.join(crate::program::RECEIPT),
            crate::program::receipt("1.2.1", &files).unwrap(),
        )
        .unwrap();

        let mut out_buf = Vec::new();
        let res =
            cmd_uninstall_with_io(Some(&mods), None, false, false, false, &mut out_buf).unwrap();
        assert!(res.ok);
        assert!(!mods.join("LeonidaSub.asi").exists());
        assert!(!mods.join("uninstall-leonidasub.bat").exists());
        assert!(!mods.join(crate::program::RECEIPT).exists());
        assert!(mods.join("LeonidaSub.toml").is_file());
        assert!(mods.join("LeonidaSub/db/music/tracks.sqlite").is_file());
        assert!(mods.join("ViceHook.dll").is_file());
        assert!(mods.join("ViceHook.ini").is_file());
        assert!(mods.join("other.asi").is_file());
        assert!(res.preserved.contains(&"LeonidaSub.toml".to_string()));
        assert!(res.preserved.contains(&"LeonidaSub/db".to_string()));

        let mut purge_buf = Vec::new();
        let purged =
            cmd_uninstall_with_io(Some(&mods), None, true, false, false, &mut purge_buf).unwrap();
        assert!(purged.ok);
        assert!(purged.purge);
        assert!(!mods.join("LeonidaSub.toml").exists());
        assert!(!mods.join("LeonidaSub.probe.log").exists());
        assert!(!mods.join("LeonidaSub/db").exists());
        assert!(!mods.join("LeonidaSub/backup-1").exists());
        assert!(!mods.join("LeonidaSub").exists());
        assert!(mods.join("ViceHook.dll").is_file());
        assert!(mods.join("ViceHook.ini").is_file());
        assert!(mods.join("other.asi").is_file());
    }

    #[test]
    fn uninstall_pengvin_removes_mod_and_disables_state_preserving_other_mods() {
        let dir = tempdir().unwrap();
        let mods = dir.path().join("pengvin-mods");
        let mod_dir = mods.join(PENGVIN_MOD_ID);
        let state_dir = mods.join(".pengvin");
        fs::create_dir_all(&mod_dir).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        fs::write(
            state_dir.join("state.toml"),
            "other_mod = true\nleonidasub = true\n",
        )
        .unwrap();
        fs::write(mod_dir.join(PENGVIN_LIBRARY), b"so-bin").unwrap();
        fs::write(mod_dir.join("mod.toml"), b"name = \"LeonidaSub\"\n").unwrap();
        fs::write(mod_dir.join("leonidasub-pack"), b"pack-bin").unwrap();

        let files = crate::program::Files::from([
            (
                format!("{PENGVIN_MOD_ID}/{PENGVIN_LIBRARY}"),
                crate::program::digest(&mod_dir.join(PENGVIN_LIBRARY)).unwrap(),
            ),
            (
                format!("{PENGVIN_MOD_ID}/mod.toml"),
                crate::program::digest(&mod_dir.join("mod.toml")).unwrap(),
            ),
            (
                format!("{PENGVIN_MOD_ID}/leonidasub-pack"),
                crate::program::digest(&mod_dir.join("leonidasub-pack")).unwrap(),
            ),
        ]);
        fs::write(
            mods.join(crate::program::RECEIPT),
            crate::program::receipt("1.2.1", &files).unwrap(),
        )
        .unwrap();

        let mut out_buf = Vec::new();
        let res =
            cmd_uninstall_with_io(Some(&mods), None, false, false, true, &mut out_buf).unwrap();
        assert_eq!(res.kind, RuntimeKind::PengVIn);
        assert!(res.pengvin_disabled);
        assert!(!mod_dir.exists());
        assert!(!mods.join(crate::program::RECEIPT).exists());
        let state = fs::read_to_string(state_dir.join("state.toml")).unwrap();
        assert!(state.contains("other_mod = true"), "{state}");
        assert!(!state.contains("leonidasub"), "{state}");

        let parsed: serde_json::Value =
            serde_json::from_slice(&out_buf).expect("stdout must be valid JSON");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["pengvin_disabled"], true);
    }

    #[test]
    fn uninstall_pure_vise_removes_plugins_asi() {
        let dir = tempdir().unwrap();
        let runner = dir.path().join("VISE-Runner");
        let plugins = runner.join("plugins");
        fs::create_dir_all(&plugins).unwrap();
        fs::write(runner.join(discovery::VISE_CORE), b"vise").unwrap();
        fs::write(plugins.join("LeonidaSub.asi"), b"asi-bin").unwrap();

        let mut out_buf = Vec::new();
        let res =
            cmd_uninstall_with_io(Some(&runner), None, false, false, false, &mut out_buf).unwrap();
        assert_eq!(res.kind, RuntimeKind::VisePure);
        assert!(!plugins.join("LeonidaSub.asi").exists());
        assert!(runner.join(discovery::VISE_CORE).is_file());
    }

    #[test]
    fn uninstall_check_only_does_not_modify_disk() {
        let dir = tempdir().unwrap();
        let mods = dir.path().join("mods");
        fs::create_dir_all(mods.join("LeonidaSub/db")).unwrap();
        fs::write(mods.join("LeonidaSub.asi"), b"asi-bin").unwrap();
        fs::write(mods.join("LeonidaSub.toml"), b"[general]\n").unwrap();

        let mut out_buf = Vec::new();
        let res =
            cmd_uninstall_with_io(Some(&mods), None, true, true, false, &mut out_buf).unwrap();
        assert!(res.check_only);
        assert!(res.removed.contains(&"LeonidaSub.asi".to_string()));
        assert!(res.removed.contains(&"LeonidaSub.toml".to_string()));
        assert!(res.removed.contains(&"LeonidaSub/db".to_string()));
        assert!(mods.join("LeonidaSub.asi").is_file());
        assert!(mods.join("LeonidaSub.toml").is_file());
        assert!(mods.join("LeonidaSub/db").is_dir());
    }

    #[test]
    fn uninstall_receipt_backed_modified_binary_is_preserved_in_custom() {
        let dir = tempdir().unwrap();
        let mods = dir.path().join("mods");
        fs::create_dir_all(&mods).unwrap();
        fs::write(mods.join("LeonidaSub.asi"), b"orig-asi").unwrap();
        fs::write(mods.join("LeonidaSub.example.toml"), b"[general]\n").unwrap();
        let files = crate::program::Files::from([
            (
                "LeonidaSub.asi".to_string(),
                crate::program::digest(&mods.join("LeonidaSub.asi")).unwrap(),
            ),
            (
                "LeonidaSub.example.toml".to_string(),
                crate::program::digest(&mods.join("LeonidaSub.example.toml")).unwrap(),
            ),
        ]);
        fs::write(
            mods.join(crate::program::RECEIPT),
            crate::program::receipt("1.2.1", &files).unwrap(),
        )
        .unwrap();

        // Simulate user modifying LeonidaSub.asi locally.
        fs::write(mods.join("LeonidaSub.asi"), b"custom-asi").unwrap();

        let mut out_buf = Vec::new();
        let res =
            cmd_uninstall_with_io(Some(&mods), None, false, false, false, &mut out_buf).unwrap();
        assert_eq!(res.custom, vec!["LeonidaSub.asi".to_string()]);
        assert_eq!(
            fs::read(mods.join("LeonidaSub.asi")).unwrap(),
            b"custom-asi"
        );
        assert!(!mods.join("LeonidaSub.example.toml").exists());
        assert!(!mods.join(crate::program::RECEIPT).exists());
    }
}
