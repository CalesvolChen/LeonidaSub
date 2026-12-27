use super::*;
use crate::anchors::ResolvedAnchors;
use crate::host::mock::LocalTestHost;
use std::path::PathBuf;

#[test]
fn npc_active_slot_after_four_waiting_slots_can_supply_voice() {
    let engine = LiveProbeEngine::new(ResolvedAnchors::default(), PathBuf::new());
    let mut active = vec![0u8; 0x2b0];
    let mut player = vec![0u8; 0xa48];
    player[0xa30..0xa34].copy_from_slice(&0x12345678u32.to_le_bytes());
    player[0xa38..0xa3c].copy_from_slice(&0xe1234567u32.to_le_bytes());
    active[0x1c8..0x1d0].copy_from_slice(&(player.as_ptr() as usize).to_le_bytes());
    active[0x214..0x218].copy_from_slice(&5u32.to_le_bytes());
    active[0x2ac] = 2;
    let entries = Box::new([0, 0, 0, 0, active.as_ptr() as usize]);
    let mut speech = [0u8; 0x60];
    speech[0x10..0x18].copy_from_slice(&(entries.as_ptr() as usize).to_le_bytes());
    speech[0x18..0x1c].copy_from_slice(&[5, 0, 5, 0]);
    speech[0x58] = 2;
    let info = engine.read_active_speech_info(&LocalTestHost::default(), speech.as_ptr() as usize);
    assert!(info.is_some());
}

fn index() -> SubtitleDatabase {
    let mut idx = NpcIndex::default();
    for (name, voice) in [("first", 0x1111_1111), ("second", 0x2222_2222)] {
        let i = idx.tracks.len();
        idx.tracks.push(leonida_db::NpcTrack {
            n: i as i64,
            audio_id: name.into(),
            title: name.into(),
            original_name: name.into(),
            duration_sec: 4.0,
            cue_start: idx.cues_pool.len() as u32,
            cue_len: 2,
        });
        for (a, b, suffix) in [(0.6, 1.0, "A"), (2.0, 3.5, "B")] {
            idx.cues_pool.push(SubtitleCue {
                start_sec: a,
                end_sec: b,
                source: format!("{name}-{suffix}"),
                translated: String::new(),
                speaker: None,
            });
        }
        idx.by_voice_stream.insert((voice, 0x1234567), i);
        idx.by_container_stream.insert((voice, 0x1234567), i);
        idx.by_voice_ctx_var.insert((voice, 0x3456789a, 1), i);
    }
    SubtitleDatabase {
        npc: idx,
        ..Default::default()
    }
}

#[test]
fn nearby_ped_result_reads_game_array_and_excludes_player() {
    let player = Ped { a: 1, b: 2 };
    let nearby = Ped { a: 3, b: 4 };
    let mut array = Box::new([0_u8; 0x28 + 3 * std::mem::size_of::<Ped>()]);
    array[0x10..0x18].copy_from_slice(&3_u64.to_le_bytes());
    for (i, ped) in [player, nearby, Ped::NONE].into_iter().enumerate() {
        let start = 0x28 + i * std::mem::size_of::<Ped>();
        let bytes = unsafe {
            std::slice::from_raw_parts(
                std::ptr::addr_of!(ped).cast::<u8>(),
                std::mem::size_of::<Ped>(),
            )
        };
        array[start..start + bytes.len()].copy_from_slice(bytes);
    }
    assert_eq!(
        decode_nearby_peds(&LocalTestHost::default(), array.as_ptr() as usize, player),
        vec![nearby]
    );

    assert!(decode_nearby_peds(&LocalTestHost::default(), 1, player).is_empty());
    assert!(
        decode_nearby_peds(&LocalTestHost::default(), 0xFFFF_8000_0000_0000, player).is_empty()
    );
    assert!(decode_nearby_peds(
        &LocalTestHost::default(),
        (array.as_ptr() as usize) + 1,
        player
    )
    .is_empty());

    array[0x10..0x18].copy_from_slice(&(u64::MAX).to_le_bytes());
    assert!(
        decode_nearby_peds(&LocalTestHost::default(), array.as_ptr() as usize, player).is_empty()
    );
}

#[test]
fn viewport_clipping_and_entity_id_folding() {
    assert!(in_viewport(0.5, 0.5));
    assert!(in_viewport(-0.05, 1.05));
    assert!(!in_viewport(-0.06, 0.5));
    assert!(!in_viewport(0.5, 1.06));
    assert!(!in_viewport(f32::NAN, 0.5));

    assert_ne!(fold_entity_id(0x0000_0001_0000_0001), 0);
    assert_ne!(
        fold_entity_id(0x0000_0100_1234_5678),
        fold_entity_id(0x0000_0200_1234_5678)
    );
}

fn speaker() -> Speaker {
    Speaker {
        source: Source {
            audio_id: 123,
            speech: 0,
            ped: None,
        },
        playback: None,
        seen: true,
    }
}

fn speech() -> Speech {
    Speech {
        id: Instance {
            active: 1,
            player: 2,
            handle: 3,
            sound: None,
        },
        keys: Keys {
            voice0: 0x1111_1111,
            wave: 0xc1234567,
            context: 0x3456_789a,
            take: 1,
            ..Default::default()
        },
        elapsed_ms: None,
    }
}

fn line<'a>(speaker: &'a Speaker, index: &'a SubtitleDatabase, now: Instant) -> Option<&'a str> {
    speaker.cue(&index.npc, now).map(|cue| cue.source.as_str())
}

