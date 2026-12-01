use crate::{
    config::{load_config, AppConfig, BastionConfig, ServerConfig},
    metrics::{self, ServerMetrics},
    ssh,
};
use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Utc};
use futures::FutureExt;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use std::{future::Future, panic::AssertUnwindSafe};
use tauri::AppHandle;
use tokio::sync::{watch, Mutex};
use uuid::Uuid;

type RefreshResult<T> = std::result::Result<Arc<T>, String>;
struct RefreshEntry<T> {
    cached: Option<(Arc<T>, Instant)>,
    failed: Option<(String, Instant)>,
    flight: Option<watch::Receiver<Option<RefreshResult<T>>>>,
}

/// One refresh per destination. The spawned owner outlives any timed-out
/// caller, and publishes success/failure to every waiter without a lock over I/O.
pub(crate) struct SharedRefresh<T> {
    entries: Mutex<HashMap<String, RefreshEntry<T>>>,
    ttl: Duration,
    backoff: Duration,
    timeout: Duration,
}
impl<T: Send + Sync + 'static> SharedRefresh<T> {
    pub(crate) fn new(ttl: Duration, backoff: Duration, timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(HashMap::new()),
            ttl,
            backoff,
            timeout,
        })
    }
    pub(crate) async fn peek(&self, key: &str) -> Option<Arc<T>> {
        self.entries
            .lock()
            .await
            .get(key)
            .and_then(|entry| entry.cached.as_ref())
            .filter(|(_, at)| at.elapsed() < self.ttl)
            .map(|(value, _)| value.clone())
    }
    pub(crate) async fn get<F, Fut>(self: &Arc<Self>, key: String, fetch: F) -> RefreshResult<T>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = std::result::Result<T, String>> + Send + 'static,
    {
        let mut entries = self.entries.lock().await;
        let entry = entries.entry(key.clone()).or_insert_with(|| RefreshEntry {
            cached: None,
            failed: None,
            flight: None,
        });
        if let Some((value, at)) = &entry.cached {
            if at.elapsed() < self.ttl {
                return Ok(value.clone());
            }
        }
        if let Some((error, at)) = &entry.failed {
            if at.elapsed() < self.backoff {
                return Err(error.clone());
            }
        }
        let mut receiver = if let Some(receiver) = &entry.flight {
            receiver.clone()
        } else {
            let (sender, receiver) = watch::channel(None);
            entry.flight = Some(receiver.clone());
            let cache = self.clone();
            tokio::spawn(async move {
                let outcome = AssertUnwindSafe(async {
                    match tokio::time::timeout(cache.timeout, fetch()).await {
                        Ok(Ok(value)) => Ok(Arc::new(value)),
                        Ok(Err(e)) => Err(e),
                        Err(_) => Err("metrics refresh timed out".into()),
                    }
                })
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err("metrics refresh task failed".into()));
                let mut entries = cache.entries.lock().await;
                if let Some(entry) = entries.get_mut(&key) {
                    match &outcome {
                        Ok(value) => {
                            entry.cached = Some((value.clone(), Instant::now()));
                            entry.failed = None;
                        }
                        Err(error) => {
                            entry.failed = Some((error.clone(), Instant::now()));
                        }
                    }
                    entry.flight = None;
                }
                let _ = sender.send(Some(outcome));
                drop(entries);
                tokio::time::sleep(cache.ttl.max(cache.backoff)).await;
                let mut entries = cache.entries.lock().await;
                let expired = entries.get(&key).is_some_and(|entry| {
                    entry.flight.is_none()
                        && entry
                            .cached
                            .as_ref()
                            .is_none_or(|(_, at)| at.elapsed() >= cache.ttl)
                        && entry
                            .failed
                            .as_ref()
                            .is_none_or(|(_, at)| at.elapsed() >= cache.backoff)
                });
                if expired {
                    entries.remove(&key);
                }
            });
            receiver
        };
        drop(entries);
        loop {
            if let Some(result) = receiver.borrow_and_update().clone() {
                return result;
            }
            receiver
                .changed()
                .await
                .map_err(|_| "metrics refresh task stopped".to_string())?;
        }
    }
}

static MONITOR_METRICS_CACHE: OnceLock<Arc<SharedRefresh<Value>>> = OnceLock::new();
static MONITOR_DELTA_CACHE: OnceLock<Arc<SharedRefresh<Value>>> = OnceLock::new();
fn monitor_key(server: &ServerConfig) -> String {
    // The configuration fingerprint changes when the destination or credentials
    // change, so an old endpoint's successful sample cannot mask a new failure.
    serde_json::to_string(server).unwrap_or_else(|_| server.id.clone())
}

