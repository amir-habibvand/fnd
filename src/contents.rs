//! Finds text inside files. It reads them on every search, so no copy of them is kept anywhere.
use crate::{index::{Entry, Folder, Index, Kind, SF_DATALESS}, query::Query, search::Hit};
use rayon::prelude::*;
use regex::bytes::{Regex, RegexBuilder};
use std::{cmp::Reverse, fs::File, io::Read, os::macos::fs::MetadataExt};

/// Endings of files that hold no readable text. Others are checked by looking inside.
const BINARY: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "heic", "webp", "tiff", "bmp", "ico", "icns", "psd", "mp4", "mov", "mkv", "avi", "webm", "m4v",
    "mp3", "m4a", "wav", "flac", "aac", "ogg", "zip", "gz", "tgz", "bz2", "xz", "zst", "7z", "rar", "dmg", "pkg", "iso", "jar",
    "class", "o", "a", "so", "dylib", "rlib", "rmeta", "wasm", "exe", "dll", "pyc", "woff", "woff2", "ttf", "otf", "eot", "pdf",
    "docx", "xlsx", "pptx", "sqlite", "db",
];
/// Files read before the results so far are shown.
const BATCH: usize = 1500;
/// Enough results for one search.
pub const MOST: usize = 500;
const LINE: usize = 240;

/// Whether files with this ending, in small letters, hold no readable text.
pub fn binary(ext: &str) -> bool {
    BINARY.contains(&ext)
}

/// Whether the content would have to be downloaded first.
pub fn in_cloud(info: &std::fs::Metadata) -> bool {
    info.st_flags() & SF_DATALESS != 0
}

/// Finds the words of a query in a file. All of them must be there, in any order.
pub struct Matcher {
    words: Vec<Regex>,
    /// The words next to each other, which counts for more.
    phrase: Option<Regex>,
}

impl Matcher {
    pub fn new(q: &Query) -> Option<Matcher> {
        if q.broken || q.is_empty() {
            return None;
        }
        let build = |p: &str| RegexBuilder::new(p).case_insensitive(true).multi_line(true).build().ok();
        let typed: Vec<&str> = q.text.split_whitespace().collect();
        let mut words = typed.iter().map(|w| build(&spellings(w))).collect::<Option<Vec<_>>>()?;
        if let Some(r) = &q.regex {
            words.insert(0, build(r.as_str())?);
        }
        let phrase = if q.regex.is_none() && typed.len() > 1 { build(&typed.iter().map(|w| spellings(w)).collect::<Vec<_>>().join(r"\s+")) } else { None };
        Some(Matcher { words, phrase })
    }

    /// The best match, if all words are there.
    pub fn best(&self, text: &[u8]) -> Option<Best> {
        let first = self.words.iter().map(|w| w.find(text).map(|m| m.start())).collect::<Option<Vec<_>>>()?;
        let (at, together) = match self.phrase.as_ref().and_then(|p| p.find(text)) {
            Some(m) => (m.start(), true),
            None => (first[0], self.words.len() == 1),
        };
        // Pages of a document end with a form feed.
        let start = text[..at].iter().rposition(|b| b"\n\x0c".contains(b)).map_or(0, |i| i + 1);
        let end = text[at..].iter().position(|b| b"\n\x0c".contains(b)).map_or(text.len(), |i| at + i);
        // In a very long line, start shortly before the match.
        let from = if at - start > LINE / 2 { at - 40 } else { start };
        let line = String::from_utf8_lossy(&text[from..end.min(from + LINE * 4)]);
        let line = line.trim_start_matches('\u{fffd}').split_whitespace().collect::<Vec<_>>().join(" ").chars().take(LINE).collect();
        Some(Best { at, together, text: line })
    }

    /// Everything to highlight, as byte ranges.
    pub fn ranges(&self, text: &str) -> Vec<std::ops::Range<usize>> {
        self.words.iter().flat_map(|w| w.find_iter(text.as_bytes()).map(|m| m.range())).filter(|r| !r.is_empty()).take(2000).collect()
    }
}

pub struct Best {
    /// Where it starts, in bytes.
    pub at: usize,
    /// All words are next to each other there.
    pub together: bool,
    /// The line around it.
    pub text: String,
}