#[test]
fn leading_silence_gaps_and_boundaries_follow_the_clock() {
    let idx = index();
    let mut cache = LookupCache::default();
    let mut sp = speaker();
    let mut say = speech();
    let now = Instant::now();
    sp.update(say, &idx, &mut cache, now, |hit| {
        assert!(matches!(hit, Some(Track::Npc("voice+stream", 0))))
    });
    for (millis, expected) in [
        (0, None),
        (300, None),
        (599, None),
        (600, Some("first-A")),
        (1000, None),
        (1999, None),
        (2000, Some("first-B")),
        (3500, None),
    ] {
        assert_eq!(
            line(&sp, &idx, now + Duration::from_millis(millis)),
            expected
        );
    }
    say.id.sound = Some(11);
    for (ms, expected) in [
        (0, None),
        (670, Some("first-A")),
        (1700, None),
        (2400, Some("first-B")),
        (0, None),
    ] {
        say.elapsed_ms = Some(ms);
        sp.update(say, &idx, &mut cache, now, |_| panic!("same lookup"));
        assert_eq!(line(&sp, &idx, now), expected);
    }
}

#[test]
fn changing_keys_retry_negative_results_and_reused_slots_restart_the_clock() {
    let idx = index();
    let mut cache = LookupCache::default();
    let mut sp = speaker();
    let mut say = speech();
    say.keys.voice0 = 0;
    let t = Instant::now();
    sp.update(say, &idx, &mut cache, t, |hit| assert!(hit.is_none()));
    let later = t + Duration::from_millis(750);
    sp.update(say, &idx, &mut cache, later, |_| panic!("cached miss"));
    say.keys.voice1 = 0x1111_1111;
    sp.update(say, &idx, &mut cache, later, |hit| {
        assert!(matches!(hit, Some(Track::Npc("voice+stream", 0))))
    });
    assert_eq!(line(&sp, &idx, later), Some("first-A"));
    say.keys.voice1 = 0;
    sp.update(say, &idx, &mut cache, later, |hit| assert!(hit.is_none()));
    say.keys.container = 0x2222_2222;
    say.elapsed_ms = Some(2220);
    sp.update(say, &idx, &mut cache, later, |hit| {
        assert!(matches!(hit, Some(Track::Npc("container+stream", 1))))
    });
    assert_eq!(line(&sp, &idx, later), Some("second-B"));
    say.elapsed_ms = None;
    say.id.handle += 1;
    sp.update(say, &idx, &mut cache, later, |hit| assert!(hit.is_some()));
    assert_eq!(line(&sp, &idx, later), None);
    assert_eq!(
        line(&sp, &idx, later + Duration::from_millis(640)),
        Some("second-A")
    );
    say.id.sound = Some(123);
    sp.update(say, &idx, &mut cache, later, |_| panic!("same handle"));
    say.id.sound = Some(124);
    let next = later + Duration::from_millis(700);
    sp.update(say, &idx, &mut cache, next, |hit| assert!(hit.is_some()));
    assert_eq!(line(&sp, &idx, next), None);
}

#[test]
fn officer_fallback_needs_live_audio_and_never_replaces_an_exact_npc() {
    let mut db = index();
    let mut sp = speaker();
    let mut cache = LookupCache::default();
    let now = Instant::now();
    let mut say = speech();
    let stream = say.keys.wave & 0x1fff_ffff;
    db.police.loaded = true;
    db.police.by_stream_id.insert(stream, 0);
    db.police.tracks.push(PoliceTrack {
        n: 1,
        title: String::new(),
        id: format!("audio_1000_{stream:08x}"),
        duration_sec: 2.2,
        cues: vec![SubtitleCue {
            source: "Officer".into(),
            translated: String::new(),
            speaker: None,
            start_sec: 0.0,
            end_sec: 2.2,
        }],
        ui_annotation: Some(
            r#"{"category":"police_radio","ui_annotation":{"speaker_role":"officer"}}"#.into(),
        ),
    });
    say.keys.duration_ms = Some(2200);
    say.elapsed_ms = Some(710);
    sp.update(say, &db, &mut cache, now, |hit| {
        assert!(matches!(hit, Some(Track::Npc(_, 0))))
    });
    assert_eq!(line(&sp, &db, now), Some("first-A"));
    say.keys.voice0 = 0;
    for duration in [None, Some(1600)] {
        say.keys.duration_ms = duration;
        sp.update(say, &db, &mut cache, now, |hit| assert!(hit.is_none()));
        assert_eq!(line(&sp, &db, now), None);
    }
    say.keys.duration_ms = Some(2200);
    for (elapsed, expected) in [
        (None, None),
        (Some(0), None),
        (Some(1), Some("Officer")),
        (Some(2199), Some("Officer")),
        (Some(2200), None),
    ] {
        say.elapsed_ms = elapsed;
        sp.update(say, &db, &mut cache, now, |hit| {
            assert!(matches!(hit, Some(Track::Officer(_))))
        });
        assert_eq!(line(&sp, &db, now), expected);
    }
    say.keys.duration_ms = Some(1600);
    say.elapsed_ms = Some(10);
    sp.update(say, &db, &mut cache, now, |hit| assert!(hit.is_none()));
    assert_eq!(line(&sp, &db, now), None);
}