async fn fetch_cached_monitor_metrics(
    app: &AppHandle,
    monitor: &ServerConfig,
) -> Result<Arc<Value>> {
    let cache = MONITOR_METRICS_CACHE.get_or_init(|| {
        SharedRefresh::new(
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(20),
        )
    });
    let key = monitor_key(monitor);
    let app = app.clone();
    let monitor = monitor.clone();
    cache
        .get(key, move || async move {
            // Status reads need only two points: the last sample and the prior
            // online sample used for the existing single-failure warning behavior.
            let command = latest_metrics_command("/var/lib/nodenet-monitor/metrics-cache.json");
            let raw = ssh::execute_with_timeout(&app, &monitor, &command, 18)
                .await
                .map_err(|e| e.to_string())?;
            tokio::task::spawn_blocking(move || {
                decode_compressed_json(&raw).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())?
        })
        .await
        .map_err(anyhow::Error::msg)
}

fn latest_metrics_command(path: &str) -> String {
    let path_json = serde_json::to_string(path).expect("serializing a path string");
    r#"python3 - <<'_NN_LATEST_'
import json, gzip, base64, sys
try:
    with open(__PATH__, encoding='utf-8') as handle:
        cache = json.load(handle)
except FileNotFoundError:
    cache = {}
latest = {sid: points[-2:] for sid, points in cache.items() if isinstance(points, list)}
sys.stdout.write(base64.b64encode(gzip.compress(json.dumps(latest, separators=(',', ':')).encode(), compresslevel=1)).decode())
_NN_LATEST_"#.replace("__PATH__", &path_json)
}

pub async fn fetch_shared_metrics_delta(
    app: &AppHandle,
    since: HashMap<String, i64>,
) -> Result<Arc<Value>> {
    let config = load_config()?;
    let Some(monitor) = monitor_server(&config)? else {
        return Ok(Arc::new(serde_json::json!({})));
    };
    let cache = MONITOR_DELTA_CACHE.get_or_init(|| {
        SharedRefresh::new(
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(METRICS_TRANSFER_TIMEOUT_SECS + 5),
        )
    });
    let app = app.clone();
    cache
        .get(monitor_key(&monitor), move || async move {
            fetch_metrics_delta(&app, &since)
                .await
                .map_err(|e| e.to_string())
        })
        .await
        .map_err(anyhow::Error::msg)
}

const MONITOR_DATA_DIR: &str = "/var/lib/nodenet-monitor";
const MONITOR_CONFIG_DIR: &str = "/etc/nodenet-monitor";
const MONITOR_CONFIG_PATH: &str = "/etc/nodenet-monitor/config.json";
const MONITOR_KEYS_DIR: &str = "/var/lib/nodenet-monitor/keys";
const MONITOR_AGENT_PATH: &str = "/usr/local/bin/nodenet-monitor-agent";
const MONITOR_SERVICE_PATH: &str = "/etc/systemd/system/nodenet-monitor.service";
const MONITOR_TIMER_PATH: &str = "/etc/systemd/system/nodenet-monitor.timer";
const REMOTE_EVENTS_PATH: &str = "/var/lib/nodenet-monitor/events.json";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MonitorAgentConfig<'a> {
    poll_interval_sec: u64,
    monitor_server_id: &'a str,
    monitor_host: &'a str,
    monitor_port: u16,
    monitor_user: &'a str,
    servers: &'a [ServerConfig],
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorSavedServer {
    pub id: String,
    pub name: String,
    pub host: String,
    pub ssh_port: u16,
    pub ssh_user: String,
    pub country: String,
    pub panel_url: Option<String>,
    pub ssh_key_path: Option<String>,
    pub has_local_config: bool,
}

pub fn is_enabled(config: &AppConfig) -> bool {
    config
        .monitor_server_id
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
        || config
            .monitor_bastion_id
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
}

pub fn monitor_server(config: &AppConfig) -> Result<Option<ServerConfig>> {
    if let Some(server_id) = config
        .monitor_server_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let server = config
            .servers
            .iter()
            .find(|server| server.id == server_id)
            .cloned()
            .with_context(|| format!("monitor server '{server_id}' was not found"))?;
        return Ok(Some(server));
    }

    if let Some(bastion_id) = config
        .monitor_bastion_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let bastion = config
            .bastions
            .iter()
            .find(|bastion| bastion.id == bastion_id)
            .with_context(|| format!("monitor bastion '{bastion_id}' was not found"))?;
        return Ok(Some(server_from_bastion(bastion)));
    }

    Ok(None)
}

async fn load_latest_cache(app: &AppHandle) -> Result<Option<Arc<Value>>> {
    let config = load_config()?;
    let Some(monitor) = monitor_server(&config)? else {
        return Ok(None);
    };

    let value = fetch_cached_monitor_metrics(app, &monitor).await?;
    Ok(Some(value))
}

pub async fn latest_metrics(app: &AppHandle, server_id: &str) -> Result<Option<ServerMetrics>> {
    let Some(cache) = load_latest_cache(app).await? else {
        return Ok(None);
    };

    latest_metrics_from_cache(&cache, server_id).map(Some)
}

pub async fn ping_from_monitor(
    app: &AppHandle,
    server: &ServerConfig,
) -> Result<Option<ssh::PingResult>> {
    let Some(cache) = load_latest_cache(app).await? else {
        return Ok(None);
    };

    let Some(history) = cache.get(&server.id).and_then(Value::as_array) else {
        return Ok(Some(ssh::PingResult {
            server_id: server.id.clone(),
            latency_ms: None,
            status: "unknown".to_string(),
            message: "No monitor sample yet".to_string(),
            checked_at: Utc::now(),
        }));
    };
    let Some(latest) = stable_latest_metric(history) else {
        return Ok(Some(ssh::PingResult {
            server_id: server.id.clone(),
            latency_ms: None,
            status: "unknown".to_string(),
            message: "No monitor sample yet".to_string(),
            checked_at: Utc::now(),
        }));
    };

    let latest_sample = history.last().unwrap_or(latest);
    let is_transient_failure = !metric_is_online(latest_sample) && metric_is_online(latest);

    let is_online = latest
        .get("isOnline")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let ping_ms = latest
        .get("pingMs")
        .and_then(Value::as_f64)
        .map(|value| value.round().max(0.0) as u128);
    let status = if !is_online {
        "offline"
    } else if ping_ms.is_some_and(|value| value > 1_000) || is_transient_failure {
        "warning"
    } else {
        "online"
    };

    Ok(Some(ssh::PingResult {
        server_id: server.id.clone(),
        latency_ms: ping_ms,
        status: status.to_string(),
        message: if is_transient_failure {
            "Monitor sample, last check failed once".to_string()
        } else {
            "Monitor sample".to_string()
        },
        checked_at: Utc::now(),
    }))
}

pub async fn load_events(app: &AppHandle) -> Result<Option<Vec<crate::alerts::AlertEvent>>> {
    let config = load_config()?;
    let Some(monitor) = monitor_server(&config)? else {
        return Ok(None);
    };

    let raw = read_remote_file(app, &monitor, REMOTE_EVENTS_PATH, "[]").await?;
    let events = parse_monitor_events(&raw).context("failed to parse monitor events")?;
    Ok(Some(events))
}

