use anyhow::{anyhow, Result};
use std::{
    collections::HashMap,
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

struct Slot<T> {
    value: Option<T>,
    checked_at: Instant,
    last_used: Instant,
    failure: Option<(String, Instant)>,
}
impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            value: None,
            checked_at: Instant::now(),
            last_used: Instant::now(),
            failure: None,
        }
    }
}

pub(crate) struct ResourceCache<T> {
    entries: Mutex<HashMap<String, Arc<Mutex<Slot<T>>>>>,
}
impl<T> Default for ResourceCache<T> {
    fn default() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }
}
impl<T: Clone> ResourceCache<T> {
    pub(crate) async fn get_or_try_init<V, VF, C, CF>(
        &self,
        key: &str,
        check_interval: Duration,
        validate: V,
        create: C,
    ) -> Result<T>
    where
        V: FnOnce(T) -> VF,
        VF: Future<Output = bool>,
        C: FnOnce() -> CF,
        CF: Future<Output = Result<T>>,
    {
        let entry = self
            .entries
            .lock()
            .await
            .entry(key.to_owned())
            .or_default()
            .clone();
        let mut slot = entry.lock().await;
        if let Some((error, failed_at)) = &slot.failure {
            if failed_at.elapsed() < Duration::from_millis(500) {
                return Err(anyhow!(error.clone()));
            }
        }
        if let Some(value) = slot.value.clone() {
            if slot.checked_at.elapsed() < check_interval {
                slot.last_used = Instant::now();
                return Ok(value);
            }
            if validate(value.clone()).await {
                slot.checked_at = Instant::now();
                slot.last_used = Instant::now();
                return Ok(value);
            }
            slot.value = None;
        }
        slot.failure = None;
        match create().await {
            Ok(value) => {
                slot.checked_at = Instant::now();
                slot.last_used = Instant::now();
                slot.value = Some(value.clone());
                Ok(value)
            }
            Err(error) => {
                slot.failure = Some((error.to_string(), Instant::now()));
                Err(error)
            }
        }
    }

    pub(crate) async fn invalidate_if(&self, key: &str, matches: impl FnOnce(&T) -> bool) {
        let entry = self.entries.lock().await.get(key).cloned();
        if let Some(entry) = entry {
            let mut slot = entry.lock().await;
            if slot.value.as_ref().map(matches).unwrap_or(true) {
                slot.value = None;
                slot.failure = None;
            }
        }
    }

    pub(crate) async fn invalidate_matching_keys(&self, matches: impl Fn(&str) -> bool) {
        let entries: Vec<_> = self
            .entries
            .lock()
            .await
            .iter()
            .filter(|(key, _)| matches(key))
            .map(|(_, slot)| slot.clone())
            .collect();
        for entry in entries {
            let mut slot = entry.lock().await;
            slot.value = None;
            slot.failure = None;
        }
    }

    pub(crate) async fn reap_idle(&self, idle: Duration, in_use: impl Fn(&T) -> bool) {
        let entries: Vec<_> = self.entries.lock().await.values().cloned().collect();
        for entry in entries {
            if let Ok(mut slot) = entry.try_lock() {
                if slot.last_used.elapsed() >= idle
                    && !slot.value.as_ref().map(&in_use).unwrap_or(false)
                {
                    slot.value = None;
                    slot.failure = None;
                }
            }
        }
        // Empty destinations no longer need a coordination slot. The Arc count
        // check prevents removing a slot already borrowed by a concurrent caller.
        self.entries.lock().await.retain(|_, entry| {
            Arc::strong_count(entry) > 1
                || entry
                    .try_lock()
                    .map(|slot| slot.value.is_some() || slot.failure.is_some())
                    .unwrap_or(true)
        });
    }
}

