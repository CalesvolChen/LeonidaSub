//! Background auto-update runner and leftover cleanup for the Linux PengVIn plugin.

use leonida_core::config::AutoUpdateMode;
use leonida_core::updater_protocol::{parse_update_output, ParsedUpdate};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const STARTUP_DELAY: Duration = Duration::from_secs(3);
#[cfg(unix)]
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    Updated { latest: Option<String> },
    UpdateAvailable { latest: Option<String> },
    UpToDate,
    Unavailable,
    Failed(String),
}

pub struct UpdaterTask {
    rx: Receiver<UpdateOutcome>,
    handle: Option<JoinHandle<()>>,
    manual: Arc<AtomicBool>,
}

impl UpdaterTask {
    pub fn is_manual(&self) -> bool {
        self.manual.load(Ordering::Acquire)
    }

    pub fn promote_to_manual(&self) {
        self.manual.store(true, Ordering::Release);
    }

    pub fn try_recv(&self) -> Option<UpdateOutcome> {
        self.rx.try_recv().ok()
    }

    pub fn join(mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub fn spawn_cleanup_old_files(plugin_dir: PathBuf, mods_dir: PathBuf) -> JoinHandle<()> {
    thread::spawn(move || {
        cleanup_old_in_dir(&plugin_dir);
        if mods_dir != plugin_dir {
            cleanup_old_in_dir(&mods_dir);
        }
    })
}

fn cleanup_old_in_dir(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.contains(".old_")
            && fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file())
        {
            let _ = fs::remove_file(&path);
        }
    }
}

pub fn resolve_mods_dir(plugin_dir: &Path) -> PathBuf {
    if let Some(parent) = plugin_dir.parent() {
        if !parent.as_os_str().is_empty() {
            return parent.to_path_buf();
        }
    }
    plugin_dir.to_path_buf()
}

pub fn find_updater_binary(
    plugin_dir: &Path,
    mods_dir: &Path,
    allow_path: bool,
) -> Option<PathBuf> {
    let candidates = [
        plugin_dir.join("leonidasub-pack"),
        mods_dir.join("leonidasub-pack"),
    ];
    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    if let Some(home) = std::env::var_os("HOME") {
        let local_bin = PathBuf::from(home)
            .join(".local")
            .join("bin")
            .join("leonidasub-pack");
        if local_bin.is_file() {
            return Some(local_bin);
        }
    }

    if allow_path {
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join("leonidasub-pack");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

pub fn spawn_update(
    plugin_dir: PathBuf,
    mods_dir: PathBuf,
    mode: AutoUpdateMode,
    manual: bool,
    stop_flag: Arc<AtomicBool>,
) -> UpdaterTask {
    let (tx, rx) = mpsc::channel();
    let manual_flag = Arc::new(AtomicBool::new(manual));
    let manual_bg = Arc::clone(&manual_flag);
    let handle = thread::spawn(move || {
        if !manual_bg.load(Ordering::Acquire) {
            let delay_until = Instant::now() + STARTUP_DELAY;
            while Instant::now() < delay_until {
                if stop_flag.load(Ordering::Acquire) {
                    return;
                }
                if manual_bg.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(POLL_INTERVAL);
            }
        }
        if stop_flag.load(Ordering::Acquire) {
            return;
        }
        let is_manual = manual_bg.load(Ordering::Acquire);
        let Some(bin) = find_updater_binary(&plugin_dir, &mods_dir, is_manual) else {
            let _ = tx.send(UpdateOutcome::Unavailable);
            return;
        };

        let outcome = run_update_command(&bin, &mods_dir, mode, is_manual, &stop_flag);
        if !stop_flag.load(Ordering::Acquire) {
            let _ = tx.send(outcome);
        }
    });

    UpdaterTask {
        rx,
        handle: Some(handle),
        manual: manual_flag,
    }
}

#[cfg(unix)]
fn send_sigterm(pid: u32) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGTERM: i32 = 15;
    if let Ok(pid) = i32::try_from(pid) {
        if pid > 0 {
            unsafe {
                let _ = kill(pid, SIGTERM);
            }
        }
    }
}

fn terminate_gracefully(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        send_sigterm(child.id());

        let grace_until = Instant::now() + SHUTDOWN_GRACE;
        while Instant::now() < grace_until {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) => thread::sleep(POLL_INTERVAL),
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn run_update_command(
    bin: &Path,
    mods_dir: &Path,
    mode: AutoUpdateMode,
    manual: bool,
    stop_flag: &AtomicBool,
) -> UpdateOutcome {
    let mut cmd = Command::new(bin);
    cmd.arg("update").arg(mods_dir);
    if mode == AutoUpdateMode::NotifyOnly {
        cmd.arg("--check");
    }
    if manual {
        cmd.arg("--force");
    } else {
        cmd.arg("--auto");
    }
    cmd.arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return UpdateOutcome::Failed(e.to_string()),
    };

    let stdout_reader = child.stdout.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });

    let join_readers = |out: Option<JoinHandle<Vec<u8>>>, err: Option<JoinHandle<Vec<u8>>>| {
        if let Some(h) = out {
            let _ = h.join();
        }
        if let Some(h) = err {
            let _ = h.join();
        }
    };

    let deadline = Instant::now() + UPDATE_TIMEOUT;
    let status = loop {
        if stop_flag.load(Ordering::Acquire) {
            terminate_gracefully(&mut child);
            join_readers(stdout_reader, stderr_reader);
            return UpdateOutcome::Failed("shutdown".to_owned());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    terminate_gracefully(&mut child);
                    join_readers(stdout_reader, stderr_reader);
                    return UpdateOutcome::Failed("timeout".to_owned());
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                join_readers(stdout_reader, stderr_reader);
                return UpdateOutcome::Failed(e.to_string());
            }
        }
    };

    let stdout_bytes = stdout_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        let stderr_trimmed = stderr.trim();
        if !stderr_trimmed.is_empty() {
            return UpdateOutcome::Failed(stderr_trimmed.to_owned());
        }
    }
    parse_update_json(&stdout, status.success())
}