#[test]
fn scanner_claims_registered_speech_even_when_captions_are_filtered() {
    let mut scanner = vec![0u8; 0x5428];
    let mut active = vec![0u8; 0x2b0];
    let mut player = vec![0u8; 0xa48];
    let mut entries = [[active.as_ptr() as usize, 0, 0]];
    put(&mut scanner, 0x53a0, 1u32.to_le_bytes());
    put(&mut scanner, 0x53a4, 1u32.to_le_bytes());
    put(
        &mut scanner,
        0x53a8,
        (entries.as_ptr() as usize).to_le_bytes(),
    );
    put(&mut player, 0x1c8, 88u64.to_le_bytes());
    put(&mut player, 0xa30, 0x11111111u32.to_le_bytes());
    put(&mut player, 0xa38, 0xc1234567u32.to_le_bytes());
    put(&mut active, 0x1c8, (player.as_ptr() as usize).to_le_bytes());
    put(&mut active, 0x214, 5u32.to_le_bytes());
    active[0x2ac] = 2;
    let p = active.as_ptr() as usize;
    let db = index();
    use leonida_core::PoliceCaptionTrigger::*;
    for (mode, trigger) in [
        (ChannelDisplayMode::Off, Always),
        (ChannelDisplayMode::TargetOnly, WantedOnly),
        (ChannelDisplayMode::TargetOnly, Always),
        (ChannelDisplayMode::TargetOnly, Auto),
    ] {
        let mut engine = LiveProbeEngine::new(
            ResolvedAnchors {
                g_police_scanner: Some(scanner.as_ptr() as usize),
                ..Default::default()
            },
            PathBuf::new(),
        );
        let mut cfg = LeonidaConfig::default();
        cfg.police.display = mode;
        cfg.police.caption_trigger = trigger;
        cfg.npc.display = ChannelDisplayMode::TargetOnly;
        assert!(engine.read_speech(&LocalTestHost::default(), p).is_some());
        engine.poll_police_scanner(
            &LocalTestHost::default(),
            Ped::NONE,
            Some(&db),
            &cfg,
            &mut HudSnapshot::default(),
            0.08,
            false,
        );
        assert!(engine.read_speech(&LocalTestHost::default(), p).is_none());
        put(&mut player, 0x1c8, 89u64.to_le_bytes());
        assert!(engine.read_speech(&LocalTestHost::default(), p).is_some());
        put(&mut player, 0x1c8, 88u64.to_le_bytes());
    }
    std::hint::black_box(&mut entries);
}

#[test]
fn no_active_channel_or_no_database_drops_all_speakers() {
    let mut engine = LiveProbeEngine::new(Default::default(), PathBuf::new());
    let db = index();
    let mut cfg = LeonidaConfig::default();
    let mut snapshot = HudSnapshot::default();
    for (mode, max_speakers, db) in [
        (ChannelDisplayMode::Off, 1, Some(&db)),
        (ChannelDisplayMode::TargetOnly, 0, Some(&db)),
        (ChannelDisplayMode::TargetOnly, 1, None),
    ] {
        engine.npc.remember(77, speaker().source);
        engine.npc.last_player_pos = Some(ScrVector3::new(1.0, 1.0, 1.0));
        cfg.npc.display = mode;
        cfg.npc.max_simultaneous = max_speakers;
        engine.poll_ped_speech(
            &LocalTestHost::default(),
            Ped::NONE,
            db,
            &cfg,
            &mut snapshot,
            true,
            false,
        );
        assert!(engine.npc.speakers.is_empty() && engine.npc.last_player_pos.is_none());
        assert!(snapshot.overhead_captions.is_empty());
    }
}

#[test]
fn database_switch_keeps_runtime_identity_but_forgets_all_tracks() {
    let anchors = ResolvedAnchors {
        game_base: 42,
        ..Default::default()
    };
    let mut engine = LiveProbeEngine::new(anchors, PathBuf::new());
    let start = engine.logger.start;
    engine.npc.remember(123, speaker().source);
    engine.active_music = Some((100, "music".into()));
    engine.active_radio = Some((200, "radio".into()));
    engine.last_wanted_level = 4;
    engine.last_slow_poll = Some(Instant::now());
    engine.db_was_ready = true;
    engine.reset_for_database();
    assert_eq!(engine.anchors.game_base, 42);
    assert_eq!(engine.logger.start, start);
    assert!(engine.npc.speakers.is_empty());
    assert!(engine.active_music.is_none() && engine.active_radio.is_none());
    assert_eq!(engine.last_wanted_level, 0);
    assert!(engine.last_slow_poll.is_none() && !engine.db_was_ready);
}

fn put<const N: usize>(buf: &mut [u8], offset: usize, value: [u8; N]) {
    buf[offset..offset + N].copy_from_slice(&value);
}

