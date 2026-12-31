//! Follows a growing file line by line. Session files reach hundreds of megabytes, so reading
//! starts near the end and every pass has a byte budget.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

/// Part of an existing file read when following starts.
pub const INITIAL: u64 = 6 * 1024 * 1024;
/// Longer lines are skipped. They hold images or whole files, not descriptions.
const MAX_LINE: usize = 4 * 1024 * 1024;
const CHUNK: usize = 256 * 1024;

pub struct Tail {
    path: PathBuf,
    offset: u64,
    started: bool,
    line: Vec<u8>,
    /// Discard bytes until the next line break.
    skipping: bool,
}

impl Tail {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            offset: 0,
            started: false,
            line: Vec::new(),
            skipping: false,
        }
    }

    /// Passes each new complete line to `take` and lowers `budget` by the bytes read. Returns
    /// whether the end of the file was reached. A missing file counts as reached.
    pub fn read(&mut self, budget: &mut usize, mut take: impl FnMut(&[u8])) -> bool {
        let Ok(length) = std::fs::metadata(&self.path).map(|data| data.len()) else {
            return true;
        };
        if !self.started || length < self.offset {
            // A shorter file was rewritten.
            self.started = true;
            self.offset = length.saturating_sub(INITIAL);
            self.skipping = self.offset > 0;
            self.line = Vec::new();
        }
        if length == self.offset {
            return true;
        }
        let Ok(mut file) = File::open(&self.path) else {
            return true;
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return true;
        }
        let mut chunk = vec![0; CHUNK];
        while *budget > 0 {
            let wanted = CHUNK.min(*budget);
            let count = match file.read(&mut chunk[..wanted]) {
                Ok(0) | Err(_) => return true,
                Ok(count) => count,
            };
            self.offset += count as u64;
            *budget -= count;
            self.split(&chunk[..count], &mut take);
        }
        self.offset >= length
    }

    fn split(&mut self, mut bytes: &[u8], take: &mut impl FnMut(&[u8])) {
        while let Some(end) = bytes.iter().position(|byte| *byte == b'\n') {
            if self.skipping {
                self.skipping = false;
            } else if self.line.is_empty() {
                take(&bytes[..end]);
            } else {
                self.line.extend_from_slice(&bytes[..end]);
                take(&self.line);
            }
            self.line.clear();
            bytes = &bytes[end + 1..];
        }
        if self.skipping {
            return;
        }
        if self.line.len() + bytes.len() > MAX_LINE {
            self.skipping = true;
            self.line = Vec::new();
        } else {
            self.line.extend_from_slice(bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    use crate::testing::Folder;
    use std::io::Write;

    fn lines(tail: &mut Tail, budget: usize) -> (Vec<String>, bool) {
        let mut found = Vec::new();
        let mut budget = budget;
        let end = tail.read(&mut budget, |line| {
            found.push(String::from_utf8_lossy(line).chars().take(20).collect())
        });
        (found, end)
    }

    fn append(path: &Path, text: &str) {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn only_complete_new_lines_are_passed_on() {
        let folder = Folder::new("tail-new");
        let path = folder.write("a.jsonl", "one\ntwo\nthr");
        let mut tail = Tail::new(path.clone());
        assert_eq!(
            lines(&mut tail, 1000),
            (vec!["one".into(), "two".into()], true)
        );
        assert_eq!(lines(&mut tail, 1000), (vec![], true));
        append(&path, "ee\nfour\n");
        assert_eq!(
            lines(&mut tail, 1000),
            (vec!["three".into(), "four".into()], true)
        );
        // A rewritten file starts over.
        std::fs::write(&path, "new\n").unwrap();
        assert_eq!(lines(&mut tail, 1000), (vec!["new".into()], true));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(lines(&mut tail, 1000), (vec![], true));
    }

    #[test]
    fn the_budget_spreads_a_long_file_over_several_passes() {
        let folder = Folder::new("tail-budget");
        let path = folder.write("a.jsonl", "aaaa\nbbbb\ncccc\n");
        let mut tail = Tail::new(path);
        assert_eq!(lines(&mut tail, 7), (vec!["aaaa".into()], false));
        assert_eq!(
            lines(&mut tail, 100),
            (vec!["bbbb".into(), "cccc".into()], true)
        );
    }

    #[test]
    fn large_files_start_near_the_end_and_huge_lines_are_skipped() {
        let folder = Folder::new("tail-large");
        let path = folder.write("a.jsonl", "early\n");
        append(&path, &format!("{}\n", "x".repeat(INITIAL as usize)));
        append(&path, "late\n");
        let mut tail = Tail::new(path.clone());
        assert_eq!(lines(&mut tail, usize::MAX), (vec!["late".into()], true));
        append(&path, &format!("{}\nnext\n", "y".repeat(MAX_LINE + CHUNK)));
        assert_eq!(lines(&mut tail, usize::MAX), (vec!["next".into()], true));
        assert!(tail.line.capacity() <= MAX_LINE);
    }
}