pub async fn list_saved_servers(app: &AppHandle) -> Result<Vec<MonitorSavedServer>> {
    let config = load_config()?;
    let monitor = monitor_server(&config)?.context("Choose a monitor server first")?;
    let value = remote_monitor_config(app, &monitor).await?;
    let servers = value
        .get("servers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|value| monitor_saved_server_from_value(value, &config))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    Ok(servers)
}

pub async fn delete_saved_server(app: &AppHandle, server_id: &str) -> Result<String> {
    let config = load_config()?;
    let monitor = monitor_server(&config)?.context("Choose a monitor server first")?;
    let server_id_json = serde_json::to_string(server_id)?;
    let script = r#"
import json
import os
import pathlib

SERVER_ID = __SERVER_ID__
CONFIG_PATH = pathlib.Path("/etc/nodenet-monitor/config.json")
DATA_DIR = pathlib.Path("/var/lib/nodenet-monitor")
METRICS_PATH = DATA_DIR / "metrics-cache.json"
EVENTS_PATH = DATA_DIR / "events.json"
RUNTIME_PATH = DATA_DIR / "runtime.json"
KEYS_DIR = DATA_DIR / "keys"

def load_json(path, fallback):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            return json.load(handle)
    except Exception:
        return fallback

def save_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = pathlib.Path(str(path) + ".tmp")
    with open(tmp, "w", encoding="utf-8") as handle:
        json.dump(value, handle, ensure_ascii=False, indent=2)
    os.replace(tmp, path)

def sanitize(value):
    cleaned = "".join(character if (character.isascii() and character.isalnum()) or character in "._-" else "_" for character in value)
    cleaned = cleaned.strip("._-")
    return cleaned or "server"

config = load_json(CONFIG_PATH, {"servers": []})
servers = config.get("servers") if isinstance(config.get("servers"), list) else []
before = len(servers)
config["servers"] = [server for server in servers if str(server.get("id") or "") != SERVER_ID]
removed = before - len(config["servers"])
save_json(CONFIG_PATH, config)

metrics = load_json(METRICS_PATH, {})
if isinstance(metrics, dict):
    metrics.pop(SERVER_ID, None)
    save_json(METRICS_PATH, metrics)

events = load_json(EVENTS_PATH, [])
if isinstance(events, list):
    events = [event for event in events if str(event.get("serverId") or "") != SERVER_ID]
    save_json(EVENTS_PATH, events)

runtime = load_json(RUNTIME_PATH, {})
if isinstance(runtime, dict):
    down = runtime.get("downServers")
    if isinstance(down, list):
        runtime["downServers"] = [item for item in down if str(item) != SERVER_ID]
    high_since = runtime.get("highCpuSince")
    if isinstance(high_since, dict):
        high_since.pop(SERVER_ID, None)
    high_alerted = runtime.get("highCpuAlerted")
    if isinstance(high_alerted, list):
        runtime["highCpuAlerted"] = [item for item in high_alerted if str(item) != SERVER_ID]
    fail_counts = runtime.get("failCounts")
    if isinstance(fail_counts, dict):
        fail_counts.pop(SERVER_ID, None)
    cpu_stats = runtime.get("cpuStats")
    if isinstance(cpu_stats, dict):
        cpu_stats.pop(SERVER_ID, None)
    save_json(RUNTIME_PATH, runtime)

safe_id = sanitize(SERVER_ID)
for suffix in ("target", "bastion"):
    key_path = KEYS_DIR / f"{safe_id}-{suffix}"
    try:
        key_path.unlink()
    except FileNotFoundError:
        pass

print(f"Removed {removed} monitor server record(s) for {SERVER_ID}")
"#
    .replace("__SERVER_ID__", &server_id_json);
    let command = format!(
        r#"set -e
SUDO=""
if [ "$(id -u)" -ne 0 ]; then SUDO="sudo"; fi
$SUDO python3 - <<'PY'
{script}
PY
$SUDO systemctl start nodenet-monitor.service >/dev/null 2>&1 || true
"#
    );

    ssh::execute_combined(app, &monitor, &command, 60).await
}

pub async fn install_agent(app: &AppHandle) -> Result<String> {
    let config = load_config()?;
    install_agent_with_servers(app, config.servers.clone()).await
}

pub async fn reinstall_agent(app: &AppHandle) -> Result<String> {
    let config = load_config()?;
    let monitor = monitor_server(&config)?.context("Choose a monitor server first")?;
    let monitor_server_ids = remote_monitor_config(app, &monitor)
        .await?
        .get("servers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|value| json_string(value, "id"))
        .collect::<HashSet<_>>();
    let servers = if monitor_server_ids.is_empty() {
        config.servers.clone()
    } else {
        config
            .servers
            .iter()
            .filter(|server| monitor_server_ids.contains(&server.id))
            .cloned()
            .collect()
    };

    install_agent_with_servers(app, servers).await
}

async fn install_agent_with_servers(app: &AppHandle, servers: Vec<ServerConfig>) -> Result<String> {
    let config = load_config()?;
    let monitor = monitor_server(&config)?.context("Choose a monitor server first")?;
    let upload_id = Uuid::new_v4().simple().to_string();
    let agent_servers = prepare_agent_servers(app, &monitor, &servers, &upload_id).await?;
    let agent_config = MonitorAgentConfig {
        poll_interval_sec: config.poll_interval_sec.max(5),
        monitor_server_id: &monitor.id,
        monitor_host: &monitor.host,
        monitor_port: monitor.ssh_port,
        monitor_user: &monitor.ssh_user,
        servers: &agent_servers,
    };
    let agent_config = serde_json::to_string_pretty(&agent_config)?;

    let temp_dir = std::env::temp_dir().join(format!("nodenet-monitor-{upload_id}"));
    fs::create_dir_all(&temp_dir)?;

    struct TempDirGuard(std::path::PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _temp_guard = TempDirGuard(temp_dir.clone());

    let agent_path = temp_dir.join("nodenet-monitor-agent.py");
    let config_path = temp_dir.join("config.json");
    let service_path = temp_dir.join("nodenet-monitor.service");
    let timer_path = temp_dir.join("nodenet-monitor.timer");
    fs::write(&agent_path, agent_script())?;
    fs::write(&config_path, agent_config)?;
    fs::write(&service_path, service_unit())?;
    fs::write(&timer_path, timer_unit(config.poll_interval_sec.max(5)))?;

    let remote_agent_tmp = format!("/tmp/nodenet-monitor-agent-{upload_id}.py");
    let remote_config_tmp = format!("/tmp/nodenet-monitor-config-{upload_id}.json");
    let remote_service_tmp = format!("/tmp/nodenet-monitor-service-{upload_id}.service");
    let remote_timer_tmp = format!("/tmp/nodenet-monitor-timer-{upload_id}.timer");

    ssh::upload_file(app, &monitor, &agent_path, &remote_agent_tmp).await?;
    ssh::upload_file(app, &monitor, &config_path, &remote_config_tmp).await?;
    ssh::upload_file(app, &monitor, &service_path, &remote_service_tmp).await?;
    ssh::upload_file(app, &monitor, &timer_path, &remote_timer_tmp).await?;

    let install_command = format!(
        r#"set -e
SUDO=""
if [ "$(id -u)" -ne 0 ]; then SUDO="sudo"; fi
$SUDO systemctl stop nodenet-monitor.timer nodenet-monitor.service >/dev/null 2>&1 || true
$SUDO systemctl reset-failed nodenet-monitor.timer nodenet-monitor.service >/dev/null 2>&1 || true
$SUDO mkdir -p {config_dir} {data_dir}
$SUDO mkdir -p {keys_dir}
if [ -e {agent_tmp} ]; then
  $SUDO python3 -m py_compile {agent_tmp}
  $SUDO mv {agent_tmp} {agent_path}
  $SUDO chmod 755 {agent_path}
fi
if [ -e {config_tmp} ]; then
  $SUDO mv {config_tmp} {config_path}
  $SUDO chmod 644 {config_path}
fi
if [ -e {service_tmp} ]; then
  $SUDO mv {service_tmp} {service_path}
  $SUDO chmod 644 {service_path}
fi
if [ -e {timer_tmp} ]; then
  $SUDO mv {timer_tmp} {timer_path}
  $SUDO chmod 644 {timer_path}
fi
for key_tmp in /tmp/nodenet-monitor-key-*.{upload_id}.tmp; do
  [ -e "$key_tmp" ] || continue
  key_name=$(basename "$key_tmp")
  key_name=${{key_name#nodenet-monitor-key-}}
  key_name=${{key_name%.{upload_id}.tmp}}
  $SUDO mv "$key_tmp" "{keys_dir}/$key_name"
  $SUDO chmod 600 "{keys_dir}/$key_name"
done
$SUDO systemctl daemon-reload
$SUDO systemctl enable nodenet-monitor.timer
$SUDO systemctl start nodenet-monitor.timer
if ! $SUDO systemctl start nodenet-monitor.service; then
  $SUDO systemctl status nodenet-monitor.service nodenet-monitor.timer --no-pager --lines=40 || true
  $SUDO journalctl -u nodenet-monitor.service -u nodenet-monitor.timer -n 120 --no-pager || true
  exit 1
fi
$SUDO systemctl status nodenet-monitor.service --no-pager --lines=0 || true
"#,
        config_dir = MONITOR_CONFIG_DIR,
        data_dir = MONITOR_DATA_DIR,
        keys_dir = MONITOR_KEYS_DIR,
        upload_id = upload_id,
        agent_tmp = shell_single_quote(&remote_agent_tmp),
        agent_path = MONITOR_AGENT_PATH,
        config_tmp = shell_single_quote(&remote_config_tmp),
        config_path = MONITOR_CONFIG_PATH,
        service_tmp = shell_single_quote(&remote_service_tmp),
        service_path = MONITOR_SERVICE_PATH,
        timer_tmp = shell_single_quote(&remote_timer_tmp),
        timer_path = MONITOR_TIMER_PATH,
    );

    let output = ssh::execute_combined(app, &monitor, &install_command, 120).await?;
    Ok(output)
}

fn monitor_saved_server_from_value(
    value: &Value,
    config: &AppConfig,
) -> Option<MonitorSavedServer> {
    let id = json_string(value, "id")?;
    let name = json_string(value, "name").unwrap_or_else(|| id.clone());
    let host = json_string(value, "host").unwrap_or_default();
    let ssh_user = json_string(value, "sshUser").unwrap_or_else(|| "root".to_string());
    let country = json_string(value, "country").unwrap_or_else(|| "US".to_string());
    let ssh_port = value
        .get("sshPort")
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse::<u64>().ok()))
        })
        .and_then(|value| u16::try_from(value).ok())
        .unwrap_or(22);
    let has_local_config = config.servers.iter().any(|server| server.id == id);

    Some(MonitorSavedServer {
        id,
        name,
        host,
        ssh_port,
        ssh_user,
        country,
        panel_url: json_string(value, "panelUrl"),
        ssh_key_path: json_string(value, "sshKeyPath"),
        has_local_config,
    })
}

fn parse_monitor_events(raw: &str) -> Result<Vec<crate::alerts::AlertEvent>> {
    let Some(value) = parse_json_value_from_output(raw, '[', ']') else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Ok(Vec::new());
    };

    Ok(items
        .iter()
        .filter_map(monitor_event_from_value)
        .collect::<Vec<_>>())
}