#[test]
fn only_matching_live_sound_slots_supply_the_clock() {
    let mut player = vec![0u8; 0xa48];
    let mut active = vec![0u8; 0x2b0];
    let mut bucket = vec![0u8; 0x8ad0];
    let mut sound = vec![0u8; 0x260];
    let mut request = [0x01234567u32, 0, 0x00001436];
    let table = [0x130u32, 12, 1];
    let root = bucket.as_ptr() as usize;
    let anchors = ResolvedAnchors {
        g_sound_slot_stride: Some(table.as_ptr() as usize),
        g_sound_pool_buckets_slot: Some((&root as *const usize) as usize),
        vt_speech_sound: Some(0x12345678),
        ..Default::default()
    };
    let engine = LiveProbeEngine::new(anchors, PathBuf::new());
    put(&mut bucket, 0x8aa8, 1u16.to_le_bytes());
    put(&mut bucket, 0x8aae, 1u16.to_le_bytes());
    put(&mut bucket, 0x8ab8, (sound.as_ptr() as usize).to_le_bytes());
    put(
        &mut bucket,
        0x8ac0,
        (request.as_ptr() as usize).to_le_bytes(),
    );
    put(&mut bucket, 0x6208, 88u32.to_le_bytes());
    put(&mut sound, 0, 0x12345678usize.to_le_bytes());
    put(&mut sound, 0x114, 710u32.to_le_bytes());
    put(&mut sound, 0x118, 3600u32.to_le_bytes());
    sound[0xfe] = 2;
    put(&mut player, 0x1c8, 88u64.to_le_bytes());
    put(&mut player, 0xa30, 0x11111111u32.to_le_bytes());
    put(&mut player, 0xa38, 0xc1234567u32.to_le_bytes());
    put(&mut active, 0x1c8, (player.as_ptr() as usize).to_le_bytes());
    put(&mut active, 0x214, 5u32.to_le_bytes());
    active[0x2ac] = 2;
    let p = active.as_ptr() as usize;
    let clip = engine.read_speech(&LocalTestHost::default(), p).unwrap();
    assert_eq!(clip.keys.container, 0x1436);
    assert_eq!(clip.elapsed_ms, Some(710));
    let idx = index();
    let mut cache = LookupCache::default();
    let mut sp = speaker();
    let now = Instant::now();
    sp.update(clip, &idx, &mut cache, now, |hit| {
        assert!(matches!(hit, Some(Track::Npc("voice+stream", 0))))
    });
    assert_eq!(line(&sp, &idx, now), Some("first-A"));
    request[0] = 0x8765_4321;
    assert!(engine.read_speech(&LocalTestHost::default(), p).is_none());
    request[0] = 0xe1234567;
    put(&mut bucket, 0x6208, 89u32.to_le_bytes());
    assert_eq!(
        engine
            .read_speech(&LocalTestHost::default(), p)
            .unwrap()
            .elapsed_ms,
        None
    );
    put(&mut player, 0x1c8, 89u64.to_le_bytes());
    put(&mut sound, 0x114, 0u32.to_le_bytes());
    let replay = engine.read_speech(&LocalTestHost::default(), p).unwrap();
    assert_ne!(replay.id, clip.id);
    sp.update(replay, &idx, &mut cache, now, |hit| assert!(hit.is_some()));
    assert_eq!(line(&sp, &idx, now), None);
    put(&mut bucket, 0x8aa8, 2u16.to_le_bytes());
    put(&mut bucket, 0x620c, 90u32.to_le_bytes());
    let secondary = (1u64 << 32) | 90;
    put(&mut player, 8, secondary.to_le_bytes());
    sound.copy_within(0..0x130, 0x130);
    put(&mut sound, 0x130 + 0x114, 850u32.to_le_bytes());
    for stalled in [0u32, 3600, u32::MAX] {
        put(&mut sound, 0x114, stalled.to_le_bytes());
        let current = engine.read_speech(&LocalTestHost::default(), p).unwrap();
        assert_eq!(current.id.handle, secondary);
        assert_eq!(current.elapsed_ms, Some(850));
        assert_eq!(current.keys.duration_ms, Some(3600));
    }
    active[0x214] = 6;
    assert!(engine.read_speech(&LocalTestHost::default(), p).is_none());
    std::hint::black_box(request);
}

#[test]
fn lookup_cache_stores_positive_and_negative_results_with_bounded_capacity() {
    let idx = index();
    let mut cache = LookupCache::default();
    let hit_key = speech().keys;
    let miss_key = Keys {
        wave: 0xDEAD_BEEF,
        ..Default::default()
    };

    assert!(matches!(
        cache.resolve(hit_key, &idx),
        Some(Track::Npc("voice+stream", 0))
    ));
    assert!(cache.resolve(miss_key, &idx).is_none());
    assert_eq!(cache.entries.len(), 2);

    let empty = SubtitleDatabase::default();
    assert!(matches!(
        cache.resolve(hit_key, &empty),
        Some(Track::Npc("voice+stream", 0))
    ));
    assert!(cache.resolve(miss_key, &empty).is_none());

    for i in 0..MAX_LOOKUP_CACHE_ENTRIES {
        let k = Keys {
            wave: (i as u32) + 1,
            ..Default::default()
        };
        cache.resolve(k, &empty);
    }
    assert!(cache.entries.len() <= MAX_LOOKUP_CACHE_ENTRIES);
}

#[test]
fn los_cache_respects_ttl_and_clear() {
    let mut state = NpcState::default();
    let t0 = Instant::now();
    state.record_los(0x1000, true, t0);
    state.record_los(0x2000, false, t0);

    assert_eq!(state.cached_los(0x1000, t0), Some(true));
    assert_eq!(state.cached_los(0x2000, t0), Some(false));
    assert_eq!(state.cached_los(0x1000, t0 + LOS_CACHE_TTL), None);

    state.clear();
    assert_eq!(state.cached_los(0x1000, t0), None);
}

