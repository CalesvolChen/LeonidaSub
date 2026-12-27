//! Optional local map built by leonidasub-pack. Resolve audio IDs once at DB load.
use super::{Connection, FxHashMap, Path, RadioIndex};
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;

pub const FILE_NAME: &str = "recordings.v1.json";
pub const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub struct Recording {
    pub entry_hash: u32,
    pub duration_ms: u32,
    pub audio_id: String,
}

#[derive(Serialize, Deserialize)]
pub struct RecordingMap {
    pub audio_revision: String,
    pub recordings: Vec<Recording>,
}

pub fn revision(conn: &Connection) -> rusqlite::Result<String> {
    conn.query_row(
        "SELECT value FROM meta WHERE key='audio_revision'",
        [],
        |r| r.get(0),
    )
}

pub(super) struct LoadedRecordings {
    pub entries: FxHashMap<u32, (usize, u32)>,
    pub warnings: Vec<String>,
}

pub(super) fn load(dir: &Path, conn: &Connection, index: &RadioIndex) -> Option<LoadedRecordings> {
    let file = File::open(dir.join(FILE_NAME)).ok()?;
    let mut bytes = Vec::new();
    if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()? as u64 > MAX_BYTES {
        return None;
    }
    let map: RecordingMap = serde_json::from_slice(&bytes).ok()?;
    resolve(map, &revision(conn).ok()?, index)
}

fn resolve(map: RecordingMap, revision: &str, index: &RadioIndex) -> Option<LoadedRecordings> {
    if revision.trim().is_empty() || map.audio_revision != revision || map.recordings.is_empty() {
        return None;
    }
    let mut entries: FxHashMap<u32, (usize, u32)> = FxHashMap::default();
    let mut collided_hashes: FxHashSet<u32> = FxHashSet::default();
    let mut warnings = Vec::new();

    for row in map.recordings {
        let Some((i, track)) = index.get_by_audio_id(&row.audio_id) else {
            warnings.push(format!(
                "recordings: skipped unknown audio_id '{}' (entry_hash=0x{:08x})",
                row.audio_id, row.entry_hash
            ));
            continue;
        };
        let ms = row.duration_ms;
        if matches!(row.entry_hash, 0 | u32::MAX)
            || !(1_001..10_800_000).contains(&ms)
            || !track.duration_sec.is_finite()
            || (track.duration_sec * 1000.0 - ms as f32).abs() > 100.0
        {
            warnings.push(format!(
                "recordings: skipped invalid entry for '{}' (entry_hash=0x{:08x}, duration_ms={ms})",
                row.audio_id, row.entry_hash
            ));
            continue;
        }
        if collided_hashes.contains(&row.entry_hash) {
            continue;
        }
        if let Some(&prev) = entries.get(&row.entry_hash) {
            if prev != (i, ms) {
                entries.remove(&row.entry_hash);
                collided_hashes.insert(row.entry_hash);
                warnings.push(format!(
                    "recordings: dropped colliding entry_hash=0x{:08x} for '{}'",
                    row.entry_hash, row.audio_id
                ));
            }
            continue;
        }
        entries.insert(row.entry_hash, (i, ms));
    }
    Some(LoadedRecordings { entries, warnings })
}
