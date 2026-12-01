//! Redacted network-refusal output used by the shell's guarded clients.

use meeting_core::egress::{export_json_lines, EgressLog, LogEvent};
use std::io::{self, Write};
use std::sync::Mutex;

pub(crate) struct StderrEgressLog<W: Write> {
    writer: Mutex<W>,
}

impl<W: Write> StderrEgressLog<W> {
    pub(crate) fn with_writer(writer: W) -> Self {
        Self {
            writer: Mutex::new(writer),
        }
    }
}

impl StderrEgressLog<io::Stderr> {
    pub(crate) fn stderr() -> Self {
        Self::with_writer(io::stderr())
    }
}

impl<W: Write> EgressLog for StderrEgressLog<W> {
    fn record(&self, event: LogEvent) {
        // Only the redacted export is written. An event that cannot be exported, or
        // a line that cannot be written, is dropped: standard error is the only
        // sink, and the refusal that the caller gets does not change.
        if let Ok(line) = export_json_lines(&[event], false) {
            let mut writer = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = writer.write_all(line.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn net01_line_has_no_host() {
        let event = LogEvent::new("privacy.egress.blocked").with_code("NET-01");
        let expected = export_json_lines(std::slice::from_ref(&event), false).unwrap();
        let mut output = Vec::new();
        StderrEgressLog::with_writer(&mut output).record(event);
        let line = String::from_utf8(output).unwrap();

        assert_eq!(line, expected);
        let parsed: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(parsed["name"], "privacy.egress.blocked");
        assert_eq!(parsed["code"], "NET-01");
        assert!(!line.contains("https://"));
        assert!(!line.contains("allowed.example.com"));
    }
}
