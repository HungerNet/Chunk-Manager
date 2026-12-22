//! Groups log lines into entries, so that a message stays together with its stack trace.

use chrono::{NaiveDate, NaiveTime};
use regex::{Regex, bytes::Regex as BytesRegex};
use std::sync::LazyLock;

/// Text kept of one entry. The rest of a longer one is counted, but not looked at.
pub const MAX_ENTRY: usize = 64 * 1024;
/// An entry that never ends would otherwise stop everything after it from being read.
const MAX_PENDING: u64 = 1024 * 1024;

static ANSI: LazyLock<BytesRegex> =
    LazyLock::new(|| BytesRegex::new(r"\x1b\[[0-9;?]*[A-Za-z]").expect("the pattern is valid"));
/// Covers vanilla and Fabric `[12:34:56]`, Paper `[12:34:56 ERROR]`, Forge
/// `[22Dec2026 12:34:56.123]`, and `2012-12-22 12:34:56 [SEVERE]` of very old servers.
static START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\[?(?:(\d{1,2}[A-Za-z]{3}\d{4})[ .]|(\d{4}-\d{2}-\d{2})[ T])?(\d{2}:\d{2}:\d{2})\b",
    )
    .expect("the pattern is valid")
});
static LEVEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\[/ ](FATAL|ERROR|SEVERE|WARN|WARNING|INFO|DEBUG|TRACE)\]")
        .expect("the pattern is valid")
});

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Level {
    Error,
    Warning,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub date: Option<NaiveDate>,
    pub time: Option<NaiveTime>,
    pub level: Level,
    pub text: String,
}

impl Entry {
    fn parse(text: String) -> Self {
        let first = text.lines().next().unwrap_or_default();
        let start = START.captures(first);
        let part = |index: usize| Some(start.as_ref()?.get(index)?.as_str());

        Self {
            date: part(1)
                .and_then(|date| NaiveDate::parse_from_str(date, "%d%b%Y").ok())
                .or_else(|| NaiveDate::parse_from_str(part(2)?, "%Y-%m-%d").ok()),
            time: part(3).and_then(|time| NaiveTime::parse_from_str(time, "%H:%M:%S").ok()),
            level: match LEVEL.captures(first).map(|level| level[1].to_string()) {
                Some(level) if matches!(level.as_str(), "FATAL" | "ERROR" | "SEVERE") => {
                    Level::Error
                }
                Some(level) if level.starts_with("WARN") => Level::Warning,
                _ => Level::Other,
            },
            text,
        }
    }

    /// The first line without its time, thread, and level.
    pub fn message(&self) -> &str {
        let first = self.text.lines().next().unwrap_or_default();
        let after_level = LEVEL
            .find(first)
            .map_or(first, |level| &first[level.end()..]);

        after_level.trim_start_matches(':').trim()
    }
}

#[derive(Default)]
pub struct Splitter {
    text: String,
    pending: u64,
}

impl Splitter {
    /// Adds a line including its line break, and returns the entry that ended before it.
    pub fn push(&mut self, line: &[u8]) -> Option<Entry> {
        let clean = ANSI.replace_all(line, &b""[..]);
        let clean = String::from_utf8_lossy(&clean);
        let clean = clean.trim_end_matches(['\n', '\r']);

        let is_new = START.is_match(clean) || self.pending >= MAX_PENDING;
        let finished = if is_new { self.finish() } else { None };

        self.pending += line.len() as u64;
        if self.text.len() + clean.len() < MAX_ENTRY {
            if !self.text.is_empty() {
                self.text.push('\n');
            }
            self.text.push_str(clean);
        }

        finished
    }

    /// Bytes of the entry that is still open.
    pub fn pending(&self) -> u64 {
        self.pending
    }

    pub fn finish(&mut self) -> Option<Entry> {
        self.pending = 0;
        let text = std::mem::take(&mut self.text);

        (!text.is_empty()).then(|| Entry::parse(text))
    }
}

#[cfg(test)]
pub fn split(text: &str) -> Vec<Entry> {
    let mut splitter = Splitter::default();
    let mut entries: Vec<_> = text
        .split_inclusive('\n')
        .filter_map(|line| splitter.push(line.as_bytes()))
        .collect();
    entries.extend(splitter.finish());
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_the_layouts_of_different_servers() {
        for (line, level, message) in [
            (
                "[12:34:56] [Server thread/ERROR]: Broken",
                Level::Error,
                "Broken",
            ),
            (
                "[12:34:56] [Worker-1/WARN] (Minecraft) Broken",
                Level::Warning,
                "(Minecraft) Broken",
            ),
            ("[12:34:56 ERROR]: Broken", Level::Error, "Broken"),
            (
                "[22Dec2026 12:34:56.123] [Server thread/ERROR] [net.minecraft/]: Broken",
                Level::Error,
                "[net.minecraft/]: Broken",
            ),
            (
                "2012-12-22 12:34:56 [SEVERE] Broken",
                Level::Error,
                "Broken",
            ),
            (
                "\u{1b}[31m[12:34:56 WARN]: Broken\u{1b}[m",
                Level::Warning,
                "Broken",
            ),
        ] {
            let entry = split(line).remove(0);
            assert_eq!(entry.time, NaiveTime::from_hms_opt(12, 34, 56), "{line}");
            assert_eq!(entry.level, level, "{line}");
            assert_eq!(entry.message(), message, "{line}");
        }
        assert_eq!(
            split("[22Dec2026 12:34:56.123] [a/INFO] [b/]: c")[0].date,
            NaiveDate::from_ymd_opt(2026, 12, 22)
        );
    }

    #[test]
    fn keeps_stack_traces_with_their_message() {
        let entries = split(
            "[12:00:00] [a/ERROR]: One\r\njava.lang.Error: x\r\n\tat a.b(C.java:1)\r\n\
            [12:00:01] [a/INFO]: Two\n",
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0].text,
            "[12:00:00] [a/ERROR]: One\njava.lang.Error: x\n\tat a.b(C.java:1)"
        );
    }

    #[test]
    fn counts_open_bytes_and_limits_endless_entries() {
        let mut splitter = Splitter::default();
        splitter.push(b"[12:00:00] [a/ERROR]: One\n");
        splitter.push(b"\tat x\xff\n");
        assert_eq!(splitter.pending(), 33);

        let line = [b'x'; 1000];
        let ended = (0..2000).filter_map(|_| splitter.push(&line)).count();
        assert_eq!(ended, 1);
        assert!(splitter.finish().unwrap().text.len() <= MAX_ENTRY);
    }
}