/// A pattern for one word that also finds the other ways to write its letters.
fn spellings(word: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let mut out = String::new();
    for c in word.nfc() {
        let parts: String = c.nfd().collect();
        match c {
            'ی' | 'ي' | 'ى' => out.push_str("[یيى]"),
            'ک' | 'ك' => out.push_str("[کك]"),
            _ if parts.chars().count() > 1 => out.push_str(&format!("(?:{}|{})", regex::escape(&c.to_string()), regex::escape(&parts))),
            _ => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out
}

/// The files to read, the most recent first.
pub fn candidates(index: &Index, q: &Query, max: u64) -> Vec<Hit> {
    let readable = |e: &Entry| {
        let name = e.folded();
        e.kind == Kind::File && e.size > 0 && e.size <= max && !name.rsplit_once('.').is_some_and(|(_, x)| binary(x)) && q.is_kind(name, false)
    };
    let of = |f| {
        let f: &Folder = f;
        let entries = if q.in_folder(&f.folded) { &f.entries[..] } else { &[] };
        entries.iter().filter(|e| readable(e)).map(|e| Hit::new(f, e)).collect::<Vec<_>>()
    };
    let mut all: Vec<Hit> = index.folders().flat_map_iter(of).collect();
    all.par_sort_unstable_by(|a, b| (Reverse(a.modified), &a.path).cmp(&(Reverse(b.modified), &b.path)));
    all
}

/// Reads the files and reports all results so far, best first, each time there are more.
/// Returns whether it looked at every file.
pub fn search(files: Vec<Hit>, m: &Matcher, stopped: impl Fn() -> bool + Sync, mut report: impl FnMut(&[Hit])) -> bool {
    let (mut together, mut apart): (Vec<Hit>, Vec<Hit>) = Default::default();
    for batch in files.chunks(BATCH) {
        let found: Vec<(Hit, bool)> = batch.par_iter().filter_map(|h| if stopped() { None } else { look(h, m) }).collect();
        if stopped() {
            return false;
        }
        if !found.is_empty() {
            for (h, phrase) in found {
                if phrase { together.push(h) } else { apart.push(h) }
            }
            let all: Vec<Hit> = together.iter().chain(&apart).take(MOST).cloned().collect();
            report(&all);
        }
        if together.len() >= MOST {
            return false;
        }
    }
    together.len() + apart.len() <= MOST
}

fn look(h: &Hit, m: &Matcher) -> Option<(Hit, bool)> {
    let bytes = read(&h.path, h.size + 1024 * 1024)?;
    let best = m.best(&bytes)?;
    let line = bytes[..best.at].iter().filter(|b| **b == b'\n').count() + 1;
    Some((Hit { line: Some(line), text: Some(best.text), ..h.clone() }, best.together))
}

/// The start of a text file as UTF-8. `None` if it holds something else or would have to be downloaded.
pub fn read(path: &str, max: u64) -> Option<Vec<u8>> {
    // Opening a pipe would wait forever, and the file may have changed since it was listed.
    let info = std::fs::metadata(path).ok()?;
    if !info.is_file() || in_cloud(&info) {
        return None;
    }
    let mut f = File::open(path).ok()?;
    let mut bytes = vec![0; 8192.min(max as usize)];
    let n = f.read(&mut bytes).ok()?;
    bytes.truncate(n);
    let wide = bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]);
    if !wide && bytes.contains(&0) {
        return None;
    }
    f.take(max.saturating_sub(n as u64)).read_to_end(&mut bytes).ok()?;
    if wide {
        let little = bytes[0] == 0xff;
        let units: Vec<u16> = bytes[2..].as_chunks().0.iter().map(|c| if little { u16::from_le_bytes(*c) } else { u16::from_be_bytes(*c) }).collect();
        return Some(String::from_utf16_lossy(&units).into_bytes());
    }
    Some(bytes)
}

/// Text for the preview, starting some lines before `line`, and the number of its first line.
pub fn excerpt(path: &str, line: usize, max: u64) -> Option<(String, usize)> {
    let bytes = read(path, max)?;
    let text = String::from_utf8_lossy(&bytes);
    let first = line.saturating_sub(60).max(1);
    let mut out = String::new();
    for l in text.lines().skip(first - 1).take(400) {
        out.extend(l.chars().take(1000));
        out.push('\n');
        if out.len() > 60_000 {
            break;
        }
    }
    Some((out, first))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::rules;
    use std::fs;

    fn find(files: &[(&str, &[u8])], query: &str) -> Vec<(String, usize, String)> {
        let t = tempfile::tempdir().unwrap();
        for (n, (name, data)) in files.iter().enumerate() {
            fs::write(t.path().join(name), data).unwrap();
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 - n as u64);
            File::options().write(true).open(t.path().join(name)).unwrap().set_modified(time).unwrap();
        }
        let q = Query::parse(query);
        let files = candidates(&Index::build(&rules(t.path())), &q, 5 << 20);
        let mut out = vec![];
        if let Some(m) = Matcher::new(&q) {
            search(files, &m, || false, |h| out = h.to_vec());
        }
        out.into_iter().map(|h| (h.path.rsplit('/').next().unwrap().into(), h.line.unwrap(), h.text.unwrap())).collect()
    }

    #[test]
    fn finds_all_words_and_prefers_them_together() {
        let files: &[(&str, &[u8])] = &[("apart", b"plan\nx\nbig"), ("one", b"only big"), ("both", b"a\n  the BIG\tplan here\n")];
        let found = find(files, "big plan");
        assert_eq!(found, [("both".into(), 2, "the BIG plan here".into()), ("apart".into(), 3, "big".into())]);
    }

    #[test]
    fn skips_binaries_and_reads_utf16() {
        let wide: Vec<u8> = [0xff, 0xfe].into_iter().chain("hello wörld".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        let found = find(&[("bin", b"hello\0"), ("a.png", b"hello"), ("wide", &wide), ("bad", b"\xff hello")], "hello");
        assert_eq!(found.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["wide", "bad"]);
    }

    #[test]
    fn finds_other_spellings_and_patterns() {
        assert_eq!(find(&[("a", "كليد".as_bytes()), ("b", "cafe\u{301}".as_bytes())], "کلید").len(), 1);
        assert_eq!(find(&[("b", "cafe\u{301}".as_bytes())], "café").len(), 1);
        assert_eq!(find(&[("a", b"x\nfn go()\n")], "/^fn \\w+/")[0].1, 2);
        assert!(find(&[("a", b"a.c")], "abc").is_empty());
        assert!(find(&[("a", b"abc")], "a.c").is_empty());
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let long = [vec![b'x'; 5000], b" needle ".to_vec(), vec![b'y'; 5000]].concat();
        let found = find(&[("min.js", &long)], "needle");
        assert!(found[0].2.contains("needle") && found[0].2.chars().count() <= LINE);
    }

    #[test]
    fn excerpts_start_near_the_line() {
        let t = tempfile::NamedTempFile::new().unwrap();
        fs::write(t.path(), (1..=500).map(|n| format!("{n}\n")).collect::<String>()).unwrap();
        let (text, first) = excerpt(t.path().to_str().unwrap(), 300, 1 << 20).unwrap();
        assert_eq!((first, text.lines().next()), (240, Some("240")));
    }
}