#[test]
fn per_model_head_bone_cache_distinguishes_skeletons() {
    use std::collections::HashMap;

    struct BoneHost {
        inner: LocalTestHost,
        bones: HashMap<Ped, i32>,
    }

    impl RuntimeHost for BoneHost {
        fn game_base(&self) -> usize {
            self.inner.game_base()
        }
        fn game_version(&self) -> u32 {
            self.inner.game_version()
        }
        fn query_readable_region(&self, addr: usize) -> Option<(usize, usize)> {
            self.inner.query_readable_region(addr)
        }
        unsafe fn read_bytes_raw(&self, addr: usize, dst: &mut [u8]) -> bool {
            self.inner.read_bytes_raw(addr, dst)
        }
        unsafe fn invoke_native(&self, hash: u64, args: &[u64], results: &mut [u64]) -> usize {
            if hash == natives::HASH_GET_ENTITY_BONE_INDEX_BY_NAME
                && args.len() >= 2
                && !results.is_empty()
            {
                let ped = Ped {
                    a: args[0],
                    b: args[1],
                };
                results[0] = self.bones.get(&ped).copied().unwrap_or(-1) as i64 as u64;
                return 1;
            }
            self.inner.invoke_native(hash, args, results)
        }
        unsafe fn call_win64(&self, func_va: usize, args: &[u64]) -> Option<u64> {
            self.inner.call_win64(func_va, args)
        }
    }

    let model_a = [0u8; 16];
    let model_b = [0u8; 16];
    let mut cped_a = [0u8; 0xA0];
    let mut cped_b = [0u8; 0xA0];
    put(&mut cped_a, 0x20, (model_a.as_ptr() as usize).to_le_bytes());
    put(&mut cped_b, 0x20, (model_b.as_ptr() as usize).to_le_bytes());

    let ped_a = Ped { a: 10, b: 1 };
    let ped_b = Ped { a: 20, b: 2 };
    let mut bones = HashMap::new();
    bones.insert(ped_a, 142);
    bones.insert(ped_b, 218);
    let host = BoneHost {
        inner: LocalTestHost::default(),
        bones,
    };

    let mut engine = LiveProbeEngine::new(ResolvedAnchors::default(), PathBuf::new());
    assert_eq!(
        engine.resolve_head_bone_for_ped(&host, cped_a.as_ptr() as usize, Some(ped_a)),
        142
    );
    assert_eq!(
        engine.resolve_head_bone_for_ped(&host, cped_b.as_ptr() as usize, Some(ped_b)),
        218
    );
    // Subsequent lookup with ped=None still hits per-model cache.
    assert_eq!(
        engine.resolve_head_bone_for_ped(&host, cped_a.as_ptr() as usize, None),
        142
    );
    assert_eq!(
        engine.resolve_head_bone_for_ped(&host, cped_b.as_ptr() as usize, None),
        218
    );
}

fn make_skel_data_with_table(num_bones: u16, entries: &[[u32; 2]], count: u32) -> Vec<u8> {
    let mut data = vec![0u8; 0x80];
    put(&mut data, 0x18, (entries.len() as u32).to_le_bytes());
    put(&mut data, 0x1C, count.to_le_bytes());
    put(&mut data, 0x20, (entries.as_ptr() as usize).to_le_bytes());
    put(&mut data, 0x6C, num_bones.to_le_bytes());
    data
}

fn make_skeleton(skel_datas: &[usize], total_bones: u32) -> Vec<u8> {
    let mut skel = vec![0u8; 0x1E0];
    put(&mut skel, 0x14, (skel_datas.len() as i32).to_le_bytes());
    for (i, &ptr) in skel_datas.iter().enumerate() {
        put(&mut skel, 0x18 + i * 8, ptr.to_le_bytes());
    }
    put(&mut skel, 0x1D4, total_bones.to_le_bytes());
    skel
}

#[test]
fn skeleton_hash_table_linear_probe_handles_collision_wraparound_and_large_tables() {
    let host = LocalTestHost::default();
    let head_hash = joaat("SKEL_Head");
    let cap = 8usize;
    let start = (head_hash as usize) & (cap - 1);
    let mut table = [[EMPTY_BONE_ID_SENTINEL, 0u32]; 8];
    // Fill slots from `start` through the end of the table and wrap around past slot 0.
    let mut slot = start;
    let mut count = 0u32;
    loop {
        table[slot] = [0x1000_0000 + count, count];
        count += 1;
        slot = (slot + 1) & (cap - 1);
        if slot == 2 {
            break;
        }
    }
    table[slot] = [head_hash, 53];
    count += 1;

    let skel_data = make_skel_data_with_table(80, &table, count);
    let skel = make_skeleton(&[skel_data.as_ptr() as usize], 80);
    assert_eq!(
        resolve_skeleton_head_bone_index(&host, skel.as_ptr() as usize),
        Some(53)
    );

    // Table larger than INLINE_SKEL_TABLE_CAP (1024 > 512) probes remotely without copying all entries.
    let mut large_table = vec![[EMPTY_BONE_ID_SENTINEL, 0u32]; 1024];
    let large_start = (head_hash as usize) & 1023;
    large_table[large_start] = [0x2000_0001, 1];
    large_table[(large_start + 1) & 1023] = [head_hash, 127];
    let large_data = make_skel_data_with_table(200, &large_table, 2);
    let large_skel = make_skeleton(&[large_data.as_ptr() as usize], 200);
    assert_eq!(
        resolve_skeleton_head_bone_index(&host, large_skel.as_ptr() as usize),
        Some(127)
    );
    std::hint::black_box((&table, &large_table));
}

#[test]
fn multi_segment_skeleton_accumulates_base_bone_index_and_respects_candidate_priority() {
    let host = LocalTestHost::default();
    let mut seg0_table = [[EMPTY_BONE_ID_SENTINEL, 0u32]; 8];
    let ik_head = joaat("IK_Head");
    seg0_table[(ik_head as usize) & 7] = [ik_head, 12];
    let seg0 = make_skel_data_with_table(64, &seg0_table, 1);

    let mut seg1_table = [[EMPTY_BONE_ID_SENTINEL, 0u32]; 8];
    let skel_head = joaat("SKEL_Head");
    seg1_table[(skel_head as usize) & 7] = [skel_head, 19];
    let seg1 = make_skel_data_with_table(40, &seg1_table, 1);

    // Segment 1 has higher-priority SKEL_Head, accumulated with segment 0's 64 bones -> 83.
    let skel = make_skeleton(&[seg0.as_ptr() as usize, seg1.as_ptr() as usize], 104);
    assert_eq!(
        resolve_skeleton_head_bone_index(&host, skel.as_ptr() as usize),
        Some(64 + 19)
    );

    // Without SKEL_Head in segment 1, segment 0's IK_Head is returned.
    seg1_table[(skel_head as usize) & 7] = [EMPTY_BONE_ID_SENTINEL, 0];
    assert_eq!(
        resolve_skeleton_head_bone_index(&host, skel.as_ptr() as usize),
        Some(12)
    );
    std::hint::black_box((&seg0_table, &seg1_table));
}

