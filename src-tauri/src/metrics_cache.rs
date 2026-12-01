//! Serialized, durable incremental metrics history. All filesystem and JSON work
//! runs on blocking workers; the WebView sends only newly collected samples.
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

const DAY_MS: i64 = 86_400_000;
const RETENTION_MS: i64 = 730 * DAY_MS;
const CHECKPOINT_BYTES: u64 = 8 * 1024 * 1024;
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(6 * 3600);
const BACKUP_KEEP: usize = 7;
const THIN_HISTORY_POINTS: usize = 500;

type Histories = HashMap<String, BTreeMap<i64, Value>>;
static STORE: OnceLock<Arc<Mutex<Option<MetricsCache>>>> = OnceLock::new();

pub(crate) fn timestamp_ms(point: &Value) -> Option<i64> {
    let ts = point.get("timestamp")?;
    if let Some(n) = ts.as_i64() {
        return Some(if n.abs() < 10_000_000_000 {
            n.saturating_mul(1000)
        } else {
            n
        });
    }
    ts.as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis())
}

pub(crate) fn prefer_point(existing: &Value, incoming: &Value) -> bool {
    // An old/raw monitor backfill must not erase an aggregate's event summary.
    let old_events = existing.get("offlineEvents").and_then(Value::as_u64);
    let new_events = incoming.get("offlineEvents").and_then(Value::as_u64);
    match (old_events, new_events) {
        (Some(old), Some(new)) => new > old,
        (None, Some(_)) => true,
        _ => false,
    }
}

pub(crate) struct MetricsCache {
    path: PathBuf,
    histories: Histories,
    journal_bytes: u64,
    sequence: u64,
    checkpoint_at: Instant,
    backup_day: String,
    pub warnings: Vec<String>,
}

impl MetricsCache {
    pub(crate) fn open(path: PathBuf) -> Result<Self, String> {
        let mut cache = Self {
            path,
            histories: HashMap::new(),
            journal_bytes: 0,
            sequence: 0,
            checkpoint_at: Instant::now(),
            backup_day: String::new(),
            warnings: Vec::new(),
        };
        let baseline = match fs::read(&cache.path) {
            Ok(raw) => match serde_json::from_slice::<Value>(&raw) {
                Ok(value) if value.is_object() => value,
                _ => {
                    let quarantine = cache.path.with_file_name(format!(
                        "metrics-cache.corrupt-{}.json",
                        uuid::Uuid::new_v4()
                    ));
                    fs::rename(&cache.path, &quarantine).map_err(|e| e.to_string())?;
                    cache.warnings.push(format!("metrics cache was corrupt; preserved at {} and restored the latest available backup", quarantine.display()));
                    cache.latest_backup().unwrap_or_else(|| json!({}))
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                cache.latest_backup().unwrap_or_else(|| json!({}))
            }
            Err(e) => return Err(e.to_string()),
        };
        cache.sequence = baseline
            .get("__nodenetCheckpoint")
            .and_then(|v| v.get("sequence"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let checkpoint_sequence = cache.sequence;
        cache.merge(baseline);
        let journal_path = cache.journal_path();
        if let Ok(file) = File::open(&journal_path) {
            let raw = fs::read(&journal_path).map_err(|e| e.to_string())?;
            let mut valid_end = 0usize;
            let mut offset = 0usize;
            for line in BufReader::new(file).split(b'\n') {
                let line = line.map_err(|e| e.to_string())?;
                let terminated = raw.get(offset + line.len()) == Some(&b'\n');
                offset += line.len() + usize::from(terminated);
                if line.is_empty() {
                    valid_end = offset;
                    continue;
                }
                match serde_json::from_slice::<Value>(&line) {
                    Ok(record) if record.is_object() => {
                        let sequence = record.get("sequence").and_then(Value::as_u64).unwrap_or(0);
                        if sequence <= checkpoint_sequence {
                            valid_end = offset;
                            continue;
                        }
                        cache.sequence = cache.sequence.max(sequence);
                        if let Some(id) = record.get("removeServer").and_then(Value::as_str) {
                            cache.histories.remove(id);
                        } else if let Some(points) = record.get("append") {
                            cache.merge(points.clone());
                        }
                        valid_end = offset;
                    }
                    _ => {
                        // Preserve the damaged tail before truncating it. Future appends
                        // must not become glued to a partial record after a crash.
                        let tail = journal_path
                            .with_extension(format!("corrupt-{}", uuid::Uuid::new_v4()));
                        fs::write(&tail, &raw[valid_end..]).map_err(|e| e.to_string())?;
                        OpenOptions::new()
                            .write(true)
                            .open(&journal_path)
                            .and_then(|f| {
                                f.set_len(valid_end as u64)?;
                                f.sync_all()
                            })
                            .map_err(|e| e.to_string())?;
                        cache.warnings.push(format!(
                            "metrics journal damaged tail preserved at {}",
                            tail.display()
                        ));
                        break;
                    }
                }
            }
            // A valid final JSON record without a newline is made append-safe.
            if valid_end == raw.len() && raw.last().is_some_and(|c| *c != b'\n') {
                let mut file = OpenOptions::new()
                    .append(true)
                    .open(&journal_path)
                    .map_err(|e| e.to_string())?;
                file.write_all(b"\n")
                    .and_then(|_| file.sync_all())
                    .map_err(|e| e.to_string())?;
            }
            cache.journal_bytes = fs::metadata(&journal_path).map(|m| m.len()).unwrap_or(0);
        }
        cache.prune(chrono::Utc::now().timestamp_millis());
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        if cache.path.exists()
            && cache
                .backup_dir()
                .join(format!("metrics-cache-{today}.json"))
                .exists()
        {
            cache.backup_day = today;
        }
        Ok(cache)
    }

    fn journal_path(&self) -> PathBuf {
        self.path.with_extension("journal.jsonl")
    }
    fn backup_dir(&self) -> PathBuf {
        self.path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("metrics-backups")
    }

    fn latest_backup(&self) -> Option<Value> {
        let mut backups = self.backups();
        backups.sort();
        backups.into_iter().rev().find_map(|path| {
            fs::read(path)
                .ok()
                .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
                .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()))
        })
    }

    fn backups(&self) -> Vec<PathBuf> {
        fs::read_dir(self.backup_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with("metrics-cache-") && name.ends_with(".json")
            })
            .map(|entry| entry.path())
            .collect()
    }

