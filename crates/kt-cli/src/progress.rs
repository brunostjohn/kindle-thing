//! Rich dual-mode progress reporter strictly on `stderr` (`stdout` stays pure data):
//! - Human TTY: animated single-line progress bar with stage, item index, %, throughput, and ETA.
//! - Agent / pipe / `--progress ndjson`: throttled structured NDJSON progress events on `stderr`.
//! - Plain text / `NO_COLOR`: timestamped line-by-line progress on `stderr`.

use crate::{
    args::{GlobalArgs, ProgressMode},
    output::{ResolvedFormat, resolve_format, use_color_for_stderr},
};
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use serde_json::Value;
use std::{
    io::{self, IsTerminal as _, Write as _},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const NDJSON_THROTTLE: Duration = Duration::from_millis(120);
const BAR_THROTTLE: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolvedProgress {
    Bar,
    Ndjson,
    Text,
    Off,
}

fn resolve_progress(global: &GlobalArgs) -> ResolvedProgress {
    if global.quiet {
        return ResolvedProgress::Off;
    }
    match global.progress {
        ProgressMode::Off => ResolvedProgress::Off,
        ProgressMode::Ndjson => ResolvedProgress::Ndjson,
        ProgressMode::Text => ResolvedProgress::Text,
        ProgressMode::Bar => {
            if use_color_for_stderr(global) {
                ResolvedProgress::Bar
            } else {
                ResolvedProgress::Text
            }
        }
        ProgressMode::Auto => {
            let fmt = resolve_format(global);
            if matches!(fmt, ResolvedFormat::Json | ResolvedFormat::Ndjson) {
                if io::stderr().is_terminal() && use_color_for_stderr(global) {
                    ResolvedProgress::Bar
                } else {
                    ResolvedProgress::Ndjson
                }
            } else if io::stderr().is_terminal() {
                if use_color_for_stderr(global) {
                    ResolvedProgress::Bar
                } else {
                    ResolvedProgress::Text
                }
            } else {
                ResolvedProgress::Ndjson
            }
        }
    }
}

#[derive(Clone, Default)]
pub struct ProgressMetrics {
    pub current: Option<u64>,
    pub total: Option<u64>,
    pub rate: Option<f64>,
    pub rate_unit: Option<String>,
    pub detail: Option<Value>,
}

struct Inner {
    mode: ResolvedProgress,
    op: String,
    started: Instant,
    item_started: Instant,
    total_items: usize,
    item_index: usize,
    item_name: String,
    last_stage: String,
    last_emit: Instant,
    bar_active: bool,
    last_pct_bucket: i32,
}

/// Thread-safe, cloneable progress reporter writing exclusively to `stderr`.
#[derive(Clone)]
pub struct ProgressReporter {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Serialize)]
struct StartEvent<'a> {
    event: &'static str,
    ts: String,
    op: &'a str,
    total_items: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a Value>,
}

#[derive(Serialize)]
struct ItemStartEvent<'a> {
    event: &'static str,
    ts: String,
    op: &'a str,
    item_index: usize,
    item_total: usize,
    item: &'a str,
    stage: &'a str,
}

#[derive(Serialize)]
struct ProgressEvent<'a> {
    event: &'static str,
    ts: String,
    op: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    item_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    item_total: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    item: Option<&'a str>,
    stage: &'a str,
    message: &'a str,
    pct: f64,
    item_pct: f64,
    overall_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_unit: Option<&'a str>,
    elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    eta_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a Value>,
}

#[derive(Serialize)]
struct ItemDoneEvent<'a> {
    event: &'static str,
    ts: String,
    op: &'a str,
    item_index: usize,
    item_total: usize,
    item: &'a str,
    ok: bool,
    elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a Value>,
}

#[derive(Serialize)]
struct DoneEvent<'a> {
    event: &'static str,
    ts: String,
    op: &'a str,
    ok: bool,
    elapsed_ms: u64,
    completed: usize,
    failed: usize,
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

impl ProgressReporter {
    pub fn new(global: &GlobalArgs, op: impl Into<String>, total_items: usize) -> Self {
        let now = Instant::now();
        Self {
            inner: Arc::new(Mutex::new(Inner {
                mode: resolve_progress(global),
                op: op.into(),
                started: now,
                item_started: now,
                total_items: total_items.max(1),
                item_index: 0,
                item_name: String::new(),
                last_stage: String::new(),
                last_emit: now - Duration::from_secs(10),
                bar_active: false,
                last_pct_bucket: -1,
            })),
        }
    }

