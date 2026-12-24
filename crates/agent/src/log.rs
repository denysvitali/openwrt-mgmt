//! The system log, when someone asks for it, and what it said right before a revert.
//! OpenWrt only has it in memory, and so do we.

use crate::fsops;
use crate::report::run;
use openwrt_mgmt_proto::Message;
use openwrt_mgmt_proto::v1::SystemLog;
use std::fs;
use std::path::Path;

const FILE: &str = "reverted.log";
const MAX_LINES: usize = 500;
const MAX_LINES_BEFORE_REVERT: usize = 200;
const MAX_LINE: usize = 400;
/// Of each part. The server takes 256 KiB for both.
const MAX_SIZE: usize = 96 * 1024;

/// Keeps what led to a revert, up to the line with `reverting`, where the agent has said so.
/// Call this only once the old config is back, as the program may hang for a moment.
pub fn keep(run_dir: &Path, revision: u64, reverting: &str) {
    let lines = parse(&read("2000"));
    // The end is about going back, unless the log is too short for that.
    let end = lines.iter().rposition(|l| l.contains(reverting));
    let end = end.map_or(lines.len(), |at| at + 1);
    let kept = SystemLog {
        before_revert: last(&lines[..end], MAX_LINES_BEFORE_REVERT),
        reverted_revision: revision,
        ..Default::default()
    };
    let result = fs::create_dir_all(run_dir)
        .and_then(|()| fsops::write(&run_dir.join(FILE), &kept.encode_to_vec()));
    if let Err(e) = result {
        eprintln!("cannot keep the log: {e}");
    }
}

pub fn collect(run_dir: &Path) -> SystemLog {
    let kept = fs::read(run_dir.join(FILE)).unwrap_or_default();
    SystemLog {
        lines: last(&parse(&read(&MAX_LINES.to_string())), MAX_LINES),
        ..SystemLog::decode(&*kept).unwrap_or_default()
    }
}

fn read(lines: &str) -> String {
    run("logread", &["-l", lines])
}

fn parse(log: &str) -> Vec<String> {
    log.lines()
        .map(|l| l.chars().take(MAX_LINE).collect())
        .collect()
}

/// The last lines, as far as they fit.
fn last(lines: &[String], max: usize) -> Vec<String> {
    let mut size = 0;
    let fits = |line: &&String| {
        // With what the message adds to each.
        size += line.len() + 4;
        size <= MAX_SIZE
    };
    let count = lines.iter().rev().take(max).take_while(fits).count();
    lines[lines.len() - count..].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_end() {
        let lines = parse("a\nb\nc\n");
        assert_eq!(last(&lines, 2), ["b", "c"]);
        let long = "x".repeat(1000);
        let lines = parse(&[long.as_str(); 400].join("\n"));
        let kept = last(&lines, 500);
        assert_eq!(kept[0].len(), MAX_LINE);
        let size = |lines: &[String]| {
            let log = SystemLog {
                lines: lines.into(),
                ..Default::default()
            };
            log.encoded_len()
        };
        assert!(size(&kept) <= MAX_SIZE && size(&kept) > MAX_SIZE - 1000);
    }
}
