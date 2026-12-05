use serde::{Deserialize, Serialize};

use super::CacheStore;

const MAX_RANGES: usize = 512;

#[derive(Default, Deserialize, Serialize)]
struct Coverage {
    duration_ms: u64,
    ranges: Vec<[u64; 2]>,
}

impl Coverage {
    fn add(&mut self, duration_ms: u64, ranges: impl IntoIterator<Item = [u64; 2]>) {
        let tolerance = (duration_ms / 50).clamp(1_000, 5_000);
        if self.duration_ms.abs_diff(duration_ms) > tolerance {
            self.ranges.clear();
            self.duration_ms = duration_ms;
        }
        self.duration_ms = self.duration_ms.max(duration_ms);
        self.ranges.extend(ranges);
        self.ranges.sort_unstable();
        let mut merged: Vec<[u64; 2]> = Vec::new();
        for [start, end] in self.ranges.drain(..) {
            if let Some(last) = merged.last_mut().filter(|last| start <= last[1]) {
                last[1] = last[1].max(end);
            } else {
                merged.push([start, end]);
            }
        }
        if merged.len() > MAX_RANGES {
            merged.sort_unstable_by_key(|[start, end]| std::cmp::Reverse(end - start));
            merged.truncate(MAX_RANGES);
            merged.sort_unstable();
        }
        self.ranges = merged;
    }

    fn completed(&self) -> bool {
        let watched: u64 = self.ranges.iter().map(|[start, end]| end - start).sum();
        let tail_ms = (self.duration_ms / 20).min(90_000);
        watched * 10 >= self.duration_ms * 9
            && self
                .ranges
                .last()
                .is_some_and(|range| range[1] >= self.duration_ms - tail_ms)
    }
}

impl CacheStore {
    /// Merge time ranges the decoder actually played, across playback sessions.
    /// Returns true only when the task first moves to completed retention.
    pub(crate) fn record_watch_progress(
        &self,
        task_id: &str,
        duration: f64,
        ranges: &[[f64; 2]],
        now_ms: i64,
    ) -> Result<bool, String> {
        if !duration.is_finite() || duration <= 0.0 || duration > 7.0 * 86_400.0 {
            return Ok(false);
        }
        let duration_ms = (duration * 1000.0).round() as u64;
        let spans: Vec<_> = ranges
            .iter()
            .take(MAX_RANGES)
            .filter_map(|&[start, end]| {
                if !start.is_finite() || !end.is_finite() {
                    return None;
                }
                let start = (start.clamp(0.0, duration) * 1000.0).round() as u64;
                let end = (end.clamp(0.0, duration) * 1000.0).round() as u64;
                (end > start).then_some([start, end])
            })
            .collect();
        if spans.is_empty() {
            return Ok(false);
        }

        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let (live, watched_at, saved) = conn
            .query_row(
                "SELECT live, watched_at, watch_coverage FROM tasks WHERE id=?1",
                [task_id],
                |row| {
                    Ok((
                        row.get::<_, bool>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .map_err(|err| err.to_string())?;
        if live {
            return Ok(false);
        }

        let mut completed = false;
        let mut coverage = None;
        if watched_at.is_none() {
            let mut watched: Coverage = saved
                .as_deref()
                .and_then(|value| serde_json::from_str(value).ok())
                .unwrap_or_default();
            watched.add(duration_ms, spans);
            completed = watched.completed();
            if !completed {
                coverage = Some(serde_json::to_string(&watched).map_err(|err| err.to_string())?);
            }
        }
        conn.execute(
            "UPDATE tasks SET watch_coverage=?2, watched_at=COALESCE(watched_at, ?3),
                      last_played_at=MAX(COALESCE(last_played_at, 0), ?4) WHERE id=?1",
            rusqlite::params![task_id, coverage, completed.then_some(now_ms), now_ms],
        )
        .map_err(|err| err.to_string())?;
        Ok(completed)
    }
}
