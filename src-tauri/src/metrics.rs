use crate::{config::ServerConfig, ssh};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tauri::AppHandle;

/// Shell script that prints `key=value` metric lines. Shared by the app
/// (`collect`) and the monitor agent, which embeds it verbatim.
pub(crate) const METRICS_SCRIPT: &str = r#"
export LC_ALL=C
export LANG=C
export LANGUAGE=C
export LC_NUMERIC=C
# CPU utilisation is the busy share of /proc/stat jiffies between two samples,
# the same formula as top, htop and psutil. guest/guest_nice are already
# included in user/nice, so only user..steal are summed; iowait counts as idle.
# cpu_stat exposes the raw counters so the monitor agent can average over its
# whole poll interval instead of this 1 s window.
read_cpu_stat() {
  awk '/^cpu / { total = 0; for (i = 2; i <= 9 && i <= NF; i++) total += $i; printf "%.0f %.0f\n", total, $5 + $6; exit }' /proc/stat 2>/dev/null
}
CPU=
CPU_STAT=
if [ -r /proc/stat ]; then
  CPU_STAT_START=$(read_cpu_stat)
  sleep 1
  CPU_STAT=$(read_cpu_stat)
  CPU=$(printf '%s %s\n' "$CPU_STAT_START" "$CPU_STAT" | awk 'NF == 4 && $3 > $1 {
    total = $3 - $1;
    idle = $4 - $2;
    if (idle < 0) idle = 0;
    if (idle > total) idle = total;
    printf "%.1f", (total - idle) / total * 100;
  }')