pub fn parse_update_json(raw: &str, exit_ok: bool) -> UpdateOutcome {
    match parse_update_output(raw, exit_ok) {
        ParsedUpdate::Updated { latest } => UpdateOutcome::Updated { latest },
        ParsedUpdate::UpdateAvailable { latest } => UpdateOutcome::UpdateAvailable { latest },
        ParsedUpdate::UpToDate => UpdateOutcome::UpToDate,
        ParsedUpdate::Failed(err) => UpdateOutcome::Failed(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_update_json_statuses() {
        assert_eq!(
            parse_update_json(r#"{"status":"updated","latest":"v1.2.3"}"#, true),
            UpdateOutcome::Updated {
                latest: Some("v1.2.3".to_owned())
            }
        );
        assert_eq!(
            parse_update_json(
                r#"{"status": "update_available", "latest": "v2.0.0"}"#,
                true
            ),
            UpdateOutcome::UpdateAvailable {
                latest: Some("v2.0.0".to_owned())
            }
        );
        assert_eq!(
            parse_update_json(r#"{"status":"up_to_date"}"#, true),
            UpdateOutcome::UpToDate
        );
        assert_eq!(
            parse_update_json(r#"{"status":"throttled"}"#, true),
            UpdateOutcome::UpToDate
        );
        assert_eq!(
            parse_update_json(r#"{"status":"skipped"}"#, true),
            UpdateOutcome::UpToDate
        );
        assert_eq!(
            parse_update_json(r#"{"status":"error"}"#, false),
            UpdateOutcome::Failed("unexpected updater status: error".to_owned())
        );
    }

    #[test]
    fn cleanup_removes_only_old_marker_files() {
        let dir = std::env::temp_dir().join("leonidasub_pengvin_cleanup_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let old_file = dir.join("libleonidasub_pengvin.so.old_123");
        let keep_file = dir.join("libleonidasub_pengvin.so");
        let old_dir = dir.join("backup.old_dir");
        fs::write(&old_file, b"old").unwrap();
        fs::write(&keep_file, b"keep").unwrap();
        fs::create_dir_all(&old_dir).unwrap();

        cleanup_old_in_dir(&dir);
        assert!(!old_file.exists());
        assert!(keep_file.exists());
        assert!(old_dir.is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manual_promotion_and_path_lookup_boundary() {
        let dir =
            std::env::temp_dir().join(format!("leonidasub_pengvin_upd_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let stop = Arc::new(AtomicBool::new(true));
        let task = spawn_update(
            dir.clone(),
            dir.clone(),
            AutoUpdateMode::Auto,
            false,
            Arc::clone(&stop),
        );
        assert!(!task.is_manual());
        task.promote_to_manual();
        assert!(task.is_manual());
        task.join();

        let local_bin = dir.join("leonidasub-pack");
        fs::write(&local_bin, b"").unwrap();
        assert_eq!(find_updater_binary(&dir, &dir, false), Some(local_bin));
        let _ = fs::remove_dir_all(&dir);
    }
}