#[test]
fn skeleton_resolves_16bit_head_tag_0x796e() {
    let host = LocalTestHost::default();
    let mut table = [[EMPTY_BONE_ID_SENTINEL, 0u32]; 16];
    table[(HEAD_BONE_TAG_16BIT as usize) & 15] = [HEAD_BONE_TAG_16BIT, 52];
    let skel_data = make_skel_data_with_table(90, &table, 1);
    let skel = make_skeleton(&[skel_data.as_ptr() as usize], 90);
    assert_eq!(
        resolve_skeleton_head_bone_index(&host, skel.as_ptr() as usize),
        Some(52)
    );
    std::hint::black_box(&table);
}

#[test]
fn skeleton_table_count_zero_supports_single_bone_and_direct_index_mapping() {
    let host = LocalTestHost::default();

    // Single-bone segment (table_count == 0 && num_bones == 1): compares *(u32*)(bones_ptr + 0x1C).
    let mut bone_data = [0u8; 0x30];
    put(&mut bone_data, 0x1C, HEAD_BONE_TAG_16BIT.to_le_bytes());
    let mut single_seg = vec![0u8; 0x80];
    put(
        &mut single_seg,
        0x28,
        (bone_data.as_ptr() as usize).to_le_bytes(),
    );
    put(&mut single_seg, 0x6C, 1u16.to_le_bytes());

    let empty_seg = make_skel_data_with_table(30, &[], 0);
    let skel = make_skeleton(
        &[empty_seg.as_ptr() as usize, single_seg.as_ptr() as usize],
        31,
    );
    assert_eq!(
        resolve_skeleton_head_bone_index(&host, skel.as_ptr() as usize),
        Some(30)
    );

    // Mismatched single-bone ID returns None.
    put(&mut bone_data, 0x1C, 0x1234u32.to_le_bytes());
    assert_eq!(
        resolve_skeleton_head_bone_index(&host, skel.as_ptr() as usize),
        None
    );

    // Direct index mapping branch (table_count == 0 && num_bones > 1): bone_id maps to base_idx + bone_id.
    let direct_seg = make_skel_data_with_table(12, &[], 0);
    let direct_skel = make_skeleton(
        &[empty_seg.as_ptr() as usize, direct_seg.as_ptr() as usize],
        42,
    );
    // empty_seg has 30 bones with table_count == 0, so id=7 hits empty_seg directly at 7.
    assert_eq!(
        lookup_skeleton_bone_candidates(&host, direct_skel.as_ptr() as usize, &[7]),
        Some(7)
    );
    // With a hashed seg0 (30 bones, no match), id=7 maps directly in seg1 to 30 + 7 = 37.
    let hashed_empty = [[EMPTY_BONE_ID_SENTINEL, 0u32]; 4];
    let seg0_hashed = make_skel_data_with_table(30, &hashed_empty, 1);
    let direct_skel2 = make_skeleton(
        &[seg0_hashed.as_ptr() as usize, direct_seg.as_ptr() as usize],
        42,
    );
    assert_eq!(
        lookup_skeleton_bone_candidates(&host, direct_skel2.as_ptr() as usize, &[7]),
        Some(37)
    );
    assert_eq!(
        lookup_skeleton_bone_candidates(&host, direct_skel2.as_ptr() as usize, &[12]),
        None
    );
    std::hint::black_box((&bone_data, &hashed_empty));
}

#[test]
fn malformed_skeleton_headers_return_none_safely() {
    let host = LocalTestHost::default();
    let table = [[0x1111_1111u32, 0u32]; 6];
    let non_pow2 = make_skel_data_with_table(64, &table, 1);
    let skel_non_pow2 = make_skeleton(&[non_pow2.as_ptr() as usize], 64);
    assert_eq!(
        resolve_skeleton_head_bone_index(&host, skel_non_pow2.as_ptr() as usize),
        None
    );

    // Full table with no empty sentinel terminates after table_cap steps without looping forever.
    let full_table = [[0xDEAD_BEEFu32, 1u32]; 8];
    let full_data = make_skel_data_with_table(64, &full_table, 8);
    let skel_full = make_skeleton(&[full_data.as_ptr() as usize], 64);
    assert_eq!(
        resolve_skeleton_head_bone_index(&host, skel_full.as_ptr() as usize),
        None
    );

    // Out-of-bounds num_skel_datas (0, -1, 17).
    let mut bad_count_skel = make_skeleton(&[full_data.as_ptr() as usize], 64);
    for invalid in [0i32, -1, (MAX_SKEL_DATAS as i32) + 1] {
        put(&mut bad_count_skel, 0x14, invalid.to_le_bytes());
        assert_eq!(
            resolve_skeleton_head_bone_index(&host, bad_count_skel.as_ptr() as usize),
            None
        );
    }

    // table_count > table_cap and oversized num_bones.
    let mut bad_data = make_skel_data_with_table(64, &full_table, 9);
    let skel_bad_count = make_skeleton(&[bad_data.as_ptr() as usize], 64);
    assert_eq!(
        resolve_skeleton_head_bone_index(&host, skel_bad_count.as_ptr() as usize),
        None
    );
    put(&mut bad_data, 0x1C, 1u32.to_le_bytes());
    put(&mut bad_data, 0x6C, (MAX_SKEL_BONES + 1).to_le_bytes());
    assert_eq!(
        resolve_skeleton_head_bone_index(&host, skel_bad_count.as_ptr() as usize),
        None
    );
    std::hint::black_box((&table, &full_table));
}