    pub fn start(&self, detail: Option<Value>) {
        let Ok(mut st) = self.inner.lock() else {
            return;
        };
        if st.mode == ResolvedProgress::Ndjson {
            let ev = StartEvent {
                event: "start",
                ts: now_iso(),
                op: &st.op,
                total_items: st.total_items,
                detail: detail.as_ref(),
            };
            write_ndjson_stderr(&ev);
        }
        st.last_emit = Instant::now() - Duration::from_secs(10);
    }

    pub fn item_start(&self, index: usize, total: usize, item: &str, stage: &str) {
        let Ok(mut st) = self.inner.lock() else {
            return;
        };
        st.item_index = index;
        st.total_items = total.max(1);
        st.item_name = item.to_owned();
        st.item_started = Instant::now();
        st.last_stage = stage.to_owned();
        st.last_pct_bucket = -1;
        match st.mode {
            ResolvedProgress::Ndjson => {
                let ev = ItemStartEvent {
                    event: "item_start",
                    ts: now_iso(),
                    op: &st.op,
                    item_index: index,
                    item_total: st.total_items,
                    item,
                    stage,
                };
                write_ndjson_stderr(&ev);
            }
            ResolvedProgress::Text => {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr, "[{index}/{}] {stage}: {item}", st.total_items);
            }
            ResolvedProgress::Bar | ResolvedProgress::Off => {}
        }
    }

    pub fn update(&self, stage: &str, message: &str, item_frac: f32, metrics: ProgressMetrics) {
        let Ok(mut st) = self.inner.lock() else {
            return;
        };
        if st.mode == ResolvedProgress::Off {
            return;
        }
        let clamped = f64::from(item_frac.clamp(0.0, 1.0));
        let item_pct = round1(clamped * 100.0);
        let overall_frac = if st.item_index > 0 {
            (((st.item_index - 1) as f64) + clamped) / (st.total_items as f64)
        } else {
            clamped
        };
        let overall_pct = round1(overall_frac.clamp(0.0, 1.0) * 100.0);
        let stage_changed = st.last_stage != stage;
        let now = Instant::now();
        let throttle = match st.mode {
            ResolvedProgress::Bar => BAR_THROTTLE,
            _ => NDJSON_THROTTLE,
        };
        let pct_bucket = (overall_pct / 5.0) as i32;
        if !stage_changed
            && clamped < 0.999
            && now.duration_since(st.last_emit) < throttle
            && pct_bucket == st.last_pct_bucket
        {
            return;
        }
        st.last_stage = stage.to_owned();
        st.last_emit = now;
        st.last_pct_bucket = pct_bucket;

        let elapsed_ms = st.started.elapsed().as_millis() as u64;
        let item_elapsed = st.item_started.elapsed().as_secs_f64();
        let eta_ms = if clamped > 0.02 && clamped < 0.999 && item_elapsed > 0.05 {
            let rem = item_elapsed * (1.0 - clamped) / clamped;
            Some((rem * 1000.0).round() as u64)
        } else {
            None
        };

        match st.mode {
            ResolvedProgress::Ndjson => {
                let ev = ProgressEvent {
                    event: "progress",
                    ts: now_iso(),
                    op: &st.op,
                    item_index: (st.item_index > 0).then_some(st.item_index),
                    item_total: (st.item_index > 0).then_some(st.total_items),
                    item: (!st.item_name.is_empty()).then_some(st.item_name.as_str()),
                    stage,
                    message,
                    pct: overall_pct,
                    item_pct,
                    overall_pct,
                    current: metrics.current,
                    total: metrics.total,
                    rate: metrics.rate.map(round1),
                    rate_unit: metrics.rate_unit.as_deref(),
                    elapsed_ms,
                    eta_ms,
                    detail: metrics.detail.as_ref(),
                };
                write_ndjson_stderr(&ev);
            }
            ResolvedProgress::Bar => {
                render_tty_bar(&st, stage, message, overall_pct, &metrics, eta_ms);
                st.bar_active = true;
            }
            ResolvedProgress::Text => {
                let mut stderr = io::stderr().lock();
                let prefix = if st.item_index > 0 {
                    format!("[{}/{}] ", st.item_index, st.total_items)
                } else {
                    String::new()
                };
                let _ = writeln!(stderr, "{prefix}[{stage}] {overall_pct:5.1}% — {message}");
            }
            ResolvedProgress::Off => {}
        }
    }

    pub fn item_done(
        &self,
        index: usize,
        total: usize,
        item: &str,
        ok: bool,
        detail: Option<Value>,
    ) {
        let Ok(mut st) = self.inner.lock() else {
            return;
        };
        let elapsed_ms = st.item_started.elapsed().as_millis() as u64;
        clear_bar_if_active(&mut st);
        match st.mode {
            ResolvedProgress::Ndjson => {
                let ev = ItemDoneEvent {
                    event: "item_done",
                    ts: now_iso(),
                    op: &st.op,
                    item_index: index,
                    item_total: total.max(1),
                    item,
                    ok,
                    elapsed_ms,
                    detail: detail.as_ref(),
                };
                write_ndjson_stderr(&ev);
            }
            ResolvedProgress::Bar => {
                let mut stderr = io::stderr().lock();
                let icon = if ok {
                    "\x1b[32m✓\x1b[0m"
                } else {
                    "\x1b[31m✗\x1b[0m"
                };
                let _ = writeln!(
                    stderr,
                    "{icon} [{index}/{}] {item} ({:.2}s)",
                    total.max(1),
                    elapsed_ms as f64 / 1000.0
                );
            }
            ResolvedProgress::Text => {
                let mut stderr = io::stderr().lock();
                let tag = if ok { "OK" } else { "FAIL" };
                let _ = writeln!(
                    stderr,
                    "[{tag}] [{index}/{}] {item} ({:.2}s)",
                    total.max(1),
                    elapsed_ms as f64 / 1000.0
                );
            }
            ResolvedProgress::Off => {}
        }
    }

    pub fn finish(&self, ok: bool, completed: usize, failed: usize) {
        let Ok(mut st) = self.inner.lock() else {
            return;
        };
        clear_bar_if_active(&mut st);
        if st.mode == ResolvedProgress::Ndjson {
            let ev = DoneEvent {
                event: "done",
                ts: now_iso(),
                op: &st.op,
                ok,
                elapsed_ms: st.started.elapsed().as_millis() as u64,
                completed,
                failed,
            };
            write_ndjson_stderr(&ev);
        }
    }
}

