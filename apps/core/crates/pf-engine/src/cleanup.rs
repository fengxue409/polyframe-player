//! P2.5 缓存清理器（DESIGN §4.6 清理策略）：
//! 播完 TTL / 未播完 LRU / 容量 LRU / 启动孤儿清扫。
//! sweep() 为纯同步函数（now 注入），CacheStore 全部同步 API → 可直接单测。

use std::collections::HashSet;
use std::path::Path;

use super::CacheStore;

const DAY_MS: i64 = 86_400_000;

impl CacheStore {
    /// The task list and the sweeper use the same deadline. Empty failed or
    /// abandoned preparations expire sooner than tasks with cached data.
    pub(crate) fn cleanup_deadlines(
        &self,
        task_id: Option<&str>,
        retain_days: f64,
        unfinished_days: f64,
    ) -> Vec<(String, i64, Option<i64>)> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let Ok(mut statement) = conn.prepare_cached(
            "WITH activity AS (
               SELECT id, status, watched_at, last_played_at,
                      COALESCE(last_played_at, finished_at, CAST(strftime('%s', created_at) AS INTEGER) * 1000) AS active_at
               FROM tasks WHERE (?1 IS NULL OR id = ?1)
             ), retention AS (
               SELECT id, last_played_at,
                      CASE
                        WHEN watched_at IS NOT NULL THEN MAX(watched_at, COALESCE(last_played_at, watched_at)) + ?2
                        WHEN last_played_at IS NULL AND status IN ('pending','probing','failed') AND NOT EXISTS (
                          SELECT 1 FROM segments WHERE task_id = activity.id AND state = 'done'
                        ) THEN active_at + ?3
                        ELSE active_at + ?4
                      END AS deadline
               FROM activity
             ) SELECT id, deadline, last_played_at FROM retention WHERE deadline IS NOT NULL",
        ) else { return Vec::new() };
        let unfinished_ms = (unfinished_days * DAY_MS as f64) as i64;
        statement
            .query_map(rusqlite::params![task_id, super::retain_ms(retain_days), DAY_MS, unfinished_ms], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }
}

/// 清理参数（P2.5 为常量默认值；设置页可配留待后续阶段）
#[derive(Debug, Clone, Copy)]
pub struct CleanupConfig {
    /// 播完 TTL 保留天数（负数 = 永久）
    pub retain_days: f64,
    /// 未播完 LRU 天数
    pub unfinished_days: f64,
    /// 容量上限（字节），超限按最久未播放清理
    pub capacity_bytes: u64,
    /// 「正在播放」保护窗口（最近播放活跃的 ms 窗口）
    pub playing_window_ms: i64,
}

/// 单轮清理报告
#[derive(Debug, Default, Clone)]
pub struct CleanupReport {
    pub deleted_tasks: usize,
    pub deleted_segments: u64,
    pub freed_bytes: u64,
    pub orphan_files: u64,
    pub orphan_bytes: u64,
    /// 被删任务 id（调用方同步内存任务表）
    pub removed_ids: Vec<String>,
}