    fn merge(&mut self, payload: Value) {
        let Value::Object(object) = payload else {
            return;
        };
        for (id, points) in object {
            let Value::Array(points) = points else {
                continue;
            };
            let history = self.histories.entry(id).or_default();
            for point in points {
                let Some(ts) = timestamp_ms(&point) else {
                    continue;
                };
                match history.entry(ts) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(point);
                    }
                    std::collections::btree_map::Entry::Occupied(mut entry) => {
                        if prefer_point(entry.get(), &point) {
                            entry.insert(point);
                        }
                    }
                }
            }
        }
    }

    fn prune(&mut self, now: i64) {
        let cutoff = now - RETENTION_MS;
        for points in self.histories.values_mut() {
            while points
                .first_key_value()
                .is_some_and(|(ts, point)| aggregate_endpoint(*ts, point) < cutoff)
            {
                points.pop_first();
            }
        }
    }

    pub(crate) fn snapshot(&self, since: Option<&HashMap<String, i64>>) -> Value {
        Value::Object(
            self.histories
                .iter()
                .filter_map(|(id, points)| {
                    let values: Vec<Value> = if let Some(since) = since {
                        let cutoff = *since.get(id).unwrap_or(&0);
                        // A checkpoint may floor a newly collected sample into a
                        // bucket beginning before the client's cursor. Include
                        // the bucket spanning that cursor, then the newer keys.
                        let spanning = points
                            .range(..=cutoff)
                            .next_back()
                            .filter(|(ts, point)| aggregate_endpoint(**ts, point) > cutoff);
                        spanning
                            .into_iter()
                            .chain(points.range((
                                std::ops::Bound::Excluded(cutoff),
                                std::ops::Bound::Unbounded,
                            )))
                            .map(|(_, p)| p.clone())
                            .collect()
                    } else {
                        points.values().cloned().collect()
                    };
                    if since.is_some() && values.is_empty() {
                        None
                    } else {
                        Some((id.clone(), Value::Array(values)))
                    }
                })
                .collect(),
        )
    }

    pub(crate) fn timestamps(&self) -> HashMap<String, i64> {
        self.histories
            .iter()
            .map(|(id, points)| {
                (
                    id.clone(),
                    if points.len() < THIN_HISTORY_POINTS
                        && !points.values().any(|p| {
                            p.get("offlineEvents").is_some() || p.get("aggregation").is_some()
                        })
                    {
                        0
                    } else {
                        points.last_key_value().map(|(ts, _)| *ts).unwrap_or(0)
                    },
                )
            })
            .collect()
    }

    pub(crate) fn has_points(&self) -> bool {
        self.histories.values().any(|h| !h.is_empty())
    }

    pub(crate) fn append(&mut self, payload: Value) -> Result<bool, String> {
        let mut accepted = Map::new();
        let cutoff = chrono::Utc::now().timestamp_millis() - RETENTION_MS;
        let Value::Object(object) = payload else {
            return Err("metrics cache must be an object".into());
        };
        for (id, points) in object {
            let Some(points) = points.as_array() else {
                continue;
            };
            let existing = self.histories.get(&id);
            let fresh: Vec<_> = points
                .iter()
                .filter(|p| {
                    timestamp_ms(p).is_some_and(|ts| {
                        aggregate_endpoint(ts, p) >= cutoff
                            && existing.is_none_or(|h| match h.get(&ts) {
                                Some(old) => prefer_point(old, p),
                                None => !covered_by_aggregate(h, ts),
                            })
                    })
                })
                .cloned()
                .collect();
            if !fresh.is_empty() {
                accepted.insert(id, Value::Array(fresh));
            }
        }
        if accepted.is_empty() {
            return Ok(false);
        }
        let payload = Value::Object(accepted);
        self.write_record(&json!({"append": &payload}))?;
        self.merge(payload);
        self.prune(chrono::Utc::now().timestamp_millis());
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        if self.journal_bytes >= CHECKPOINT_BYTES
            || self.checkpoint_at.elapsed() >= CHECKPOINT_INTERVAL
            || self.backup_day != today
        {
            // The journal is already durable; a checkpoint failure must not make
            // the caller discard successfully persisted points.
            if let Err(e) = self.checkpoint() {
                self.warnings
                    .push(format!("metrics checkpoint deferred: {e}"));
            }
        }
        Ok(true)
    }

    fn write_record(&mut self, record: &Value) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or("metrics journal sequence overflow")?;
        let mut record = record.clone();
        record
            .as_object_mut()
            .unwrap()
            .insert("sequence".into(), json!(sequence));
        let mut raw = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
        raw.push(b'\n');
        let path = self.journal_path();
        let created = !path.exists();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| e.to_string())?;
        let start = file.metadata().map_err(|e| e.to_string())?.len();
        if let Err(error) = file.write_all(&raw).and_then(|_| file.sync_all()) {
            let _ = file.set_len(start);
            let _ = file.sync_all();
            return Err(error.to_string());
        }
        if created {
            sync_parent(&path)?;
        }
        self.sequence = sequence;
        self.journal_bytes += raw.len() as u64;
        Ok(())
    }

    pub(crate) fn append_offline(&mut self, id: &str) -> Result<bool, String> {
        let mut point = self
            .histories
            .get(id)
            .and_then(|h| h.last_key_value())
            .map(|(_, p)| p.clone())
            .unwrap_or_else(|| json!({}));
        let object = point
            .as_object_mut()
            .ok_or("invalid latest metrics point")?;
        object.remove("aggregation");
        object.remove("offlineEvents");
        object.insert(
            "timestamp".into(),
            json!(chrono::Utc::now().timestamp_millis()),
        );
        object.insert("serverId".into(), json!(id));
        object.insert("isOnline".into(), json!(false));
        object.insert("pingMs".into(), Value::Null);
        object.insert("uptime".into(), json!("Offline"));
        for field in [
            "cpu",
            "cpuPercent",
            "ram",
            "ramPercent",
            "ramUsedMb",
            "disk",
            "diskPercent",
            "rxRateBps",
            "txRateBps",
            "uptimeSec",
        ] {
            object.insert(field.into(), json!(0));
        }
        self.append(json!({id:[point]}))
    }

    pub(crate) fn remove_server(&mut self, id: &str) -> Result<(), String> {
        if !self.histories.contains_key(id) {
            return Ok(());
        }
        self.write_record(&json!({"removeServer": id}))?;
        self.histories.remove(id);
        Ok(())
    }

    pub(crate) fn checkpoint(&mut self) -> Result<(), String> {
        self.prune(chrono::Utc::now().timestamp_millis());
        for history in self.histories.values_mut() {
            compact_history(history, chrono::Utc::now().timestamp_millis());
        }
        let mut snapshot = self.snapshot(None);
        snapshot.as_object_mut().unwrap().insert(
            "__nodenetCheckpoint".into(),
            json!({"sequence":self.sequence}),
        );
        let raw = serde_json::to_vec(&snapshot).map_err(|e| e.to_string())?;
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let tmp = self
            .path
            .with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
        let mut file = File::create(&tmp).map_err(|e| e.to_string())?;
        if let Err(e) = file.write_all(&raw).and_then(|_| file.sync_all()) {
            let _ = fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        // Copy the previous checkpoint once per day: never rename away the live
        // file before its replacement is durable and ready for atomic rename.
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let backup = self
            .backup_dir()
            .join(format!("metrics-cache-{today}.json"));
        if self.path.exists() && !backup.exists() {
            fs::create_dir_all(self.backup_dir()).map_err(|e| e.to_string())?;
            let backup_tmp = backup.with_extension("json.tmp");
            fs::copy(&self.path, &backup_tmp).map_err(|e| e.to_string())?;
            File::open(&backup_tmp)
                .and_then(|f| f.sync_all())
                .map_err(|e| e.to_string())?;
            fs::rename(backup_tmp, &backup).map_err(|e| e.to_string())?;
            sync_parent(&backup)?;
        }
        fs::rename(&tmp, &self.path).map_err(|e| e.to_string())?;
        sync_parent(&self.path)?;
        // Crash before truncation replays a subset of already checkpointed
        // samples; the checkpoint sequence skips those records even if the
        // checkpoint has compacted raw samples into older time buckets.
        File::create(self.journal_path())
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
        self.journal_bytes = 0;
        self.checkpoint_at = Instant::now();
        self.backup_day = today;
        let mut backups = self.backups();
        backups.sort();
        for old in backups
            .iter()
            .take(backups.len().saturating_sub(BACKUP_KEEP))
        {
            let _ = fs::remove_file(old);
        }
        Ok(())
    }
}