#[test]
fn ped_none_non_player_skeleton_resolves_head_position_purely_from_memory() {
    use std::cell::Cell;

    struct SkelPosHost {
        inner: LocalTestHost,
        fn_get_skel: usize,
        fn_get_bone_pos: usize,
        skel_ptr: usize,
        expected_bone: u32,
        last_queried_bone: Cell<Option<u32>>,
    }

    impl RuntimeHost for SkelPosHost {
        fn game_base(&self) -> usize {
            self.inner.game_base()
        }
        fn game_version(&self) -> u32 {
            self.inner.game_version()
        }
        fn query_readable_region(&self, addr: usize) -> Option<(usize, usize)> {
            self.inner.query_readable_region(addr)
        }
        unsafe fn read_bytes_raw(&self, addr: usize, dst: &mut [u8]) -> bool {
            self.inner.read_bytes_raw(addr, dst)
        }
        unsafe fn invoke_native(&self, hash: u64, _args: &[u64], _results: &mut [u64]) -> usize {
            panic!(
                "unexpected native call 0x{hash:016X} when skeleton memory lookup should succeed"
            );
        }
        unsafe fn call_win64(&self, func_va: usize, args: &[u64]) -> Option<u64> {
            if func_va == self.fn_get_skel {
                return Some(self.skel_ptr as u64);
            }
            if func_va == self.fn_get_bone_pos && args.len() == 3 {
                let bone_idx = args[2] as u32;
                self.last_queried_bone.set(Some(bone_idx));
                let out = args[1] as *mut AlignedVec4;
                if bone_idx == self.expected_bone {
                    *out = AlignedVec4([12.5, 34.0, 5.25, 1.0]);
                } else {
                    *out = AlignedVec4([999.0, 999.0, 999.0, 1.0]);
                }
                return Some(args[1]);
            }
            None
        }
    }

    let mut table = [[EMPTY_BONE_ID_SENTINEL, 0u32]; 16];
    let head_hash = joaat("SKEL_Head");
    table[(head_hash as usize) & 15] = [head_hash, 47];
    let skel_data = make_skel_data_with_table(120, &table, 1);
    let skel = make_skeleton(&[skel_data.as_ptr() as usize], 120);

    // Fake vtable living inside [game_base, game_base + image_size).
    let mut vtable = vec![0u8; 0xC0];
    let fn_get_skel = vtable.as_ptr() as usize + 0x10;
    let fn_get_bone_pos = vtable.as_ptr() as usize + 0x20;
    put(&mut vtable, 0xA8, fn_get_skel.to_le_bytes());

    let model_info = [0u8; 16];
    let mut cped = [0u8; 0xA0];
    put(&mut cped, 0x00, (vtable.as_ptr() as usize).to_le_bytes());
    put(
        &mut cped,
        0x20,
        (model_info.as_ptr() as usize).to_le_bytes(),
    );

    let host = SkelPosHost {
        inner: LocalTestHost::default(),
        fn_get_skel,
        fn_get_bone_pos,
        skel_ptr: skel.as_ptr() as usize,
        expected_bone: 47,
        last_queried_bone: Cell::new(None),
    };

    let anchors = ResolvedAnchors {
        game_base: vtable.as_ptr() as usize,
        image_size: 0x1000,
        fn_get_bone_world_pos: Some(fn_get_bone_pos),
        ..Default::default()
    };
    let mut engine = LiveProbeEngine::new(anchors, PathBuf::new());
    engine.head_bone_idx = Some(VERIFIED_SKEL_HEAD_BONE_IDX as i32);

    let pos = engine.head_position(&host, cped.as_ptr() as usize, None);
    assert_eq!(pos, Some(ScrVector3::new(12.5, 34.0, 5.25)));
    assert_eq!(host.last_queried_bone.get(), Some(47));
    assert_eq!(
        engine
            .npc
            .head_bone_by_model
            .get(&HeadBoneCacheKey::ModelInfo(model_info.as_ptr() as usize)),
        Some(&47)
    );
    std::hint::black_box((&table, &vtable, &model_info));
}

