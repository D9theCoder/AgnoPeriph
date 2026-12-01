//! Opt-in latency log for performance baselines.
//!
//! A release build runs on the Windows GUI subsystem with no console, so timings go to a
//! file. Each line is `ts_ms=<unix ms> op=<name> ms=<duration> key=value ...`. A disabled
//! log (the default) formats and writes nothing. See `docs/measurements.md`.

use std::fmt::{self, Write as _};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agnoperiph_transport::{PacketDirection, PacketOutcome, PacketTraceEntry};

use crate::backend_lock;

/// A log larger than this is moved aside when it is next opened.
const ROTATE_BYTES: u64 = 1024 * 1024;

#[derive(Debug)]
enum Output {
    File(Mutex<File>),
    Memory(Mutex<Vec<String>>),
}

/// Shared handle to the timing log. Clones write to the same place.
#[derive(Debug, Clone, Default)]
pub struct TimingLog {
    output: Option<Arc<Output>>,
}

impl TimingLog {
    /// Appends to `path`, first renaming an oversized file to `*.old.log`.
    pub fn file(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::metadata(path).is_ok_and(|meta| meta.len() > ROTATE_BYTES) {
            fs::rename(path, path.with_extension("old.log"))?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            output: Some(Arc::new(Output::File(Mutex::new(file)))),
        })
    }

    /// Keeps lines in memory, for tests.
    pub fn in_memory() -> Self {
        Self {
            output: Some(Arc::new(Output::Memory(Mutex::default()))),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.output.is_some()
    }

    /// Lines recorded by an [`Self::in_memory`] log; empty for any other.
    pub fn lines(&self) -> Vec<String> {
        match self.output.as_deref() {
            Some(Output::Memory(lines)) => backend_lock(lines).clone(),
            _ => Vec::new(),
        }
    }

    /// Starts timing `op`. The line is written when the returned span is dropped.
    pub fn span<'a>(&self, op: &'static str) -> Span<'a> {
        self.span_since(op, Instant::now())
    }

    /// Like [`Self::span`], for an operation that began at `started`.
    pub fn span_since<'a>(&self, op: &'static str, started: Instant) -> Span<'a> {
        Span {
            log: self.clone(),
            op,
            started,
            fields: String::new(),
            frames: None,
        }
    }

    fn write(&self, body: &str) {
        let Some(output) = self.output.as_deref() else {
            return;
        };
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let line = format!("ts_ms={timestamp} {body}");
        match output {
            // A measurement aid must never disturb the app, so a failed write is dropped.
            Output::File(file) => {
                let _ = backend_lock(file).write_all(format!("{line}\n").as_bytes());
            }
            Output::Memory(lines) => backend_lock(lines).push(line),
        }
    }
}

/// HID frame totals used to count the round trips inside a [`Span`].
#[derive(Debug, Default)]
pub struct FrameCounts {
    sent: AtomicU64,
    received: AtomicU64,
    suppressed: AtomicU64,
}

impl FrameCounts {
    pub fn observe(&self, entry: &PacketTraceEntry) {
        let counter = match (entry.direction, entry.outcome) {
            (PacketDirection::HostToDevice, PacketOutcome::Transmitted) => &self.sent,
            (PacketDirection::DeviceToHost, PacketOutcome::Received) => &self.received,
            (_, PacketOutcome::DryRunSuppressed) => &self.suppressed,
            _ => return,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn totals(&self) -> [u64; 3] {
        [&self.sent, &self.received, &self.suppressed]
            .map(|counter| counter.load(Ordering::Relaxed))
    }
}

/// Formats a duration as milliseconds with one decimal.
#[derive(Debug, Clone, Copy)]
pub struct Millis(pub Duration);

impl fmt::Display for Millis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.1}", self.0.as_secs_f64() * 1000.0)
    }
}

/// One timed operation.
#[derive(Debug)]
pub struct Span<'a> {
    log: TimingLog,
    op: &'static str,
    started: Instant,
    fields: String,
    frames: Option<(&'a FrameCounts, [u64; 3])>,
}

impl<'a> Span<'a> {
    /// Also reports the frames counted while the span is open: `tx` (reports transmitted,
    /// the round trip count), `rx` (reports received) and `suppressed` (dry run).
    pub fn with_frames(mut self, counts: &'a FrameCounts) -> Self {
        self.frames = Some((counts, counts.totals()));
        self
    }

    pub fn field(&mut self, key: &str, value: &dyn fmt::Display) {
        if self.log.is_enabled() {
            let _ = write!(self.fields, " {key}={value}");
        }
    }

    /// Like [`Self::field`], quoted so that spaces stay inside one value.
    pub fn text(&mut self, key: &str, value: &str) {
        if self.log.is_enabled() {
            let _ = write!(self.fields, " {key}={value:?}");
        }
    }

    /// Discards the span without writing a line.
    pub fn cancel(mut self) {
        self.log = TimingLog::default();
    }
}

impl Drop for Span<'_> {
    fn drop(&mut self) {
        if !self.log.is_enabled() {
            return;
        }
        let mut body = format!("op={} ms={}", self.op, Millis(self.started.elapsed()));
        if let Some((counts, before)) = self.frames {
            let now = counts.totals();
            let _ = write!(
                body,
                " tx={} rx={} suppressed={}",
                now[0] - before[0],
                now[1] - before[1],
                now[2] - before[2]
            );
        }
        body.push_str(&self.fields);
        self.log.write(&body);
    }
}

#[cfg(test)]
mod tests {
    use agnoperiph_transport::ReportKind;

    use super::*;

    fn frame(direction: PacketDirection, outcome: PacketOutcome) -> PacketTraceEntry {
        PacketTraceEntry::new(0, "test", ReportKind::Output, direction, outcome, vec![0])
    }

    #[test]
    fn span_reports_fields_and_only_its_own_frames() {
        let log = TimingLog::in_memory();
        let counts = FrameCounts::default();
        let sent = frame(PacketDirection::HostToDevice, PacketOutcome::Transmitted);
        counts.observe(&sent);

        let mut span = log.span("apply").with_frames(&counts);
        counts.observe(&sent);
        counts.observe(&sent);
        counts.observe(&frame(
            PacketDirection::DeviceToHost,
            PacketOutcome::Received,
        ));
        counts.observe(&frame(
            PacketDirection::HostToDevice,
            PacketOutcome::ValidationFailed,
        ));
        span.text("device", "ATK RS7");
        span.field("changes", &3);
        drop(span);
        log.span("cancelled").cancel();

        let lines = log.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("ts_ms="), "{}", lines[0]);
        assert!(lines[0].contains(" op=apply ms="), "{}", lines[0]);
        assert!(
            lines[0].ends_with(" tx=2 rx=1 suppressed=0 device=\"ATK RS7\" changes=3"),
            "{}",
            lines[0]
        );
    }

    #[test]
    fn file_log_appends_and_moves_an_oversized_file_aside() {
        let dir = std::env::temp_dir().join(format!("agnoperiph-timing-{}", std::process::id()));
        let path = dir.join("timing.log");
        drop(TimingLog::file(&path).unwrap().span("first"));
        drop(TimingLog::file(&path).unwrap().span("second"));
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(written.lines().count(), 2, "{written}");

        let oversized = vec![b'x'; usize::try_from(ROTATE_BYTES).unwrap() + 1];
        fs::write(&path, oversized).unwrap();
        drop(TimingLog::file(&path).unwrap().span("third"));
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1);
        assert!(dir.join("timing.old.log").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