fn sync_parent(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

const FIELDS: [&str; 8] = [
    "cpu",
    "ram",
    "disk",
    "cpuPercent",
    "ramPercent",
    "diskPercent",
    "rxRateBps",
    "txRateBps",
];

fn compact_history(history: &mut BTreeMap<i64, Value>, now: i64) {
    let mut output = BTreeMap::new();
    let mut bucket: Vec<Value> = Vec::new();
    let mut bucket_key = None;
    let mut previous: Option<(i64, bool, f64, f64)> = None;
    for (ts, mut point) in std::mem::take(history) {
        let online = point
            .get("isOnline")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let rx = point
            .get("totalRxBytes")
            .or_else(|| point.get("rxBytes"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let tx = point
            .get("totalTxBytes")
            .or_else(|| point.get("txBytes"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if point.get("offlineEvents").is_none() && point.get("aggregation").is_none() {
            let (rx_rate, tx_rate) = match previous {
                Some((prev_ts, true, prev_rx, prev_tx)) if online => {
                    let elapsed = ((ts - prev_ts) as f64 / 1000.0).max(1.0);
                    (
                        if rx >= prev_rx {
                            (rx - prev_rx) / elapsed
                        } else {
                            0.0
                        },
                        if tx >= prev_tx {
                            (tx - prev_tx) / elapsed
                        } else {
                            0.0
                        },
                    )
                }
                _ => (0.0, 0.0),
            };
            if let Some(object) = point.as_object_mut() {
                object.insert("rxRateBps".into(), json!(rx_rate));
                object.insert("txRateBps".into(), json!(tx_rate));
            }
        }
        let rate_timestamp = point
            .get("aggregation")
            .and_then(|a| a.get("throughTimestamp"))
            .and_then(Value::as_i64)
            .unwrap_or(ts);
        let last_online = point
            .get("aggregation")
            .and_then(|a| a.get("lastOnline"))
            .and_then(Value::as_bool)
            .unwrap_or(online);
        previous = Some((rate_timestamp, last_online, rx, tx));
        let age = now - ts;
        let size = if age <= 7 * DAY_MS {
            0
        } else if age <= 30 * DAY_MS {
            300_000
        } else if age <= 365 * DAY_MS {
            3_600_000
        } else {
            DAY_MS
        };
        let key = if size == 0 {
            ts
        } else {
            ts.div_euclid(size) * size
        };
        if bucket_key.is_some_and(|old| old != (key, size)) {
            let (key, size) = bucket_key.unwrap();
            insert_compacted(
                &mut output,
                key,
                if size == 0 {
                    bucket.pop().unwrap()
                } else {
                    aggregate(&bucket, key)
                },
            );
            bucket.clear();
        }
        bucket_key = Some((key, size));
        bucket.push(point);
    }
    if let Some((key, size)) = bucket_key {
        insert_compacted(
            &mut output,
            key,
            if size == 0 {
                bucket.pop().unwrap()
            } else {
                aggregate(&bucket, key)
            },
        );
    }
    *history = output;
}

fn insert_compacted(output: &mut BTreeMap<i64, Value>, timestamp: i64, value: Value) {
    match output.entry(timestamp) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            entry.insert(value);
        }
        std::collections::btree_map::Entry::Occupied(mut entry) => {
            // Age tiers can floor two adjacent buckets to the same timestamp.
            // Their summaries still represent disjoint samples, so combine them.
            let combined = aggregate(&[entry.get().clone(), value], timestamp);
            entry.insert(combined);
        }
    }
}

fn aggregate_endpoint(timestamp: i64, point: &Value) -> i64 {
    point
        .get("aggregation")
        .and_then(|a| a.get("throughTimestamp"))
        .and_then(Value::as_i64)
        .unwrap_or(timestamp)
}

// A shared or overlapping full backfill may arrive after a checkpoint has
// compacted its samples. Do not count those samples again inside the summary.
fn covered_by_aggregate(points: &BTreeMap<i64, Value>, timestamp: i64) -> bool {
    let Some((start, point)) = points.range(..=timestamp).next_back() else {
        return false;
    };
    if point.get("offlineEvents").is_none() && point.get("aggregation").is_none() {
        return false;
    }
    let through = point
        .get("aggregation")
        .and_then(|a| a.get("throughTimestamp"))
        .and_then(Value::as_i64)
        .unwrap_or_else(|| {
            let age = chrono::Utc::now().timestamp_millis() - start;
            let width = if age <= 7 * DAY_MS {
                1
            } else if age <= 30 * DAY_MS {
                300_000
            } else if age <= 365 * DAY_MS {
                3_600_000
            } else {
                DAY_MS
            };
            start + width - 1
        });
    timestamp <= through
}

fn number(value: &Value, field: &str) -> f64 {
    value.get(field).and_then(Value::as_f64).unwrap_or(0.0)
}
fn aggregate(points: &[Value], timestamp: i64) -> Value {
    let mut count = 0.0;
    let mut online_count = 0.0;
    let mut sums = [0.0; 8];
    let mut offline_sums = [0.0; 8];
    let mut ping_sum = 0.0;
    let mut ping_count = 0.0;
    let mut events = 0u64;
    let mut last_online = None;
    let mut first_online = None;
    for p in points {
        let online = p.get("isOnline").and_then(Value::as_bool).unwrap_or(true);
        let a = p.get("aggregation");
        let n = a
            .map(|v| number(v, "count"))
            .filter(|v| *v > 0.0)
            .unwrap_or(1.0);
        let n_online = a
            .map(|v| number(v, "onlineCount"))
            .unwrap_or(if online { n } else { 0.0 });
        let first = a
            .and_then(|v| v.get("firstOnline"))
            .and_then(Value::as_bool)
            .unwrap_or(online);
        let last = a
            .and_then(|v| v.get("lastOnline"))
            .and_then(Value::as_bool)
            .unwrap_or(online);
        let e = p
            .get("offlineEvents")
            .and_then(Value::as_u64)
            .unwrap_or(u64::from(!first));
        events += e.saturating_sub(u64::from(last_online == Some(false) && !first && e > 0));
        first_online.get_or_insert(first);
        last_online = Some(last);
        count += n;
        online_count += n_online;
        for (index, field) in FIELDS.iter().enumerate() {
            let value = a
                .and_then(|v| v.get("sums"))
                .and_then(Value::as_array)
                .and_then(|arr| arr.get(index))
                .and_then(Value::as_f64)
                .unwrap_or_else(|| {
                    let fallback = match *field {
                        "cpu" => "cpuPercent",
                        "ram" => "ramPercent",
                        "disk" => "diskPercent",
                        _ => field,
                    };
                    p.get(*field)
                        .and_then(Value::as_f64)
                        .unwrap_or_else(|| number(p, fallback))
                        * if n_online > 0.0 { n_online } else { n }
                });
            if n_online > 0.0 {
                sums[index] += value;
            } else {
                offline_sums[index] += value;
            }
        }
        if let Some(a) = a {
            ping_sum += number(a, "pingSum");
            ping_count += number(a, "pingCount");
        } else if let Some(ping) = p.get("pingMs").and_then(Value::as_f64) {
            ping_sum += ping;
            ping_count += 1.0;
        }
    }
    if online_count == 0.0 {
        sums = offline_sums;
    }
    let mut output = points.last().cloned().unwrap_or_else(|| json!({}));
    if let Some(object) = output.as_object_mut() {
        object.insert("timestamp".into(), json!(timestamp));
        object.insert("isOnline".into(), json!(online_count / count > 0.5));
        object.insert("offlineEvents".into(), json!(events));
        object.insert(
            "pingMs".into(),
            if ping_count > 0.0 {
                json!((ping_sum / ping_count * 10.0).round() / 10.0)
            } else {
                Value::Null
            },
        );
        for (index, field) in FIELDS.iter().enumerate() {
            object.insert(
                (*field).into(),
                json!(
                    (sums[index]
                        / if online_count > 0.0 {
                            online_count
                        } else {
                            count
                        }
                        * 10.0)
                        .round()
                        / 10.0
                ),
            );
        }
        object.insert("aggregation".into(), json!({"count":count,"onlineCount":online_count,"firstOnline":first_online,"lastOnline":last_online,"sums":sums,"pingSum":ping_sum,"pingCount":ping_count,"throughTimestamp":points.last().and_then(|p| p.get("aggregation").and_then(|a| a.get("throughTimestamp")).and_then(Value::as_i64).or_else(|| timestamp_ms(p))).unwrap_or(timestamp)}));
    }
    output
}

pub(crate) async fn access<T: Send + 'static>(
    action: impl FnOnce(&mut MetricsCache) -> Result<T, String> + Send + 'static,
) -> Result<(T, Vec<String>), String> {
    let path = crate::config::config_dir()
        .map_err(|e| e.to_string())?
        .join("metrics-cache.json");
    let shared = STORE.get_or_init(|| Arc::new(Mutex::new(None))).clone();
    tokio::task::spawn_blocking(move || {
        let mut guard = shared
            .lock()
            .map_err(|_| "metrics cache lock poisoned".to_string())?;
        if guard.is_none() {
            *guard = Some(MetricsCache::open(path)?);
        }
        let cache = guard.as_mut().unwrap();
        let result = action(cache)?;
        Ok((result, std::mem::take(&mut cache.warnings)))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("nodenet-metrics-test-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn point(ts: i64) -> Value {
        json!({"timestamp":ts,"isOnline":true,"totalRxBytes":42})
    }

    #[test]
    fn delta_includes_compacted_bucket_with_unseen_samples_after_cursor() {
        let dir = TempDir::new();
        let path = dir.0.join("metrics-cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        let start = (now - 8 * DAY_MS).div_euclid(300_000) * 300_000;
        let seen = start + 60_000;
        let unseen = start + 120_000;
        let mut cache = MetricsCache::open(path).unwrap();
        cache.append(json!({"a":[point(seen)]})).unwrap();
        cache.append(json!({"a":[point(unseen)]})).unwrap();
        cache.checkpoint().unwrap();
        let delta = cache.snapshot(Some(&HashMap::from([("a".into(), seen)])));
        assert_eq!(delta["a"].as_array().unwrap().len(), 1);
        assert_eq!(delta["a"][0]["aggregation"]["throughTimestamp"], unseen);
        assert_eq!(delta["a"][0]["aggregation"]["count"].as_f64(), Some(2.0));
        assert_eq!(
            cache.snapshot(Some(&HashMap::from([("a".into(), unseen)]))),
            json!({})
        );
    }

    #[test]
    fn overlap_backfill_preserves_richer_offline_metadata_and_expiration() {
        let dir = TempDir::new();
        let path = dir.0.join("metrics-cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        fs::write(
            &path,
            serde_json::to_vec(&json!({"a":[point(now-RETENTION_MS-60_000),point(now-1000)]}))
                .unwrap(),
        )
        .unwrap();
        let mut cache = MetricsCache::open(path).unwrap();
        cache.append(json!({"a":[{"timestamp":now-1000,"offlineEvents":4,"totalRxBytes":123},point(now)]})).unwrap();
        let snapshot = cache.snapshot(None);
        let points = snapshot["a"].as_array().unwrap();
        assert_eq!(points.len(), 2);
        assert_eq!(points[0]["offlineEvents"], 4);
        assert_eq!(points[0]["totalRxBytes"], 123);
    }

    #[test]
    fn late_full_backfill_does_not_duplicate_already_compacted_samples() {
        let dir = TempDir::new();
        let path = dir.0.join("metrics-cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        let start = (now - 40 * DAY_MS).div_euclid(3_600_000) * 3_600_000;
        let payload = json!({"a":[point(start+60_000),point(start+120_000)]});
        let mut cache = MetricsCache::open(path).unwrap();
        cache.append(payload.clone()).unwrap();
        let first = cache.snapshot(None);
        assert_eq!(first["a"].as_array().unwrap().len(), 1);
        assert!(!cache.append(payload).unwrap());
        assert_eq!(cache.snapshot(None), first);
    }

    #[test]
    fn retention_tier_boundary_does_not_overwrite_a_same_timestamp_bucket() {
        let start = 1_780_000_000_000_i64.div_euclid(DAY_MS) * DAY_MS;
        let now = start + 365 * DAY_MS + 30 * 60_000;
        let mut points = BTreeMap::from([
            (start + 5 * 60_000, point(start + 5 * 60_000)),
            (start + 35 * 60_000, point(start + 35 * 60_000)),
        ]);
        compact_history(&mut points, now);
        let count: f64 = points
            .values()
            .map(|p| {
                p.get("aggregation")
                    .map(|a| number(a, "count"))
                    .unwrap_or(1.0)
            })
            .sum();
        assert_eq!(
            count, 2.0,
            "coarse and fine buckets may share their floor timestamp at an age boundary"
        );
    }

    #[test]
    fn retention_uses_true_aggregate_endpoint_at_two_year_boundary() {
        let dir = TempDir::new();
        let path = dir.0.join("metrics-cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        let cutoff = now - RETENTION_MS;
        let start = cutoff.div_euclid(DAY_MS) * DAY_MS;
        fs::write(&path,serde_json::to_vec(&json!({"a":[{"timestamp":start,"offlineEvents":2,"aggregation":{"throughTimestamp":cutoff+60_000}}]})).unwrap()).unwrap();
        let mut cache = MetricsCache::open(path).unwrap();
        assert!(cache.append(json!({"b":[{"timestamp":start,"offlineEvents":2,"aggregation":{"throughTimestamp":cutoff+60_000}}]})).unwrap(), "legacy snapshots with retained endpoints must still merge");
        assert_eq!(
            cache.snapshot(None)["a"].as_array().unwrap().len(),
            1,
            "flooring a retained sample to a daily bucket must not expire it early"
        );
    }

    #[test]
    fn monitor_counter_deltas_produce_rates_before_compaction() {
        let now = chrono::Utc::now().timestamp_millis();
        let start = (now - 40 * DAY_MS).div_euclid(3_600_000) * 3_600_000;
        let mut points = BTreeMap::from([
            (
                start,
                json!({"timestamp":start,"isOnline":true,"totalRxBytes":100,"totalTxBytes":200}),
            ),
            (
                start + 60_000,
                json!({"timestamp":start+60_000,"isOnline":true,"totalRxBytes":700,"totalTxBytes":1400}),
            ),
        ]);
        compact_history(&mut points, now);
        let point = points.values().next().unwrap();
        assert_eq!(point["rxRateBps"], 5.0);
        assert_eq!(point["txRateBps"], 10.0);
        assert_eq!(point["totalRxBytes"], 700);
    }

    #[test]
    fn incremental_append_survives_restart_and_empty_delta_does_not_write() {
        let dir = TempDir::new();
        let path = dir.0.join("metrics-cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        let mut cache = MetricsCache::open(path.clone()).unwrap();
        cache.append(json!({"a":[point(now-1000)]})).unwrap();
        let baseline = fs::read(&path).unwrap();
        assert!(cache.append(json!({"a":[point(now)]})).unwrap());
        let journal = fs::read(cache.journal_path()).unwrap();
        assert!(!journal.is_empty());
        assert!(!cache.append(json!({"a":[point(now)]})).unwrap());
        assert!(!cache.append(json!({"a":[]})).unwrap());
        assert_eq!(fs::read(&path).unwrap(), baseline);
        assert_eq!(fs::read(cache.journal_path()).unwrap(), journal);
        let recovered = MetricsCache::open(path).unwrap();
        assert_eq!(recovered.snapshot(None)["a"].as_array().unwrap().len(), 2);
        assert_eq!(
            recovered.snapshot(Some(&HashMap::from([("a".into(), now - 1000)])))["a"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            recovered.snapshot(Some(&HashMap::from([("a".into(), now)]))),
            json!({})
        );
    }

    #[test]
    fn partial_journal_tail_is_preserved_then_future_appends_recover() {
        let dir = TempDir::new();
        let path = dir.0.join("metrics-cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        let mut cache = MetricsCache::open(path.clone()).unwrap();
        cache.append(json!({"a":[point(now-2000)]})).unwrap();
        cache.append(json!({"a":[point(now-1000)]})).unwrap();
        OpenOptions::new()
            .append(true)
            .open(cache.journal_path())
            .unwrap()
            .write_all(b"{\"append\":")
            .unwrap();
        let mut cache = MetricsCache::open(path.clone()).unwrap();
        assert_eq!(cache.warnings.len(), 1);
        cache.append(json!({"a":[point(now)]})).unwrap();
        let cache = MetricsCache::open(path).unwrap();
        assert_eq!(cache.snapshot(None)["a"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn corrupt_checkpoint_recovers_daily_backup_and_journal() {
        let dir = TempDir::new();
        let path = dir.0.join("metrics-cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        let mut cache = MetricsCache::open(path.clone()).unwrap();
        cache.append(json!({"a":[point(now-2000)]})).unwrap();
        cache.append(json!({"a":[point(now-1000)]})).unwrap();
        cache.checkpoint().unwrap();
        cache.append(json!({"a":[point(now)]})).unwrap();
        fs::write(&path, b"broken").unwrap();
        let cache = MetricsCache::open(path).unwrap();
        let values = cache.snapshot(None);
        let points = values["a"].as_array().unwrap();
        assert!(points.iter().any(|p| timestamp_ms(p) == Some(now - 2000)));
        assert!(points.iter().any(|p| timestamp_ms(p) == Some(now)));
        assert_eq!(cache.warnings.len(), 1);
    }

    #[test]
    fn checkpoint_preserves_aggregate_events_weights_and_counter_reset() {
        let now = chrono::Utc::now().timestamp_millis();
        let timestamp = (now - 40 * DAY_MS).div_euclid(3_600_000) * 3_600_000;
        let mut points = BTreeMap::from([
            (
                timestamp,
                json!({"timestamp":timestamp,"isOnline":true,"cpu":10,"offlineEvents":3,"totalRxBytes":500,"aggregation":{"count":3,"onlineCount":2,"firstOnline":true,"lastOnline":false,"sums":[20,0,0,20,0,0,0,0],"pingSum":10,"pingCount":1}}),
            ),
            (
                timestamp + 60_000,
                json!({"timestamp":timestamp+60_000,"isOnline":false,"offlineEvents":1,"totalRxBytes":0}),
            ),
        ]);
        compact_history(&mut points, now);
        assert_eq!(points.len(), 1);
        let p = points.values().next().unwrap();
        assert_eq!(p["offlineEvents"], 3);
        assert_eq!(p["totalRxBytes"], 0);
        assert_eq!(p["cpu"], 10.0);
        assert_eq!(p["aggregation"]["count"], 4.0);
        let first = p.clone();
        compact_history(&mut points, now);
        assert_eq!(*points.values().next().unwrap(), first);
    }

    #[test]
    fn checkpoint_crash_replay_does_not_double_count_compacted_points() {
        let dir = TempDir::new();
        let path = dir.0.join("metrics-cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        let mut cache = MetricsCache::open(path.clone()).unwrap();
        cache.append(json!({"a":[point(now-40*DAY_MS)]})).unwrap();
        cache
            .append(json!({"a":[point(now-40*DAY_MS+60_000)]}))
            .unwrap();
        let journal = fs::read(cache.journal_path()).unwrap();
        cache.checkpoint().unwrap();
        let expected = cache.snapshot(None);
        fs::write(cache.journal_path(), journal).unwrap();
        let cache = MetricsCache::open(path).unwrap();
        assert_eq!(cache.snapshot(None), expected);
    }

    #[test]
    fn offline_sample_carries_counters_without_reusing_old_aggregate_events() {
        let dir = TempDir::new();
        let path = dir.0.join("metrics-cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        let mut cache = MetricsCache::open(path).unwrap();
        cache.append(json!({"a":[{"timestamp":now-1000,"totalRxBytes":123,"totalTxBytes":456,"offlineEvents":7,"isOnline":true}]})).unwrap();
        cache.append_offline("a").unwrap();
        let values = cache.snapshot(None);
        let point = values["a"].as_array().unwrap().last().unwrap();
        assert_eq!(point["isOnline"], false);
        assert_eq!(point["totalRxBytes"], 123);
        assert_eq!(point["totalTxBytes"], 456);
        assert!(point.get("offlineEvents").is_none());
    }

    #[test]
    fn concurrent_delta_and_legacy_snapshot_never_erase_newer_samples() {
        let dir = TempDir::new();
        let path = dir.0.join("metrics-cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        let cache = Arc::new(Mutex::new(MetricsCache::open(path.clone()).unwrap()));
        let mut threads = Vec::new();
        for index in 0..16_i64 {
            let cache = cache.clone();
            threads.push(std::thread::spawn(move || {
                let payload = if index % 2 == 0 {
                    json!({"a":[point(now-1000),point(now+index)]})
                } else {
                    json!({"a":[point(now+index)],"b":[point(now+index)]})
                };
                cache.lock().unwrap().append(payload).unwrap();
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        let cache = MetricsCache::open(path).unwrap();
        let snapshot = cache.snapshot(None);
        assert_eq!(snapshot["a"].as_array().unwrap().len(), 17);
        assert_eq!(snapshot["b"].as_array().unwrap().len(), 8);
    }

    #[test]
    fn deleted_server_stays_deleted_after_restart() {
        let dir = TempDir::new();
        let path = dir.0.join("metrics-cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        let mut cache = MetricsCache::open(path.clone()).unwrap();
        cache
            .append(json!({"a":[point(now)],"b":[point(now)]}))
            .unwrap();
        cache.remove_server("a").unwrap();
        let cache = MetricsCache::open(path).unwrap();
        assert!(cache.snapshot(None).get("a").is_none());
        assert_eq!(cache.snapshot(None)["b"].as_array().unwrap().len(), 1);
    }
}