fi
# RAM used = MemTotal - MemAvailable, as reported by free(1) from procps 4 and
# psutil. The "used" column of older free versions means different things, so
# free is only a fallback when /proc/meminfo is missing.
RAM_TOTAL=0
RAM_USED=0
if [ -r /proc/meminfo ]; then
read RAM_TOTAL RAM_USED <<EOF
$(awk '
  /^MemTotal:/ { total = $2 }
  /^MemFree:/ { free = $2 }
  /^Buffers:/ { buffers = $2 }
  /^Cached:/ { cached = $2 }
  /^SReclaimable:/ { reclaimable = $2 }
  /^MemAvailable:/ { available = $2; has_available = 1 }
  END {
    if (!has_available) available = free + buffers + cached + reclaimable;
    used = total - available;
    if (used < 0) used = 0;
    printf "%.0f %.0f\n", total / 1024, used / 1024;
  }
' /proc/meminfo)
EOF
elif command -v free >/dev/null 2>&1; then
read RAM_TOTAL RAM_USED <<EOF
$(free -m | awk '/Mem:/ {print $2 + 0, $3 + 0; found = 1} END {if (!found) print "0 0"}')
EOF
fi
# Disk use % matches df's Use% (used / (used + available), reserved blocks
# excluded) but with one decimal instead of df's rounded-up integer.
DISK_TOTAL=--
DISK_USED=--
DISK_PERCENT=0
if command -v df >/dev/null 2>&1; then
read DISK_TOTAL DISK_USED DISK_PERCENT <<EOF
$(df -P -k / 2>/dev/null | awk '
  function human(kb,   value, idx) {
    value = kb;
    idx = 1;
    while (value >= 1024 && idx < 5) { value /= 1024; idx++ }
    if (idx > 1 && value < 10) return sprintf("%.1f%s", value, substr("KMGTP", idx, 1));
    return sprintf("%.0f%s", value, substr("KMGTP", idx, 1));
  }
  NR == 2 && $2 > 0 {
    capacity = $3 + $4;
    percent = capacity > 0 ? $3 / capacity * 100 : 0;
    printf "%s %s %.1f\n", human($2), human($3), percent;
    found = 1;
  }
  END { if (!found) print "-- -- 0" }
')
EOF
fi
LOAD_AVERAGE="0 0 0"
if [ -r /proc/loadavg ]; then
  LOAD_AVERAGE=$(awk '{print $1, $2, $3}' /proc/loadavg)
fi
CPU_CORES=$(getconf _NPROCESSORS_ONLN 2>/dev/null || nproc 2>/dev/null || awk '/^processor[[:space:]]*:/ {count++} END {print count + 0}' /proc/cpuinfo 2>/dev/null)
CPU_CORES=$(printf '%s\n' "$CPU_CORES" | awk 'NR==1 && $1 ~ /^[0-9]+$/ && $1 > 0 {print $1}')
if [ -z "$CPU_CORES" ]; then CPU_CORES=1; fi
UPTIME_SEC=0
if [ -r /proc/uptime ]; then
  UPTIME_SEC=$(awk '{printf "%.0f", $1}' /proc/uptime)
fi
RX_BYTES=0
TX_BYTES=0
if [ -r /proc/net/dev ]; then
read RX_BYTES TX_BYTES <<EOF
$(awk 'NR>2 {
  iface = $1;
  gsub(":", "", iface);
  if (iface == "lo") next;
  fallback_rx += $2;
  fallback_tx += $10;
  if (iface ~ /^(eth|ens|enp|eno|em|p[0-9]|en[0-9]|wl|wlan|wwan|venet|bond|team|tun|tap|wg)/) {
    rx += $2;
    tx += $10;
    matched += 1;
  }
} END {
  if (matched > 0) {
    printf "%.0f %.0f\n", rx, tx;
  } else {
    printf "%.0f %.0f\n", fallback_rx, fallback_tx;
  }
}' /proc/net/dev)
EOF
fi
printf 'cpu_percent=%s\n' "$CPU"
printf 'cpu_cores=%s\n' "$CPU_CORES"
printf 'cpu_stat=%s\n' "$CPU_STAT"
printf 'ram_total_mb=%s\n' "$RAM_TOTAL"
printf 'ram_used_mb=%s\n' "$RAM_USED"
printf 'disk_total=%s\n' "$DISK_TOTAL"
printf 'disk_used=%s\n' "$DISK_USED"
printf 'disk_percent=%s\n' "$DISK_PERCENT"
printf 'load_average=%s\n' "$LOAD_AVERAGE"
printf 'uptime_sec=%s\n' "$UPTIME_SEC"
printf 'rx_bytes=%s\n' "$RX_BYTES"
printf 'tx_bytes=%s\n' "$TX_BYTES"
printf 'total_rx_bytes=%s\n' "$RX_BYTES"
printf 'total_tx_bytes=%s\n' "$TX_BYTES"
GOOGLE_204_MS=
if command -v curl >/dev/null 2>&1; then
  GOOGLE_204_MS=$(curl -o /dev/null -s -w '%{time_total}' --max-time 8 https://www.google.com/generate_204 2>/dev/null | awk '{ if ($1 ~ /^[0-9]+([.][0-9]+)?$/) printf "%.1f", $1 * 1000 }')
elif command -v wget >/dev/null 2>&1; then
  GOOGLE_204_MS=$({ start=$(date +%s%3N 2>/dev/null || date +%s000); wget -q -T 8 -O /dev/null https://www.google.com/generate_204 >/dev/null 2>&1 && end=$(date +%s%3N 2>/dev/null || date +%s000) && awk -v start="$start" -v end="$end" 'BEGIN { printf "%.1f", end - start }'; } || true)
fi
printf 'google_204_ms=%s\n' "$GOOGLE_204_MS"
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerMetrics {
    pub server_id: String,
    pub timestamp: DateTime<Utc>,
    /// CPU utilisation % over a 1 s /proc/stat sample; load1 / cores * 100 on
    /// hosts without /proc/stat.
    pub cpu_percent: f64,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    pub ram_percent: f64,
    pub disk_used: String,
    pub disk_total: String,
    pub disk_percent: f64,
    pub load_average: [f64; 3],
    pub uptime_sec: u64,
    pub uptime: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub total_rx_bytes: u64,
    pub total_tx_bytes: u64,
    pub total_traffic_bytes: u64,
    pub ping_ms: Option<f64>,
    pub is_online: bool,
}

static COLLECTION_CACHE: std::sync::OnceLock<
    std::sync::Arc<crate::monitor::SharedRefresh<ServerMetrics>>,
> = std::sync::OnceLock::new();
fn collection_cache() -> &'static std::sync::Arc<crate::monitor::SharedRefresh<ServerMetrics>> {
    COLLECTION_CACHE.get_or_init(|| {
        crate::monitor::SharedRefresh::new(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(3),
            std::time::Duration::from_secs(20),
        )
    })
}
fn collection_key(server: &ServerConfig) -> String {
    serde_json::to_string(server).unwrap_or_else(|_| server.id.clone())
}
pub async fn recent_sample(server: &ServerConfig) -> Option<std::sync::Arc<ServerMetrics>> {
    collection_cache().peek(&collection_key(server)).await
}

pub async fn collect(app: &AppHandle, server: &ServerConfig) -> Result<ServerMetrics> {
    let app = app.clone();
    let server = server.clone();
    collection_cache()
        .get(collection_key(&server), move || async move {
            collect_uncached(&app, &server)
                .await
                .map_err(|e| e.to_string())
        })
        .await
        .map(|value| (*value).clone())
        .map_err(anyhow::Error::msg)
}

async fn collect_uncached(app: &AppHandle, server: &ServerConfig) -> Result<ServerMetrics> {
    let (output, ping_ms) = tokio::join!(
        ssh::execute(app, server, METRICS_SCRIPT),
        ssh::ping_ms(app, server)
    );
    let mut metrics = parse_metrics(&server.id, &output?)?;
    if metrics.ping_ms.is_none() {
        metrics.ping_ms = ping_ms;
    }
    metrics.is_online = true;
    Ok(metrics)
}

fn parse_metrics(server_id: &str, output: &str) -> Result<ServerMetrics> {
    let mut values = HashMap::new();

    for line in output.lines() {
        if let Some((key, value)) = line.split_once('=') {
            values.insert(key.trim().to_string(), value.trim().to_string());
        }
    }

    let load_average = values
        .get("load_average")
        .and_then(|value| parse_load_average(value).ok())
        .unwrap_or([0.0, 0.0, 0.0]);
    let cpu_cores = values
        .get("cpu_cores")
        .and_then(|value| parse_u64_value(value).ok())
        .unwrap_or(1)
        .max(1);
    let cpu_percent = parse_f64(&values, "cpu_percent")
        .ok()
        .filter(|value| *value >= 0.0)
        .unwrap_or_else(|| (load_average[0] / cpu_cores as f64) * 100.0);
    let ram_total_mb = parse_u64_or_default(&values, "ram_total_mb", 0);
    let ram_used_mb = parse_u64_or_default(&values, "ram_used_mb", 0);
    let disk_percent = parse_f64_or_default(&values, "disk_percent", 0.0);
    let uptime_sec = parse_u64_or_default(&values, "uptime_sec", 0);
    let rx_bytes = parse_u64_or_default(&values, "rx_bytes", 0);
    let tx_bytes = parse_u64_or_default(&values, "tx_bytes", 0);
    let total_rx_bytes = values
        .get("total_rx_bytes")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(rx_bytes);
    let total_tx_bytes = values
        .get("total_tx_bytes")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(tx_bytes);
    let ram_percent = if ram_total_mb == 0 {
        0.0
    } else {
        (ram_used_mb as f64 / ram_total_mb as f64) * 100.0
    };

    Ok(ServerMetrics {
        server_id: server_id.to_string(),
        timestamp: Utc::now(),
        cpu_percent: round_one(cpu_percent),
        ram_used_mb,
        ram_total_mb,
        ram_percent: round_one(ram_percent.clamp(0.0, 100.0)),
        disk_used: values
            .get("disk_used")
            .cloned()
            .unwrap_or_else(|| "--".to_string()),
        disk_total: values
            .get("disk_total")
            .cloned()
            .unwrap_or_else(|| "--".to_string()),
        disk_percent: round_one(disk_percent.clamp(0.0, 100.0)),
        load_average,
        uptime_sec,
        uptime: format_uptime(uptime_sec),
        rx_bytes,
        tx_bytes,
        total_rx_bytes,
        total_tx_bytes,
        total_traffic_bytes: total_rx_bytes.saturating_add(total_tx_bytes),
        ping_ms: values
            .get("google_204_ms")
            .and_then(|value| parse_decimal(value).ok())
            .filter(|value| *value >= 0.0)
            .map(round_one),
        is_online: true,
    })
}

fn parse_f64(values: &HashMap<String, String>, key: &str) -> Result<f64> {
    let raw = values
        .get(key)
        .with_context(|| format!("missing {key} metric"))?;

    parse_decimal(raw).with_context(|| format!("invalid {key} metric"))
}

fn parse_u64(values: &HashMap<String, String>, key: &str) -> Result<u64> {
    let raw = values
        .get(key)
        .with_context(|| format!("missing {key} metric"))?;

    parse_u64_value(raw).with_context(|| format!("invalid {key} metric"))
}

fn parse_f64_or_default(values: &HashMap<String, String>, key: &str, default: f64) -> f64 {
    parse_f64(values, key).unwrap_or(default)
}

fn parse_u64_or_default(values: &HashMap<String, String>, key: &str, default: u64) -> u64 {
    parse_u64(values, key).unwrap_or(default)
}

fn parse_u64_value(raw: &str) -> Result<u64> {
    raw.trim().parse::<u64>().map_err(Into::into)
}

fn parse_load_average(raw: &str) -> Result<[f64; 3]> {
    let values = raw
        .split_whitespace()
        .map(parse_decimal)
        .collect::<Result<Vec<_>>>()
        .context("invalid load average")?;

    Ok([
        *values.first().unwrap_or(&0.0),
        *values.get(1).unwrap_or(&0.0),
        *values.get(2).unwrap_or(&0.0),
    ])
}

fn parse_decimal(raw: &str) -> Result<f64> {
    let normalized = raw.trim().replace(',', ".");
    let value = normalized.parse::<f64>()?;

    if value.is_finite() {
        Ok(value)
    } else {
        anyhow::bail!("non-finite value")
    }
}

fn round_one(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn format_uptime(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;

    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_OUTPUT: &str = r#"
cpu_percent=12.3
cpu_cores=4
ram_total_mb=2048
ram_used_mb=1024
disk_total=50G
disk_used=20G
disk_percent=40
load_average=0.12 0.34 0.56
uptime_sec=3661
rx_bytes=100
tx_bytes=200
total_rx_bytes=1000
total_tx_bytes=2000
"#;

    #[test]
    fn parses_metrics_output() {
        let metrics = parse_metrics("server-1", SAMPLE_OUTPUT).expect("metrics should parse");

        assert_eq!(metrics.server_id, "server-1");
        assert_eq!(metrics.cpu_percent, 12.3);
        assert_eq!(metrics.ram_percent, 50.0);
        assert_eq!(metrics.disk_percent, 40.0);
        assert_eq!(metrics.load_average, [0.12, 0.34, 0.56]);
        assert_eq!(metrics.total_traffic_bytes, 3000);
        assert_eq!(metrics.uptime, "1h 1m");
    }

    #[test]
    fn accepts_decimal_comma_metrics() {
        let output = SAMPLE_OUTPUT
            .replace("cpu_percent=12.3", "cpu_percent=12,3")
            .replace("disk_percent=40", "disk_percent=40,5")
            .replace("load_average=0.12 0.34 0.56", "load_average=0,12 0,34 0,56");

        let metrics = parse_metrics("server-1", &output).expect("metrics should parse");

        assert_eq!(metrics.cpu_percent, 12.3);
        assert_eq!(metrics.disk_percent, 40.5);
        assert_eq!(metrics.load_average, [0.12, 0.34, 0.56]);
    }

    #[test]
    fn falls_back_to_load_when_cpu_metric_is_non_finite() {
        let output = SAMPLE_OUTPUT.replace("cpu_percent=12.3", "cpu_percent=NaN");

        let metrics = parse_metrics("server-1", &output).expect("metrics should parse");

        assert_eq!(metrics.cpu_percent, 3.0);
    }

    #[test]
    fn falls_back_to_load_when_cpu_metric_is_blank() {
        let output = SAMPLE_OUTPUT
            .replace("cpu_percent=12.3", "cpu_percent=")
            .replace("cpu_cores=4", "cpu_cores=2")
            .replace("load_average=0.12 0.34 0.56", "load_average=1.50 0.34 0.56");

        let metrics = parse_metrics("server-1", &output).expect("metrics should parse");

        assert_eq!(metrics.cpu_percent, 75.0);
    }

    #[test]
    fn falls_back_to_load_when_cpu_metric_is_negative() {
        let output = SAMPLE_OUTPUT
            .replace("cpu_percent=12.3", "cpu_percent=-1")
            .replace("cpu_cores=4", "cpu_cores=2")
            .replace("load_average=0.12 0.34 0.56", "load_average=0.50 0.34 0.56");

        let metrics = parse_metrics("server-1", &output).expect("metrics should parse");

        assert_eq!(metrics.cpu_percent, 25.0);
    }
}