#[derive(Default)]
pub(crate) struct Utf8Batch {
    bytes: Vec<u8>,
    text: String,
}
impl Utf8Batch {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        let mut consumed = 0;
        while consumed < self.bytes.len() {
            match std::str::from_utf8(&self.bytes[consumed..]) {
                Ok(valid) => {
                    self.text.push_str(valid);
                    consumed = self.bytes.len();
                }
                Err(error) => {
                    let valid_end = consumed + error.valid_up_to();
                    self.text.push_str(
                        std::str::from_utf8(&self.bytes[consumed..valid_end])
                            .expect("valid UTF-8 prefix"),
                    );
                    consumed = valid_end;
                    if let Some(invalid_len) = error.error_len() {
                        self.text.push('�');
                        consumed += invalid_len;
                    } else {
                        break;
                    }
                }
            }
        }
        self.bytes.drain(..consumed);
    }
    pub(crate) fn take(&mut self, finish: bool) -> String {
        if finish {
            self.text.push_str(&String::from_utf8_lossy(&self.bytes));
            self.bytes.clear();
        }
        std::mem::take(&mut self.text)
    }
}
pub(crate) fn append_tail(text: &mut String, chunk: &str, limit: usize) {
    text.push_str(chunk);
    if text.len() > limit {
        let mut cut = text.len() - limit;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text.drain(..cut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    #[tokio::test]
    async fn same_destination_shares_setup_and_unrelated_destination_progresses() {
        let cache = Arc::new(ResourceCache::<usize>::default());
        let starts = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let first = {
            let cache = cache.clone();
            let starts = starts.clone();
            let started = started.clone();
            let release = release.clone();
            tokio::spawn(async move {
                cache
                    .get_or_try_init(
                        "a",
                        Duration::from_secs(60),
                        |_| async { true },
                        || async {
                            starts.fetch_add(1, Ordering::SeqCst);
                            started.notify_one();
                            release.notified().await;
                            Ok(7)
                        },
                    )
                    .await
                    .unwrap()
            })
        };
        started.notified().await;
        let second = {
            let cache = cache.clone();
            let starts = starts.clone();
            tokio::spawn(async move {
                cache
                    .get_or_try_init(
                        "a",
                        Duration::from_secs(60),
                        |_| async { true },
                        || async {
                            starts.fetch_add(1, Ordering::SeqCst);
                            Ok(9)
                        },
                    )
                    .await
                    .unwrap()
            })
        };
        let other = tokio::time::timeout(
            Duration::from_millis(200),
            cache.get_or_try_init(
                "b",
                Duration::from_secs(60),
                |_| async { true },
                || async { Ok(11) },
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(other, 11);
        release.notify_one();
        assert_eq!(first.await.unwrap(), 7);
        assert_eq!(second.await.unwrap(), 7);
        assert_eq!(starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn failure_is_shared_then_success_can_replace_it() {
        let cache = ResourceCache::<usize>::default();
        let starts = AtomicUsize::new(0);
        for _ in 0..2 {
            assert!(cache
                .get_or_try_init(
                    "a",
                    Duration::from_secs(1),
                    |_| async { true },
                    || async {
                        starts.fetch_add(1, Ordering::SeqCst);
                        bail!("unreachable")
                    }
                )
                .await
                .is_err());
        }
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(550)).await;
        assert_eq!(
            cache
                .get_or_try_init(
                    "a",
                    Duration::from_secs(1),
                    |_| async { true },
                    || async { Ok(42) }
                )
                .await
                .unwrap(),
            42
        );
    }

    #[tokio::test]
    async fn cancelled_setup_releases_destination_for_next_attempt() {
        let cache = Arc::new(ResourceCache::<usize>::default());
        let started = Arc::new(Notify::new());
        let task = {
            let cache = cache.clone();
            let started = started.clone();
            tokio::spawn(async move {
                cache
                    .get_or_try_init(
                        "a",
                        Duration::from_secs(1),
                        |_| async { true },
                        || async {
                            started.notify_one();
                            std::future::pending::<Result<usize>>().await
                        },
                    )
                    .await
            })
        };
        started.notified().await;
        task.abort();
        let _ = task.await;
        assert_eq!(
            tokio::time::timeout(
                Duration::from_millis(200),
                cache.get_or_try_init(
                    "a",
                    Duration::from_secs(1),
                    |_| async { true },
                    || async { Ok(3) }
                )
            )
            .await
            .unwrap()
            .unwrap(),
            3
        );
    }

    #[tokio::test]
    async fn recent_liveness_check_is_reused_by_concurrent_callers() {
        let cache = ResourceCache::<usize>::default();
        let checks = AtomicUsize::new(0);
        cache
            .get_or_try_init(
                "a",
                Duration::from_millis(20),
                |_| async { true },
                || async { Ok(7) },
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(25)).await;
        let read = || {
            cache.get_or_try_init(
                "a",
                Duration::from_millis(20),
                |_| async {
                    checks.fetch_add(1, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    true
                },
                || async { panic!("healthy resource must be reused") },
            )
        };
        let (first, second) = tokio::join!(read(), read());
        assert_eq!(first.unwrap(), 7);
        assert_eq!(second.unwrap(), 7);
        assert_eq!(checks.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn delayed_invalidation_does_not_remove_replacement() {
        let cache = ResourceCache::<usize>::default();
        cache
            .get_or_try_init("a", Duration::ZERO, |_| async { false }, || async { Ok(1) })
            .await
            .unwrap();
        cache
            .get_or_try_init("a", Duration::ZERO, |_| async { false }, || async { Ok(2) })
            .await
            .unwrap();
        cache.invalidate_if("a", |value| *value == 1).await;
        assert_eq!(
            cache
                .get_or_try_init(
                    "a",
                    Duration::from_secs(60),
                    |_| async { false },
                    || async { Ok(3) }
                )
                .await
                .unwrap(),
            2
        );
    }

    #[tokio::test]
    async fn reaper_preserves_active_resource_leases() {
        let cache = ResourceCache::<Arc<usize>>::default();
        let lease = cache
            .get_or_try_init(
                "a",
                Duration::from_secs(60),
                |_| async { true },
                || async { Ok(Arc::new(7)) },
            )
            .await
            .unwrap();
        cache
            .reap_idle(Duration::ZERO, |value| Arc::strong_count(value) > 1)
            .await;
        let again = cache
            .get_or_try_init(
                "a",
                Duration::from_secs(60),
                |_| async { true },
                || async { Ok(Arc::new(9)) },
            )
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&lease, &again));
        drop(lease);
        drop(again);
        cache
            .reap_idle(Duration::ZERO, |value| Arc::strong_count(value) > 1)
            .await;
        assert_eq!(
            *cache
                .get_or_try_init(
                    "a",
                    Duration::from_secs(60),
                    |_| async { true },
                    || async { Ok(Arc::new(11)) }
                )
                .await
                .unwrap(),
            11
        );
    }

    #[test]
    fn utf8_split_chunks_and_final_partial_bytes_are_preserved() {
        let mut batch = Utf8Batch::default();
        batch.push(&[0x61, 0xf0, 0x9f]);
        assert_eq!(batch.take(false), "a");
        batch.push(&[0x98, 0x80, 0x62]);
        assert_eq!(batch.take(false), "😀b");
        batch.push(&[0xe2]);
        assert_eq!(batch.take(false), "");
        assert_eq!(batch.take(true), "�");
    }

    #[test]
    fn retained_output_is_bounded_at_utf8_boundary() {
        let mut text = String::from("before");
        append_tail(&mut text, "😀😀end", 8);
        assert!(text.len() <= 8);
        assert_eq!(text, "😀end");
    }
}

#[derive(Debug)]
pub(crate) struct ProcessOutput {
    pub(crate) status: std::process::ExitStatus,
    pub(crate) stderr: String,
}

/// Reads both pipes in one task, applies backpressure, and drains final bytes
/// before returning. No detached reader task can outlive cancellation.
pub(crate) async fn pump_child_output(
    child: &mut tokio::process::Child,
    mut cancel: tokio::sync::watch::Receiver<bool>,
    max_duration: Duration,
    mut emit: impl FnMut(&str),
) -> Result<ProcessOutput> {
    use anyhow::Context;
    use tokio::io::AsyncReadExt;
    let mut stdout = child.stdout.take().context("failed to capture stdout")?;
    let mut stderr = child.stderr.take().context("failed to capture stderr")?;
    let mut out_bytes = [0; 4096];
    let mut err_bytes = [0; 4096];
    let mut out_utf8 = Utf8Batch::default();
    let mut err_utf8 = Utf8Batch::default();
    let mut pending = String::new();
    let mut error_tail = String::new();
    let mut stdout_open = true;
    let mut stderr_open = true;
    let mut status = None;
    let mut stop_reason = None;
    let deadline = tokio::time::Instant::now() + max_duration;
    let mut drain_deadline = None;
    let mut tick = tokio::time::interval(Duration::from_millis(40));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if *cancel.borrow() && stop_reason.is_none() {
            stop_reason = Some("SSH command cancelled".to_owned());
            let _ = child.start_kill();
            drain_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(2));
        }
        if !stdout_open && !stderr_open && status.is_some() {
            break;
        }
        tokio::select! {
            read=stdout.read(&mut out_bytes), if stdout_open => {
                match read {
                    Ok(0) => { stdout_open=false; pending.push_str(&out_utf8.take(true)); }
                    Ok(n) => { out_utf8.push(&out_bytes[..n]); pending.push_str(&out_utf8.take(false)); }
                    Err(error) => { stdout_open=false; stop_reason.get_or_insert_with(|| format!("failed to read ssh stdout: {error}")); let _=child.start_kill(); drain_deadline.get_or_insert(tokio::time::Instant::now()+Duration::from_secs(2)); }
                }
            }
            read=stderr.read(&mut err_bytes), if stderr_open => {
                match read {
                    Ok(n) => {
                        if n==0 { stderr_open=false; }
                        err_utf8.push(&err_bytes[..n]);
                        let chunk=err_utf8.take(n==0); pending.push_str(&chunk); append_tail(&mut error_tail,&chunk,64*1024);
                    }
                    Err(error) => { stderr_open=false; stop_reason.get_or_insert_with(|| format!("failed to read ssh stderr: {error}")); let _=child.start_kill(); drain_deadline.get_or_insert(tokio::time::Instant::now()+Duration::from_secs(2)); }
                }
            }
            waited=child.wait(), if status.is_none() => {
                match waited {
                    Ok(next) => { status=Some(next); drain_deadline.get_or_insert(tokio::time::Instant::now()+Duration::from_secs(2)); }
                    Err(error) => { emit(&pending); return Err(error).context("failed to wait for ssh"); }
                }
            }
            changed=cancel.changed(), if stop_reason.is_none() => {
                if changed.is_err() { stop_reason=Some("SSH command cancelled".to_owned()); let _=child.start_kill(); drain_deadline=Some(tokio::time::Instant::now()+Duration::from_secs(2)); }
            }
            _=tokio::time::sleep_until(deadline), if stop_reason.is_none() => {
                stop_reason=Some("SSH command exceeded its 30-minute time limit".to_owned()); let _=child.start_kill(); drain_deadline=Some(tokio::time::Instant::now()+Duration::from_secs(2));
            }
            _=tokio::time::sleep_until(drain_deadline.unwrap_or(deadline)), if drain_deadline.is_some() => {
                if stdout_open || stderr_open { stop_reason.get_or_insert_with(|| "SSH output drain timed out".to_owned()); }
                break;
            }
            _=tick.tick() => { if !pending.is_empty() { emit(&pending); pending.clear(); } }
        }
        if pending.len() >= 16 * 1024 {
            emit(&pending);
            pending.clear();
        }
    }
    pending.push_str(&out_utf8.take(true));
    let last_error = err_utf8.take(true);
    pending.push_str(&last_error);
    append_tail(&mut error_tail, &last_error, 64 * 1024);
    if !pending.is_empty() {
        emit(&pending);
    }
    if let Some(reason) = stop_reason {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        return Err(anyhow!(reason));
    }
    Ok(ProcessOutput {
        status: status.context("ssh did not exit before output drain expired")?,
        stderr: error_tail,
    })
}

#[cfg(test)]
mod process_tests {
    use super::*;
    use std::process::Stdio;
    use tokio::{process::Command, sync::watch};

    fn child(script: &str) -> tokio::process::Child {
        Command::new("sh")
            .arg("-c")
            .arg(script)
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    #[tokio::test]
    async fn streamed_output_is_batched_and_final_unterminated_text_is_flushed() {
        let mut child = child(
            "i=0; while [ \"$i\" -lt 1000 ]; do printf 'line\\n'; i=$((i+1)); done; printf final",
        );
        let (_cancel, rx) = watch::channel(false);
        let mut chunks = Vec::new();
        let result = pump_child_output(&mut child, rx, Duration::from_secs(5), |chunk| {
            chunks.push(chunk.to_owned())
        })
        .await
        .unwrap();
        assert!(result.status.success());
        assert_eq!(chunks.concat(), format!("{}final", "line\n".repeat(1000)));
        assert!(chunks.len() < 100, "one event per line would flood IPC");
    }

    #[tokio::test]
    async fn cancellation_reaps_child_and_flushes_received_output() {
        let mut child = child("printf ready; exec sleep 30");
        let (cancel, rx) = watch::channel(false);
        let mut text = String::new();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            pump_child_output(&mut child, rx, Duration::from_secs(20), |chunk| {
                text.push_str(chunk);
                if text.contains("ready") {
                    let _ = cancel.send(true);
                }
            }),
        )
        .await
        .unwrap();
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert_eq!(text, "ready");
        assert!(child.try_wait().unwrap().is_some());
    }

    #[tokio::test]
    async fn stderr_diagnostic_tail_is_bounded_and_keeps_final_error() {
        let mut child=child("i=0; while [ \"$i\" -lt 12000 ]; do printf 'stderr-line\\n' >&2; i=$((i+1)); done; printf 'last-error' >&2; exit 2");
        let (_cancel, rx) = watch::channel(false);
        let result = pump_child_output(&mut child, rx, Duration::from_secs(5), |_| {})
            .await
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stderr.len() <= 64 * 1024);
        assert!(result.stderr.ends_with("last-error"));
    }

    #[tokio::test]
    async fn timeout_reaps_child_instead_of_detaching_readers() {
        let mut child = child("exec sleep 30");
        let (_cancel, rx) = watch::channel(false);
        let result = pump_child_output(&mut child, rx, Duration::from_millis(30), |_| {}).await;
        assert!(result.unwrap_err().to_string().contains("time limit"));
        assert!(child.try_wait().unwrap().is_some());
    }
}