/// 单轮清理。`protected`：正在下载/播放的任务（容量 LRU 不碰）。
pub fn sweep(
    store: &CacheStore,
    cache_dir: &Path,
    cfg: &CleanupConfig,
    protected: &HashSet<String>,
    now_ms: i64,
) -> CleanupReport {
    let mut report = CleanupReport::default();

    // 1) 清理到期任务，保护在途解析/下载和最近播放。
    for (id, deadline, last_played_at) in store.cleanup_deadlines(None, cfg.retain_days, cfg.unfinished_days) {
        if deadline > now_ms || protected.contains(&id)
            || last_played_at.is_some_and(|at| at >= now_ms - cfg.playing_window_ms) {
            continue;
        }
        let (done, _total, bytes) = store.progress(&id);
        store.delete_task_cascade(&id);
        report.deleted_tasks += 1;
        report.deleted_segments += done;
        report.freed_bytes += bytes;
        report.removed_ids.push(id);
    }

    // 2) 容量 LRU：超限按「最久未播放」优先（正在播放/预取中受保护）
    let mut rows = store.task_bytes_by_activity();
    rows.sort_by_key(|(_, _, activity)| *activity); // 最久未活跃在前
    let total: u64 = rows.iter().map(|(_, b, _)| *b).sum();
    let mut over = total.saturating_sub(cfg.capacity_bytes);
    if over > 0 {
        for (id, bytes, _act) in rows.iter() {
            if over == 0 {
                break;
            }
            if protected.contains(id) || *bytes == 0 {
                continue; // 保护中 / 无缓存可释放
            }
            let (done, _t, _b) = store.progress(id);
            store.delete_task_cascade(id);
            over = over.saturating_sub(*bytes);
            report.deleted_tasks += 1;
            report.deleted_segments += done;
            report.freed_bytes += *bytes;
            report.removed_ids.push(id.clone());
        }
    }

    // 3) 孤儿清扫：缓存目录里无索引记录的 .bin
    let done = store.done_pairs();
    if let Ok(entries) = std::fs::read_dir(cache_dir) {
        for entry in entries.filter_map(|e| e.ok()) {
            let task_dir = entry.path();
            if !task_dir.is_dir() {
                continue;
            }
            let task_id = task_dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let task_exists = store.task_exists(&task_id);
            if let Ok(files) = std::fs::read_dir(&task_dir) {
                for f in files.filter_map(|e| e.ok()) {
                    let p = f.path();
                    if p.extension().map(|e| e != "bin").unwrap_or(true) {
                        // P68：任务已不存在时清理残留临时/部分缓存（.part/.start/.mp*）；
                        // 任务仍存在时 .part 由下载/流式侧管理（部分缓存用于续传），不动
                        if !task_exists {
                            let bytes = f.metadata().map(|m| m.len()).unwrap_or(0);
                            if std::fs::remove_file(&p).is_ok() {
                                report.orphan_files += 1;
                                report.orphan_bytes += bytes;
                            }
                        }
                        continue;
                    }
                    let seq: Option<u64> = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .and_then(|s| s.parse().ok());
                    let indexed = seq
                        .map(|s| done.contains(&(task_id.clone(), s)))
                        .unwrap_or(false);
                    if !indexed {
                        let bytes = f.metadata().map(|m| m.len()).unwrap_or(0);
                        if std::fs::remove_file(&p).is_ok() {
                            report.orphan_files += 1;
                            report.orphan_bytes += bytes;
                        }
                    }
                }
            }
            // 任务目录空且任务已不存在 → 移除空目录
            if !task_exists {
                if let Ok(mut it) = std::fs::read_dir(&task_dir) {
                    if it.next().is_none() {
                        let _ = std::fs::remove_dir(&task_dir);
                    }
                }
            }
        }
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use pf_parser::Segment;
    use std::path::PathBuf;

    fn temp_store(tag: &str) -> (CacheStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("pf-cleanup-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store =
            CacheStore::open(&dir.join("core.db"), dir.join("cache")).expect("open store");
        (store, dir)
    }

    fn seg(seq: u64) -> Segment {
        Segment {
            seq,
            duration: 4.0,
            uri: format!("https://a/{seq}.ts"),
            byterange: None,
            key: None,
        }
    }

    /// 建任务 + done 分片 + 磁盘文件，模拟已缓存内容
    fn seed_task(store: &CacheStore, id: &str, url: &str, seqs: &[u64], bytes_per: u64) {
        store
            .upsert_task(id, url, None, "hls", "ready", false, None, "stream", &crate::iso_from_ms(1_800_000_000_000))
            .unwrap();
        let all: Vec<Segment> = (0..4).map(seg).collect();
        store.upsert_segments(id, &all).unwrap();
        for &s in seqs {
            let p = store.segment_path(id, s);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, vec![0u8; bytes_per as usize]).unwrap();
            store.mark_segment(id, s, "done", Some(bytes_per), Some("p"), 0);
        }
    }

    #[test]
    fn finished_ttl_sweep() {
        let (store, dir) = temp_store("ttl");
        let now: i64 = 1_800_000_000_000;
        // t-exp：播完且已过保留期 → 删（含磁盘文件）
        seed_task(&store, "t-exp", "u1", &[0, 1], 100);
        store.mark_watched("t-exp", now - DAY_MS - 1000).unwrap();
        // t-keep：播完未到期 → 留
        seed_task(&store, "t-keep", "u2", &[0, 1], 100);
        store.mark_watched("t-keep", now).unwrap();
        // t-play：已过期但 10 分钟内播放活跃 → 留
        seed_task(&store, "t-play", "u3", &[0, 1], 100);
        store.mark_watched("t-play", now - DAY_MS - 1000).unwrap();
        store.touch_played("t-play", now - 60_000);

        let report = sweep(
            &store,
            &dir.join("cache"),
            &cfg(),
            &HashSet::new(),
            now,
        );
        assert_eq!(report.deleted_tasks, 1);
        assert_eq!(report.deleted_segments, 2);
        assert_eq!(report.freed_bytes, 200);
        assert_eq!(report.removed_ids, vec!["t-exp".to_string()]);
        assert!(store.find_task_id_by_url("u1").unwrap().is_none());
        assert!(store.find_task_id_by_url("u2").unwrap().is_some());
        assert!(store.find_task_id_by_url("u3").unwrap().is_some());
        assert!(!dir.join("cache").join("t-exp").join("00000000.bin").exists());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn watch_coverage_controls_retention_across_restarts() {
        let (store, dir) = temp_store("watch-progress");
        let now = 1_800_000_000_000;
        seed_task(&store, "seek", "seek-url", &[0], 100);
        seed_task(&store, "resume", "resume-url", &[0], 100);

        // Repeatedly watching only the end is not enough, even after the cache finishes.
        for _ in 0..20 {
            assert!(!store.record_watch_progress("seek", 1_200.0, &[[1_140.0, 1_200.0]], now).unwrap());
        }
        // 91% is enough coverage, but this viewer has not reached the last 5% yet.
        assert!(!store.record_watch_progress("resume", 1_200.0, &[[0.0, 520.0], [510.0, 1_100.0]], now).unwrap());
        assert_eq!(store.cleanup_deadlines(Some("resume"), 1.0, 14.0)[0].1, now + 14 * DAY_MS);
        drop(store);

        let store = CacheStore::open(&dir.join("core.db"), dir.join("cache")).unwrap();
        let finished = now + 60_000;
        // Watching into the end window after resuming qualifies, even if the viewer skips credits.
        assert!(store.record_watch_progress("resume", 1_200.0, &[[1_090.0, 1_155.0]], finished).unwrap());
        assert_eq!(store.cleanup_deadlines(Some("resume"), 1.0, 14.0)[0].1, finished + DAY_MS);
        let replay = finished + 60_000;
        assert!(!store.record_watch_progress("resume", 1_200.0, &[[0.0, 10.0]], replay).unwrap());
        assert_eq!(store.cleanup_deadlines(Some("resume"), 1.0, 14.0)[0].1, replay + DAY_MS);

        let protected = HashSet::from(["resume".to_string()]);
        assert_eq!(sweep(&store, store.cache_dir(), &cfg(), &protected, replay + DAY_MS).deleted_tasks, 0);
        let report = sweep(&store, store.cache_dir(), &cfg(), &HashSet::new(), replay + DAY_MS);
        assert_eq!(report.removed_ids, vec!["resume".to_string()]);
        assert_eq!(report.freed_bytes, 100);
        assert!(store.task_exists("seek"));
        drop(store);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn watch_coverage_rejects_live_and_discarded_timelines() {
        let (store, dir) = temp_store("watch-timeline");
        let now = 1_800_000_000_000;
        seed_task(&store, "vod", "vod-url", &[0], 100);
        store.upsert_task("live", "live-url", None, "hls", "ready", true, None, "stream", &crate::iso_from_ms(now)).unwrap();
        assert!(!store.record_watch_progress("live", 60.0, &[[0.0, 60.0]], now).unwrap());
        assert!(!store.record_watch_progress("vod", f64::INFINITY, &[[0.0, 100.0]], now).unwrap());
        assert!(!store.record_watch_progress("vod", 200.0, &[[0.0, 175.0]], now).unwrap());
        assert!(!store.record_watch_progress("vod", 100.0, &[[95.0, 100.0]], now).unwrap());
        assert!(store.record_watch_progress("vod", 100.0, &[[0.0, 90.0]], now).unwrap());
        drop(store);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn abandoned_preparations_expire_after_one_day() {
        let (store, dir) = temp_store("abandoned");
        let now = 1_800_000_000_000;
        for (id, status, age, has_cache) in [
            ("stale", "probing", DAY_MS, false),
            ("failed", "failed", DAY_MS, false),
            ("fresh", "pending", DAY_MS - 1000, false),
            ("protected", "probing", DAY_MS, false),
            ("paused", "paused", DAY_MS, true),
        ] {
            store.upsert_task(id, id, None, "hls", status, false, None, "stream", &crate::iso_from_ms(now - age)).unwrap();
            if has_cache {
                store.upsert_segments(id, &[seg(0), seg(1)]).unwrap();
                store.mark_segment(id, 0, "done", Some(128), Some("p"), 0);
            }
        }
        assert_eq!(store.cleanup_deadlines(Some("stale"), 1.0, 14.0)[0].1, now);
        assert_eq!(store.cleanup_deadlines(Some("paused"), 1.0, 14.0)[0].1, now + 13 * DAY_MS);
        let report = sweep(&store, &dir.join("cache"), &cfg(), &HashSet::from([String::from("protected")]), now);
        assert_eq!(report.removed_ids.into_iter().collect::<HashSet<_>>(), HashSet::from([String::from("stale"), String::from("failed")]));
        assert!(["fresh", "protected", "paused"].into_iter().all(|id| store.task_exists(id)));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn capacity_lru_sweep() {
        let (store, dir) = temp_store("cap");
        let now: i64 = 1_800_000_000_000;
        // 三任务各 1000B（1 片 × 1000），上限 2500B → 总 3000 超限 500 → 删最久未活跃
        seed_task(&store, "t-old", "u1", &[0], 1000);
        store.touch_played("t-old", now - 10 * 86_400_000);
        seed_task(&store, "t-mid", "u2", &[0], 1000);
        store.touch_played("t-mid", now - 86_400_000);
        seed_task(&store, "t-new", "u3", &[0], 1000);
        store.touch_played("t-new", now - 1000);

        let report = sweep(
            &store,
            &dir.join("cache"),
            &CleanupConfig {
                capacity_bytes: 2500,
                ..cfg()
            },
            &HashSet::new(),
            now,
        );
        assert_eq!(report.deleted_tasks, 1);
        assert_eq!(report.freed_bytes, 1000);
        assert_eq!(report.removed_ids, vec!["t-old".to_string()]);
        assert!(store.find_task_id_by_url("u1").unwrap().is_none());
        assert!(store.find_task_id_by_url("u2").unwrap().is_some());
        assert!(store.find_task_id_by_url("u3").unwrap().is_some());

        // 保护集：再注入超限，t-mid 受保护 → 删次旧的 t-old2
        seed_task(&store, "t-old2", "u4", &[0], 1000);
        store.touch_played("t-old2", now - 10 * 86_400_000);
        let mut prot = HashSet::new();
        prot.insert("t-mid".to_string());
        let report = sweep(
            &store,
            &dir.join("cache"),
            &CleanupConfig {
                capacity_bytes: 2500,
                ..cfg()
            },
            &prot,
            now,
        );
        assert_eq!(report.removed_ids, vec!["t-old2".to_string()]);
        assert!(store.find_task_id_by_url("u2").unwrap().is_some());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn orphan_file_sweep() {
        let (store, dir) = temp_store("orphan");
        let now: i64 = 1_800_000_000_000;
        seed_task(&store, "t1", "u1", &[0], 100);
        // 孤儿：无索引记录的 .bin + 未知任务目录 + .part（不动）
        let cache = dir.join("cache");
        let stray = cache.join("t1").join("00000009.bin");
        std::fs::write(&stray, vec![0u8; 55]).unwrap();
        let part = cache.join("t1").join("00000008.part");
        std::fs::write(&part, vec![0u8; 10]).unwrap();
        let stream_part = cache.join("t1").join("00000007.stream.part");
        std::fs::write(&stream_part, vec![0u8; 6]).unwrap();
        std::fs::create_dir_all(cache.join("ghost")).unwrap();
        std::fs::write(cache.join("ghost").join("00000000.bin"), vec![0u8; 30]).unwrap();
        // P68：已删除任务的残留临时/部分缓存也随目录一起清掉
        std::fs::write(cache.join("ghost").join("00000000.stream.part"), vec![0u8; 7]).unwrap();
        std::fs::write(cache.join("ghost").join("00000000.stream.start"), vec![0u8; 1]).unwrap();
        std::fs::write(cache.join("ghost").join("00000000.mp0.1.part"), vec![0u8; 5]).unwrap();

        let report = sweep(&store, &cache, &cfg(), &HashSet::new(), now);
        assert_eq!(report.orphan_files, 5); // t1 孤儿 bin + ghost 全部残留（含 3 个临时文件）
        assert_eq!(report.orphan_bytes, 98);
        assert!(!stray.exists());
        assert!(part.exists()); // 任务仍在：.part 不归清扫管
        assert!(stream_part.exists()); // 任务仍在：流式部分缓存保留供续传
        assert!(!cache.join("ghost").exists()); // 空目录被移除
        assert!(cache.join("t1").join("00000000.bin").exists()); // 索引内分片保留
        std::fs::remove_dir_all(dir).ok();
    }

    fn cfg() -> CleanupConfig {
        CleanupConfig {
            retain_days: 1.0,
            unfinished_days: 14.0,
            capacity_bytes: 20 * 1024 * 1024 * 1024,
            playing_window_ms: 10 * 60 * 1000,
        }
    }
}