fn monitor_event_from_value(value: &Value) -> Option<crate::alerts::AlertEvent> {
    let timestamp = json_string(value, "timestamp")
        .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
        .map(|value| value.with_timezone(&Utc))
        .unwrap_or_else(Utc::now);
    let message = json_string(value, "message")?;
    Some(crate::alerts::AlertEvent {
        id: json_string(value, "id").unwrap_or_else(|| Uuid::new_v4().to_string()),
        level: json_string(value, "level").unwrap_or_else(|| "info".to_string()),
        kind: json_string(value, "kind").unwrap_or_else(|| "monitor".to_string()),
        server_id: json_string(value, "serverId"),
        server_name: json_string(value, "serverName"),
        message,
        timestamp,
    })
}

fn parse_json_value_from_output(raw: &str, open: char, close: char) -> Option<Value> {
    let trimmed = raw.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }

    let start = trimmed.find(open)?;
    let end = trimmed.rfind(close)?;
    if end <= start {
        return None;
    }

    serde_json::from_str::<Value>(&trimmed[start..=end]).ok()
}

fn json_string(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

fn server_from_bastion(bastion: &BastionConfig) -> ServerConfig {
    ServerConfig {
        id: format!("bastion:{}", bastion.id),
        name: bastion.name.clone(),
        host: bastion.host.clone(),
        ssh_port: bastion.port,
        ssh_user: bastion.user.clone(),
        country: "US".to_string(),
        panel_url: None,
        panel_user: None,
        ssh_key_path: bastion.ssh_key_path.clone(),
        bastion_host: None,
        bastion_port: None,
        bastion_user: None,
        bastion_ssh_key_path: None,
        ssh_key_passphrase: None,
        ssl_verify: false,
    }
}

pub async fn sync_server_ssh_key(app: &AppHandle, server_id: &str) -> Result<String> {
    let config = load_config()?;
    if !is_enabled(&config) {
        return Ok("Monitor server is not configured".to_string());
    }

    let selected = config
        .servers
        .iter()
        .find(|server| server.id == server_id)
        .cloned()
        .with_context(|| format!("server '{server_id}' was not found"))?;
    let monitor = monitor_server(&config)?.context("Choose a monitor server first")?;
    let remote_config = remote_monitor_config(app, &monitor).await?;
    let mut monitor_server_ids = remote_config
        .get("servers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|value| json_string(value, "id"))
        .collect::<HashSet<_>>();
    monitor_server_ids.insert(selected.id.clone());

    let mut servers = config
        .servers
        .iter()
        .filter(|server| monitor_server_ids.contains(&server.id))
        .cloned()
        .collect::<Vec<_>>();
    if !servers.iter().any(|server| server.id == selected.id) {
        servers.push(selected);
    }

    install_agent_with_servers(app, servers).await
}

async fn remote_monitor_config(app: &AppHandle, monitor: &ServerConfig) -> Result<Value> {
    let raw = read_remote_file(app, monitor, MONITOR_CONFIG_PATH, r#"{"servers":[]}"#).await?;
    Ok(parse_json_value_from_output(&raw, '{', '}')
        .unwrap_or_else(|| serde_json::json!({ "servers": [] })))
}

fn latest_metrics_from_cache(cache: &Value, server_id: &str) -> Result<ServerMetrics> {
    let history = cache
        .get(server_id)
        .and_then(Value::as_array)
        .with_context(|| format!("monitor has no metrics for '{server_id}' yet"))?;
    let latest = stable_latest_metric(history)
        .with_context(|| format!("monitor has no metrics for '{server_id}' yet"))?;

    serde_json::from_value::<ServerMetrics>(latest.clone())
        .context("failed to decode latest monitor metrics")
}

fn stable_latest_metric(history: &[Value]) -> Option<&Value> {
    let latest = history.last()?;
    if metric_is_online(latest) {
        return Some(latest);
    }

    let Some(previous) = history.iter().rev().nth(1) else {
        return Some(latest);
    };
    if metric_is_online(previous) {
        return Some(previous);
    }

    Some(latest)
}

fn metric_is_online(value: &Value) -> bool {
    value
        .get("isOnline")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

async fn prepare_agent_servers(
    app: &AppHandle,
    monitor: &ServerConfig,
    servers: &[ServerConfig],
    upload_id: &str,
) -> Result<Vec<ServerConfig>> {
    let mut prepared = Vec::with_capacity(servers.len());

    for server in servers {
        let mut server = server.clone();
        if !is_same_endpoint(&server, monitor) {
            if let Some(remote_path) = upload_key_to_monitor(
                app,
                monitor,
                server.ssh_key_path.as_deref(),
                &server.id,
                "target",
                upload_id,
            )
            .await?
            {
                server.ssh_key_path = Some(remote_path);
            }
        }

        if !bastion_is_monitor(&server, monitor) {
            if let Some(remote_path) = upload_key_to_monitor(
                app,
                monitor,
                server.bastion_ssh_key_path.as_deref(),
                &server.id,
                "bastion",
                upload_id,
            )
            .await?
            {
                server.bastion_ssh_key_path = Some(remote_path);
            }
        }

        prepared.push(server);
    }

    Ok(prepared)
}

async fn upload_key_to_monitor(
    app: &AppHandle,
    monitor: &ServerConfig,
    local_path: Option<&str>,
    server_id: &str,
    suffix: &str,
    upload_id: &str,
) -> Result<Option<String>> {
    let Some(local_path) = local_path.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if local_path.starts_with(MONITOR_KEYS_DIR) {
        return Ok(Some(local_path.to_string()));
    }

    let local_path = crate::util::expand_tilde(local_path);
    let local_path = PathBuf::from(local_path);
    if !local_path.is_file() {
        return Ok(None);
    }

    let safe_server_id = sanitize_filename(server_id);
    let safe_suffix = sanitize_filename(suffix);
    let key_name = format!("{safe_server_id}-{safe_suffix}");
    let remote_path = format!("{MONITOR_KEYS_DIR}/{key_name}");
    let remote_tmp_path = format!("/tmp/nodenet-monitor-key-{key_name}.{upload_id}.tmp");
    ssh::upload_file(app, monitor, &local_path, &remote_tmp_path).await?;
    Ok(Some(remote_path))
}

fn is_same_endpoint(left: &ServerConfig, right: &ServerConfig) -> bool {
    left.host.trim().eq_ignore_ascii_case(right.host.trim())
        && left.ssh_port == right.ssh_port
        && left.ssh_user.trim() == right.ssh_user.trim()
}

fn bastion_is_monitor(server: &ServerConfig, monitor: &ServerConfig) -> bool {
    let Some(host) = server
        .bastion_host
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return false;
    };
    let user = server
        .bastion_user
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(server.ssh_user.as_str());

    host.eq_ignore_ascii_case(monitor.host.trim())
        && server.bastion_port.unwrap_or(22) == monitor.ssh_port
        && user == monitor.ssh_user.trim()
}

fn sanitize_filename(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches(['.', '_', '-'])
        .to_string();

    if sanitized.is_empty() {
        Uuid::new_v4().simple().to_string()
    } else {
        sanitized
    }
}

async fn read_remote_file(
    app: &AppHandle,
    monitor: &ServerConfig,
    remote_path: &str,
    fallback: &str,
) -> Result<String> {
    let command = format!(
        "if [ -f {path} ]; then cat {path}; else printf %s {fallback}; fi",
        path = shell_single_quote(remote_path),
        fallback = shell_single_quote(fallback),
    );
    ssh::execute(app, monitor, &command).await
}

/// Bulk-transfer timeout for the monitor's metrics cache. The file can reach
/// hundreds of MB uncompressed; gzip brings that down ~10x, but keep a wide
/// margin over `SSH_COMMAND_TIMEOUT_SECS` so a slow link doesn't turn into an
/// empty history on the client.
const METRICS_TRANSFER_TIMEOUT_SECS: u64 = 180;

/// Decode `base64(gzip(json))` (or plain base64 JSON, e.g. `e30=` for `{}`).
pub(crate) fn decode_compressed_json(raw: &str) -> Result<Value> {
    use std::io::Read as _;

    let trimmed: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = STANDARD
        .decode(trimmed.as_bytes())
        .context("monitor returned malformed base64 payload")?;
    let is_gzip = bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b;
    let json = if is_gzip {
        let mut decoder = flate2::read::GzDecoder::new(&bytes[..]);
        let mut out = String::new();
        decoder
            .read_to_string(&mut out)
            .context("monitor returned corrupted gzip payload")?;
        out
    } else {
        String::from_utf8(bytes).context("monitor returned non-UTF8 payload")?
    };
    serde_json::from_str::<Value>(json.trim()).context("monitor returned invalid JSON")
}

fn service_unit() -> &'static str {
    r#"[Unit]
Description=NodeNet remote monitor agent
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
TimeoutStartSec=180
ExecStart=/usr/local/bin/nodenet-monitor-agent
"#
}

fn timer_unit(interval_sec: u64) -> String {
    format!(
        r#"[Unit]
Description=Run NodeNet remote monitor agent

[Timer]
OnBootSec=20
OnUnitActiveSec={interval_sec}
AccuracySec=5
Persistent=true

[Install]
WantedBy=timers.target
"#
    )
}

fn agent_script() -> String {
    AGENT_SCRIPT.replace("__METRICS_SCRIPT__", metrics::METRICS_SCRIPT)
}

const AGENT_SCRIPT: &str = r#"#!/usr/bin/env python3
import json
import os
import pathlib
import shlex
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone

CONFIG_PATH = "/etc/nodenet-monitor/config.json"
DATA_DIR = pathlib.Path("/var/lib/nodenet-monitor")
METRICS_PATH = DATA_DIR / "metrics-cache.json"
EVENTS_PATH = DATA_DIR / "events.json"
RUNTIME_PATH = DATA_DIR / "runtime.json"
MAX_EVENTS = 500
MAX_POINTS_PER_SERVER = 20000
# Longest gap between polls that is still averaged from cpu_stat counters.
CPU_STAT_MAX_GAP_SEC = 900

METRICS_SCRIPT = r'''__METRICS_SCRIPT__'''

def utc_now():
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")

def load_json(path, fallback):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            return json.load(handle)
    except Exception:
        return fallback

def save_json(path, value):
    tmp = pathlib.Path(str(path) + ".tmp")
    with open(tmp, "w", encoding="utf-8") as handle:
        # Compact output: the metrics cache holds hundreds of thousands of
        # points and pretty-printing roughly triples its size on disk and
        # over the wire.
        json.dump(value, handle, ensure_ascii=False, separators=(",", ":"))
    os.replace(tmp, path)

def ensure_dict(value):
    return value if isinstance(value, dict) else {}

def ensure_list(value):
    return value if isinstance(value, list) else []

def parse_float(value, default=0.0):
    try:
        return float(str(value).strip().replace(",", "."))
    except Exception:
        return default

def parse_int(value, default=0):
    try:
        s = str(value).strip()
        return int(s) if s.lstrip("-").isdigit() else int(float(s))
    except Exception:
        return default

def round_one(value):
    return round(float(value), 1)

def format_uptime(seconds):
    seconds = int(seconds)
    days = seconds // 86400
    hours = (seconds % 86400) // 3600
    minutes = (seconds % 3600) // 60
    if days > 0:
        return f"{days}d {hours}h"
    if hours > 0:
        return f"{hours}h {minutes}m"
    return f"{minutes}m"

def parse_values(output):
    values = {}
    for line in output.splitlines():
        if "=" in line:
            key, value = line.split("=", 1)
            values[key.strip()] = value.strip()
    return values

def parse_cpu_stat(values):
    parts = str(values.get("cpu_stat") or "").split()
    if len(parts) != 2 or not all(part.isdigit() for part in parts):
        return None
    total, idle = int(parts[0]), int(parts[1])
    return (total, idle) if total > 0 else None

def interval_cpu_percent(previous, current, uptime_sec, now):
    # Average CPU use since the previous poll (what node_exporter + rate()
    # reports). None without a usable previous sample: first run, reboot or a
    # long gap. The script's own 1 s sample is kept in that case.
    if not isinstance(previous, dict) or current is None:
        return None
    try:
        prev_total, prev_idle, prev_at = int(previous["total"]), int(previous["idle"]), float(previous["at"])
    except (KeyError, TypeError, ValueError):
        return None
    age = now - prev_at
    total_delta = current[0] - prev_total
    if age <= 0 or age > CPU_STAT_MAX_GAP_SEC or uptime_sec < age or total_delta <= 0:
        return None
    idle_delta = max(0, min(total_delta, current[1] - prev_idle))
    return (total_delta - idle_delta) / total_delta * 100.0

def parse_metrics(server_id, values, ping_ms):
    load = [parse_float(item) for item in values.get("load_average", "0 0 0").split()[:3]]
    while len(load) < 3:
        load.append(0.0)
    cores = max(1, parse_int(values.get("cpu_cores"), 1))
    cpu = parse_float(values.get("cpu_percent"), (load[0] / cores) * 100.0)
    ram_total = parse_int(values.get("ram_total_mb"))
    ram_used = parse_int(values.get("ram_used_mb"))
    ram_percent = (ram_used / ram_total * 100.0) if ram_total else 0.0
    rx = parse_int(values.get("rx_bytes"))
    tx = parse_int(values.get("tx_bytes"))
    total_rx = parse_int(values.get("total_rx_bytes"), rx)
    total_tx = parse_int(values.get("total_tx_bytes"), tx)
    uptime_sec = parse_int(values.get("uptime_sec"))
    return {
        "serverId": server_id,
        "timestamp": utc_now(),
        "cpuPercent": round_one(max(0.0, cpu)),
        "ramUsedMb": ram_used,
        "ramTotalMb": ram_total,
        "ramPercent": round_one(max(0.0, min(100.0, ram_percent))),
        "diskUsed": values.get("disk_used") or "--",
        "diskTotal": values.get("disk_total") or "--",
        "diskPercent": round_one(max(0.0, min(100.0, parse_float(values.get("disk_percent"))))),
        "loadAverage": [round_one(item) for item in load[:3]],
        "uptimeSec": uptime_sec,
        "uptime": format_uptime(uptime_sec),
        "rxBytes": rx,
        "txBytes": tx,
        "totalRxBytes": total_rx,
        "totalTxBytes": total_tx,
        "totalTrafficBytes": total_rx + total_tx,
        "pingMs": round_one(parse_float(values.get("google_204_ms"))) if values.get("google_204_ms") else None,
        "isOnline": True,
    }

def same_endpoint(server, host, port, user):
    return (
        str(server.get("host", "")).strip().lower() == str(host or "").strip().lower()
        and int(server.get("sshPort") or 22) == int(port or 22)
        and str(server.get("sshUser", "")).strip() == str(user or "").strip()
    )

def is_monitor_server(config, server):
    return server.get("id") == config.get("monitorServerId") or same_endpoint(
        server,
        config.get("monitorHost"),
        config.get("monitorPort") or 22,
        config.get("monitorUser"),
    )

def bastion_is_monitor(config, server):
    host = (server.get("bastionHost") or "").strip()
    if not host:
        return False
    return (
        host.lower() == str(config.get("monitorHost") or "").strip().lower()
        and int(server.get("bastionPort") or 22) == int(config.get("monitorPort") or 22)
        and str(server.get("bastionUser") or server.get("sshUser") or "").strip() == str(config.get("monitorUser") or "").strip()
    )

def ssh_command(config, server):
    args = [
        "ssh",
        "-o", "BatchMode=yes",
        "-o", "StrictHostKeyChecking=accept-new",
        "-o", "ConnectTimeout=8",
        "-o", "ServerAliveInterval=5",
        "-o", "ServerAliveCountMax=1",
        "-p", str(server.get("sshPort") or 22),
    ]
    key_path = (server.get("sshKeyPath") or "").strip()
    if key_path:
        args += ["-i", key_path, "-o", "IdentitiesOnly=yes"]
    bastion_host = (server.get("bastionHost") or "").strip()
    if bastion_host and not bastion_is_monitor(config, server):
        bastion_user = (server.get("bastionUser") or server.get("sshUser") or "root").strip()
        bastion_port = int(server.get("bastionPort") or 22)
        bastion_key = (server.get("bastionSshKeyPath") or "").strip()
        if bastion_key:
            proxy = "ssh -W %h:%p -o BatchMode=yes -o StrictHostKeyChecking=accept-new -p {} -i {} -o IdentitiesOnly=yes {}".format(
                bastion_port,
                shlex.quote(bastion_key),
                shlex.quote(f"{bastion_user}@{bastion_host}"),
            )
            args += ["-o", f"ProxyCommand={proxy}"]
        else:
            args += ["-o", f"ProxyJump={bastion_user}@{bastion_host}:{bastion_port}"]
    args.append(f"{server.get('sshUser') or 'root'}@{server.get('host')}")
    return args

def run_metrics(config, server):
    started = time.monotonic()
    if is_monitor_server(config, server):
        result = subprocess.run(["/bin/sh", "-lc", METRICS_SCRIPT], capture_output=True, text=True, timeout=25)
    else:
        result = subprocess.run(ssh_command(config, server) + [METRICS_SCRIPT], capture_output=True, text=True, timeout=35)
    if result.returncode != 0:
        raise RuntimeError((result.stderr or result.stdout or "ssh failed").strip())
    values = parse_values(result.stdout)
    return parse_metrics(server.get("id"), values, (time.monotonic() - started) * 1000.0), parse_cpu_stat(values)

def offline_point(server_id, previous=None):
    previous = previous or {}
    rx = int(previous.get("totalRxBytes") or previous.get("rxBytes") or 0)
    tx = int(previous.get("totalTxBytes") or previous.get("txBytes") or 0)
    return {
        "serverId": server_id,
        "timestamp": utc_now(),
        "cpuPercent": 0,
        "ramUsedMb": 0,
        "ramTotalMb": 0,
        "ramPercent": 0,
        "diskUsed": previous.get("diskUsed") or "--",
        "diskTotal": previous.get("diskTotal") or "--",
        "diskPercent": 0,
        "loadAverage": [0, 0, 0],
        "uptimeSec": 0,
        "uptime": "Offline",
        "rxBytes": rx,
        "txBytes": tx,
        "totalRxBytes": rx,
        "totalTxBytes": tx,
        "totalTrafficBytes": rx + tx,
        "pingMs": None,
        "isOnline": False,
    }

def push_event(events, level, kind, server, message):
    events.insert(0, {
        "id": f"{int(time.time() * 1000)}-{server.get('id')}-{kind}",
        "level": level,
        "kind": kind,
        "serverId": server.get("id"),
        "serverName": server.get("name"),
        "message": message,
        "timestamp": utc_now(),
    })
    del events[MAX_EVENTS:]

def main():
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    config = ensure_dict(load_json(CONFIG_PATH, {}))
    cache = ensure_dict(load_json(METRICS_PATH, {}))
    events = ensure_list(load_json(EVENTS_PATH, []))
    runtime = ensure_dict(load_json(RUNTIME_PATH, {"downServers": [], "highCpuSince": {}, "highCpuAlerted": [], "failCounts": {}}))
    down_servers = runtime.get("downServers")
    high_since_raw = runtime.get("highCpuSince")
    high_alerted_raw = runtime.get("highCpuAlerted")
    fail_counts_raw = runtime.get("failCounts")
    down = set(str(item) for item in down_servers) if isinstance(down_servers, list) else set()
    high_since = high_since_raw if isinstance(high_since_raw, dict) else {}
    high_alerted = set(str(item) for item in high_alerted_raw) if isinstance(high_alerted_raw, list) else set()
    fail_counts = fail_counts_raw if isinstance(fail_counts_raw, dict) else {}
    cpu_stats_raw = runtime.get("cpuStats")
    cpu_stats = cpu_stats_raw if isinstance(cpu_stats_raw, dict) else {}
    now = time.time()

    servers = config.get("servers")
    if not isinstance(servers, list):
        servers = []

    valid_servers = [server for server in servers if isinstance(server, dict) and server.get("id")]

    valid_ids = set(str(server.get("id")) for server in valid_servers)
    cpu_stats = {key: value for key, value in cpu_stats.items() if key in valid_ids}

    def collect(server):
        try:
            point, cpu_stat = run_metrics(config, server)
            return point, cpu_stat, None
        except Exception as error:
            return None, None, error

    if valid_servers:
        with ThreadPoolExecutor(max_workers=min(len(valid_servers), 16)) as executor:
            results = list(executor.map(collect, valid_servers))
    else:
        results = []

    for server, (point, cpu_stat, error) in zip(valid_servers, results):
        server_id = server.get("id")
        history = cache.get(server_id) or []
        if not isinstance(history, list):
            history = []
        previous = history[-1] if history else None
        if not isinstance(previous, dict):
            previous = None
        if error is None:
            interval_cpu = interval_cpu_percent(cpu_stats.get(server_id), cpu_stat, point.get("uptimeSec", 0), now)
            if interval_cpu is not None:
                point["cpuPercent"] = round_one(interval_cpu)
            if cpu_stat is None:
                cpu_stats.pop(server_id, None)
            else:
                cpu_stats[server_id] = {"total": cpu_stat[0], "idle": cpu_stat[1], "at": now}
            fail_counts.pop(server_id, None)
            if server_id in down:
                down.remove(server_id)
            if point.get("cpuPercent", 0) >= 90:
                high_since.setdefault(server_id, now)
                if now - float(high_since.get(server_id) or now) >= 60 and server_id not in high_alerted:
                    high_alerted.add(server_id)
                    push_event(events, "warn", "cpu_high", server, f"{server.get('name')} CPU has been above 90% for more than 60 sec ({point.get('cpuPercent'):.1f}%)")
            else:
                high_since.pop(server_id, None)
                high_alerted.discard(server_id)
        else:
            fail_count = int(fail_counts.get(server_id) or 0) + 1
            fail_counts[server_id] = fail_count
            point = offline_point(server_id, previous)
            if fail_count >= 2 and server_id not in down:
                down.add(server_id)
                push_event(events, "error", "server_down", server, f"{server.get('name')} is unavailable from monitor: {error}")
            high_since.pop(server_id, None)
            high_alerted.discard(server_id)
        history.append(point)
        cache[server_id] = history[-MAX_POINTS_PER_SERVER:]

    runtime = {
        "downServers": sorted(down),
        "highCpuSince": high_since,
        "highCpuAlerted": sorted(high_alerted),
        "failCounts": fail_counts,
        "cpuStats": cpu_stats,
    }
    save_json(METRICS_PATH, cache)
    save_json(EVENTS_PATH, events[:MAX_EVENTS])
    save_json(RUNTIME_PATH, runtime)

if __name__ == "__main__":
    main()
"#;

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Fetch only metric points that are newer than the timestamps in `since`.
/// `since` maps server IDs to the last known timestamp in milliseconds.
/// Returns a JSON object with the same shape as the full metrics cache,
/// containing only the new points for each server.
pub async fn fetch_metrics_delta(app: &AppHandle, since: &HashMap<String, i64>) -> Result<Value> {
    let config = load_config()?;
    let Some(monitor) = monitor_server(&config)? else {
        return Ok(Value::Object(Default::default()));
    };
    let since_json = serde_json::to_string(since)?;
    let since_b64 = STANDARD.encode(since_json.as_bytes());
    let command = delta_command(&since_b64);
    let raw =
        ssh::execute_with_timeout(app, &monitor, &command, METRICS_TRANSFER_TIMEOUT_SECS).await?;
    tokio::task::spawn_blocking(move || decode_compressed_json(&raw)).await?
}

fn delta_command(since_b64: &str) -> String {
    // since_b64 is base64-encoded JSON — only [A-Za-z0-9+/=] chars,
    // so it cannot escape the heredoc or inject Python code.
    format!(
        r#"python3 - <<'_NN_DELTA_'
import json, base64
from datetime import datetime, timezone

def parse_ms(ts):
    try:
        s = (str(ts)[:-1] + "+00:00") if str(ts).endswith("Z") else str(ts)
        return int(datetime.fromisoformat(s).timestamp() * 1000)
    except Exception:
        return 0

SINCE = json.loads(base64.b64decode(b"{since_b64}").decode())
try:
    with open("/var/lib/nodenet-monitor/metrics-cache.json", "r", encoding="utf-8") as fh:
        cache = json.load(fh)
except Exception:
    cache = {{}}

result = {{}}
for sid, pts in (cache if isinstance(cache, dict) else {{}}).items():
    cutoff = int(SINCE.get(sid, 0))
    result[sid] = [
        p for p in (pts if isinstance(pts, list) else [])
        if isinstance(p, dict) and parse_ms(p.get("timestamp") or "") > cutoff
    ]

import sys, gzip, base64
payload = gzip.compress(json.dumps(result, ensure_ascii=False, separators=(",", ":")).encode(), compresslevel=1)
sys.stdout.write(base64.b64encode(payload).decode())
_NN_DELTA_"#,
        since_b64 = since_b64
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn status_projection_transfers_only_two_latest_samples() {
        let path = std::env::temp_dir().join(format!(
            "nodenet-monitor-projection-{}.json",
            uuid::Uuid::new_v4()
        ));
        let points: Vec<Value> = (0..1000)
            .map(|index| serde_json::json!({"timestamp":index,"isOnline":index<999}))
            .collect();
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({"a":points,"invalid":null})).unwrap(),
        )
        .unwrap();
        let output = std::process::Command::new("sh")
            .args(["-c", &latest_metrics_command(path.to_str().unwrap())])
            .output()
            .unwrap();
        let _ = std::fs::remove_file(path);
        assert!(output.status.success());
        let projected =
            decode_compressed_json(std::str::from_utf8(&output.stdout).unwrap()).unwrap();
        assert_eq!(projected["a"].as_array().unwrap().len(), 2);
        assert_eq!(projected["a"][0]["timestamp"], 998);
        assert!(projected.get("invalid").is_none());
        assert_eq!(
            stable_latest_metric(projected["a"].as_array().unwrap()).unwrap()["timestamp"],
            998
        );
    }

    #[tokio::test]
    async fn refresh_shares_snapshot_and_failure_then_allows_reconnect() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = SharedRefresh::new(
            Duration::from_secs(60),
            Duration::from_millis(10),
            Duration::from_secs(1),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..12 {
            let cache = cache.clone();
            let calls = calls.clone();
            tasks.push(tokio::spawn(async move {
                cache
                    .get("a".into(), move || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        Err::<Value, _>("unreachable".into())
                    })
                    .await
            }));
        }
        for task in tasks {
            assert_eq!(task.await.unwrap().unwrap_err(), "unreachable");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(cache
            .get("a".into(), || async { Ok(serde_json::json!({})) })
            .await
            .is_err());
        tokio::time::sleep(Duration::from_millis(15)).await;
        let first = cache
            .get("a".into(), || async {
                Ok(serde_json::json!({"a":[{"timestamp":1}]}))
            })
            .await
            .unwrap();
        let second = cache
            .get("a".into(), || async {
                panic!("fresh cached value should be shared")
            })
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[tokio::test]
    async fn unrelated_refresh_continues_and_cancelled_waiter_does_not_cancel_owner() {
        let cache = SharedRefresh::new(
            Duration::from_secs(60),
            Duration::from_millis(5),
            Duration::from_millis(100),
        );
        let started = Arc::new(tokio::sync::Notify::new());
        let wait_started = started.notified();
        let worker = {
            let cache = cache.clone();
            let started = started.clone();
            tokio::spawn(async move {
                cache
                    .get("slow".into(), move || async move {
                        started.notify_one();
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        Ok(1)
                    })
                    .await
            })
        };
        wait_started.await;
        worker.abort();
        assert_eq!(
            *tokio::time::timeout(
                Duration::from_millis(50),
                cache.get("other".into(), || async { Ok(2) })
            )
            .await
            .unwrap()
            .unwrap(),
            2
        );
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            *cache.get("slow".into(), || async { Ok(3) }).await.unwrap(),
            3
        );
    }

    #[test]
    fn lone_offline_sample_remains_visible() {
        let history =
            vec![serde_json::json!({"isOnline": false, "timestamp": "2026-12-01T00:00:00Z"})];
        assert!(
            stable_latest_metric(&history).is_some(),
            "an offline-only history must not disappear"
        );
    }

    #[test]
    fn agent_embeds_shared_metrics_script() {
        let script = agent_script();
        assert!(!script.contains("__METRICS_SCRIPT__"));
        assert!(script.contains(metrics::METRICS_SCRIPT));
        // The shell script is embedded in a Python r''' literal.
        assert!(!metrics::METRICS_SCRIPT.contains("'''"));
    }

    #[test]
    fn decodes_gzipped_base64_json() {
        let json = r#"{"a":[{"timestamp":"2026-09-13T00:00:00Z"}]}"#;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(json.as_bytes()).unwrap();
        let gz = encoder.finish().unwrap();
        // GNU base64 wraps at 76 columns; the decoder must tolerate newlines.
        let mut b64 = STANDARD.encode(gz);
        b64.insert(10, '\n');
        let value = decode_compressed_json(&b64).unwrap();
        assert_eq!(value["a"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn decodes_plain_base64_fallback() {
        // "e30=" is base64("{}"), the remote's fallback when no cache exists.
        let value = decode_compressed_json("e30=").unwrap();
        assert!(value.as_object().unwrap().is_empty());
    }

    #[test]
    fn rejects_garbage_instead_of_returning_empty() {
        assert!(decode_compressed_json("not base64!!").is_err());
        assert!(decode_compressed_json(&STANDARD.encode("{ broken")).is_err());
    }
}