#[test]
fn skel_chain_cache_distinguishes_shared_seg0_and_rebuilds_after_clear() {
    use std::collections::HashMap;

    struct MultiSkelHost {
        inner: LocalTestHost,
        fn_get_skel: usize,
        skel_by_cped: HashMap<usize, usize>,
    }

    impl RuntimeHost for MultiSkelHost {
        fn game_base(&self) -> usize {
            self.inner.game_base()
        }
        fn game_version(&self) -> u32 {
            self.inner.game_version()
        }
        fn query_readable_region(&self, addr: usize) -> Option<(usize, usize)> {
            self.inner.query_readable_region(addr)
        }
        unsafe fn read_bytes_raw(&self, addr: usize, dst: &mut [u8]) -> bool {
            self.inner.read_bytes_raw(addr, dst)
        }
        unsafe fn invoke_native(&self, hash: u64, args: &[u64], results: &mut [u64]) -> usize {
            self.inner.invoke_native(hash, args, results)
        }
        unsafe fn call_win64(&self, func_va: usize, args: &[u64]) -> Option<u64> {
            if func_va == self.fn_get_skel && !args.is_empty() {
                return self
                    .skel_by_cped
                    .get(&(args[0] as usize))
                    .map(|&p| p as u64);
            }
            None
        }
    }

    let head_hash = joaat("SKEL_Head");
    let seg0_table = [[EMPTY_BONE_ID_SENTINEL, 0u32]; 8];
    let seg0 = make_skel_data_with_table(64, &seg0_table, 1);

    let mut seg1_a_table = [[EMPTY_BONE_ID_SENTINEL, 0u32]; 8];
    seg1_a_table[(head_hash as usize) & 7] = [head_hash, 11];
    let seg1_a = make_skel_data_with_table(40, &seg1_a_table, 1);

    let mut seg1_b_table = [[EMPTY_BONE_ID_SENTINEL, 0u32]; 8];
    seg1_b_table[(head_hash as usize) & 7] = [head_hash, 27];
    let seg1_b = make_skel_data_with_table(40, &seg1_b_table, 1);

    let skel_a = make_skeleton(&[seg0.as_ptr() as usize, seg1_a.as_ptr() as usize], 104);
    let skel_b = make_skeleton(&[seg0.as_ptr() as usize, seg1_b.as_ptr() as usize], 104);

    let mut vtable = vec![0u8; 0xC0];
    let fn_get_skel = vtable.as_ptr() as usize + 0x10;
    put(&mut vtable, 0xA8, fn_get_skel.to_le_bytes());

    let mut cped_a = [0u8; 0xA0];
    let mut cped_b = [0u8; 0xA0];
    put(&mut cped_a, 0x00, (vtable.as_ptr() as usize).to_le_bytes());
    put(&mut cped_b, 0x00, (vtable.as_ptr() as usize).to_le_bytes());

    let mut skel_by_cped = HashMap::new();
    skel_by_cped.insert(cped_a.as_ptr() as usize, skel_a.as_ptr() as usize);
    skel_by_cped.insert(cped_b.as_ptr() as usize, skel_b.as_ptr() as usize);
    let host = MultiSkelHost {
        inner: LocalTestHost::default(),
        fn_get_skel,
        skel_by_cped,
    };

    let anchors = ResolvedAnchors {
        game_base: vtable.as_ptr() as usize,
        image_size: 0x1000,
        ..Default::default()
    };
    let mut engine = LiveProbeEngine::new(anchors, PathBuf::new());

    assert_eq!(
        engine.resolve_head_bone_for_ped(&host, cped_a.as_ptr() as usize, None),
        64 + 11
    );
    assert_eq!(
        engine.resolve_head_bone_for_ped(&host, cped_b.as_ptr() as usize, None),
        64 + 27
    );
    assert_eq!(engine.npc.head_bone_by_model.len(), 2);
    assert!(engine
        .npc
        .head_bone_by_model
        .keys()
        .all(|k| matches!(k, HeadBoneCacheKey::SkelChain(_))));

    // Mutate seg1_a in place: before clear(), cached value is returned.
    seg1_a_table[(head_hash as usize) & 7] = [head_hash, 33];
    assert_eq!(
        engine.resolve_head_bone_for_ped(&host, cped_a.as_ptr() as usize, None),
        64 + 11
    );

    // After clear(), cache is purged and rebuilt with updated skeleton data.
    engine.npc.clear();
    assert!(engine.npc.head_bone_by_model.is_empty());
    assert_eq!(
        engine.resolve_head_bone_for_ped(&host, cped_a.as_ptr() as usize, None),
        64 + 33
    );
    assert_eq!(
        engine.resolve_head_bone_for_ped(&host, cped_b.as_ptr() as usize, None),
        64 + 27
    );
    assert_eq!(engine.npc.head_bone_by_model.len(), 2);
    std::hint::black_box((&seg0_table, &seg1_a_table, &seg1_b_table, &vtable));
}

#[test]
fn get_cped_skeleton_rejects_vtable_slot_past_image_end_or_overflow() {
    let host = LocalTestHost::default();
    let mut vtable = vec![0u8; 0xC0];
    let fn_get_skel = vtable.as_ptr() as usize + 0x10;
    put(&mut vtable, 0xA8, fn_get_skel.to_le_bytes());

    let mut cped = [0u8; 0x20];
    put(&mut cped, 0x00, (vtable.as_ptr() as usize).to_le_bytes());

    // image_size stops at 0xAC: vtable is in-range, but vtable + 0xA8 + 8 exceeds image_end.
    let engine_short = LiveProbeEngine::new(
        ResolvedAnchors {
            game_base: vtable.as_ptr() as usize,
            image_size: 0xAC,
            ..Default::default()
        },
        PathBuf::new(),
    );
    assert_eq!(
        unsafe { engine_short.get_cped_skeleton(&host, cped.as_ptr() as usize) },
        None
    );

    // vtable near usize::MAX would overflow vtable + 0xA8 without checked_add.
    put(&mut cped, 0x00, (usize::MAX - 0x40).to_le_bytes());
    let engine_overflow = LiveProbeEngine::new(
        ResolvedAnchors {
            game_base: 0x1000,
            image_size: usize::MAX,
            ..Default::default()
        },
        PathBuf::new(),
    );
    assert_eq!(
        unsafe { engine_overflow.get_cped_skeleton(&host, cped.as_ptr() as usize) },
        None
    );
    std::hint::black_box(&vtable);
}