fn clear_bar_if_active(st: &mut Inner) {
    if st.bar_active {
        let mut stderr = io::stderr().lock();
        let _ = write!(stderr, "\r\x1b[2K");
        let _ = stderr.flush();
        st.bar_active = false;
    }
}

fn render_tty_bar(
    st: &Inner,
    stage: &str,
    message: &str,
    pct: f64,
    metrics: &ProgressMetrics,
    eta_ms: Option<u64>,
) {
    const WIDTH: usize = 22;
    let filled = ((pct / 100.0) * WIDTH as f64).round() as usize;
    let filled = filled.min(WIDTH);
    let bar: String = "█".repeat(filled) + &"░".repeat(WIDTH - filled);
    let item_tag = if st.item_index > 0 {
        format!("[{}/{}] ", st.item_index, st.total_items)
    } else {
        String::new()
    };
    let rate_str = match (metrics.rate, metrics.rate_unit.as_deref()) {
        (Some(r), Some(u)) if r > 0.0 => format!(" · {r:.1} {u}"),
        _ => String::new(),
    };
    let eta_str = eta_ms
        .map(|ms| format!(" · ETA {:.1}s", ms as f64 / 1000.0))
        .unwrap_or_default();
    let short_msg: String = message.chars().take(48).collect();
    let mut stderr = io::stderr().lock();
    let _ = write!(
        stderr,
        "\r\x1b[2K\x1b[36m{item_tag}{stage}\x1b[0m [\x1b[32m{bar}\x1b[0m] {pct:5.1}%{rate_str}{eta_str}  {short_msg}"
    );
    let _ = stderr.flush();
}

fn write_ndjson_stderr<T: Serialize>(value: &T) {
    let mut stderr = io::stderr().lock();
    if serde_json::to_writer(&mut stderr, value).is_ok() {
        let _ = writeln!(stderr);
        let _ = stderr.flush();
    }
}

/// Machine-readable NDJSON progress event catalog embedded in `kt schema`.
pub fn progress_schema() -> Value {
    serde_json::json!({
        "stream": "stderr",
        "format": "ndjson",
        "note": "Progress events are ALWAYS emitted to stderr so stdout remains a single clean JSON/NDJSON data payload.",
        "events": [
            { "event": "start", "fields": ["ts", "op", "total_items", "detail?"] },
            { "event": "item_start", "fields": ["ts", "op", "item_index", "item_total", "item", "stage"] },
            { "event": "progress", "fields": ["ts", "op", "item_index?", "item_total?", "item?", "stage", "message", "pct", "item_pct", "overall_pct", "current?", "total?", "rate?", "rate_unit?", "elapsed_ms", "eta_ms?", "detail?"] },
            { "event": "item_done", "fields": ["ts", "op", "item_index", "item_total", "item", "ok", "elapsed_ms", "detail?"] },
            { "event": "done", "fields": ["ts", "op", "ok", "elapsed_ms", "completed", "failed"] }
        ]
    })
}
