//! Finds files by name and ranks them.
use crate::{index::{Entry, Folder, Index, Kind, join}, query::Query};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use rayon::prelude::*;
use serde::Serialize;
use std::cmp::Reverse;

#[derive(Debug, Default, Clone, Serialize, PartialEq)]
pub struct Hit {
    pub path: String,
    pub folder: bool,
    /// Seconds since 1970.
    pub modified: i64,
    pub size: u64,
    /// For contents: the line that matches best, counted from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// For PDFs: the page that matches best, counted from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl Hit {
    pub fn new(f: &Folder, e: &Entry) -> Hit {
        Hit { path: join(&f.path, &e.name), folder: e.kind == Kind::Folder, modified: e.modified, size: e.size, ..Hit::default() }
    }
}

#[derive(Debug, Default)]
pub struct Found {
    pub hits: Vec<Hit>,
    /// How many there are, including those left out of `hits`.
    pub total: usize,
}

/// Fewer good results than this, and similar names are added at the end.
const FEW: usize = 10;

/// Best first: how well the name fits, then the most recent.
pub fn search(index: &Index, q: &Query, limit: usize) -> Found {
    if q.broken {
        return Found::default();
    }
    let mut hits = collect(index, q, |f, e| rank(q, f, e));
    if hits.len() < FEW && !q.words.is_empty() && q.regex.is_none() && !q.words.iter().any(|w| w.contains('/')) {
        let text = q.words.join(" ");
        let letters = text.chars().filter(|c| !c.is_whitespace()).count() as u32;
        let pattern = Pattern::parse(&text, CaseMatching::Ignore, Normalization::Smart);
        thread_local!(static MATCHER: std::cell::RefCell<(Matcher, Vec<char>)> = (Matcher::new(Config::DEFAULT), vec![]).into());
        let similar = collect(index, q, |f, e| {
            if letters < 3 || rank(q, f, e).is_some() {
                return None;
            }
            let score = MATCHER.with_borrow_mut(|(m, buf)| pattern.score(Utf32Str::new(e.folded(), buf), m))?;
            // Below this, the letters are spread too far apart to mean anything.
            (score >= 18 * letters).then_some(0)
        });
        hits.extend(similar);
    }
    let total = hits.len();
    let key = |(rank, f, e): &(u32, &Folder, &Entry)| (Reverse((*rank, e.modified)), e.name.len(), f.path.len());
    if hits.len() > limit {
        hits.select_nth_unstable_by_key(limit, key);
        hits.truncate(limit);
    }
    hits.sort_by(|a, b| key(a).cmp(&key(b)).then_with(|| (&a.1.path, &a.2.name).cmp(&(&b.1.path, &b.2.name))));
    Found { hits: hits.into_iter().map(|(_, f, e)| Hit::new(f, e)).collect(), total }
}

fn collect<'a>(index: &'a Index, q: &Query, rank: impl Fn(&Folder, &Entry) -> Option<u32> + Sync) -> Vec<(u32, &'a Folder, &'a Entry)> {
    let of = |f: &'a Folder| {
        let entries = if q.in_folder(&f.folded) { &f.entries[..] } else { &[] };
        let fits = entries.iter().filter(|e| q.is_kind(e.folded(), e.kind == Kind::Folder));
        fits.filter_map(|e| Some((rank(f, e)?, f, e))).collect::<Vec<_>>()
    };
    index.folders().flat_map_iter(of).collect()
}

/// How well a name fits. Higher is better.
fn rank(q: &Query, f: &Folder, e: &Entry) -> Option<u32> {
    if let Some(r) = &q.regex {
        // Words next to a pattern have to be in the name too.
        return (r.is_match(&e.name) && q.words.iter().all(|w| e.folded().contains(w.as_str()))).then_some(1);
    }
    let name = e.folded();
    if q.words.is_empty() {
        // Without words, the window lists recent files. Folders change with every file in them.
        return (!name.starts_with('.') && (e.kind != Kind::Folder || !q.is_kind("", false))).then_some(1);
    }
    if q.words.iter().any(|w| w.contains('/')) {
        let path = join(&f.folded, name);
        let fits = q.words.iter().all(|w| path.contains(w.as_str()));
        let last = q.words.last().unwrap();
        return fits.then(|| if path.ends_with(last.as_str()) { 3 } else if path.rfind(last.as_str()).is_some_and(|i| i + last.len() > f.folded.len()) { 2 } else { 1 });
    }
    let whole = if q.words.len() == 1 { &q.words[0] } else { &q.words.join(" ") };
    if let Some(at) = name.find(whole.as_str()) {
        let rest = &name[at + whole.len()..];
        return Some(match at {
            0 if rest.is_empty() => 8,
            0 if rest.strip_prefix('.').is_some_and(|ending| !ending.contains('.')) => 7,
            0 => 6,
            _ if starts_word(e, at) => 5,
            _ => 4,
        });
    }
    let missing = q.words.iter().filter(|w| !name.contains(w.as_str())).count();
    match missing {
        0 if q.words.iter().all(|w| name.match_indices(w.as_str()).any(|(at, _)| starts_word(e, at))) => Some(3),
        0 => Some(2),
        // The other words may name the folder, as in "invoices march".
        n if n < q.words.len() && q.words.iter().all(|w| name.contains(w.as_str()) || f.folded.contains(w.as_str())) => Some(1),
        _ => None,
    }
}

fn starts_word(e: &Entry, at: usize) -> bool {
    let name = e.folded();
    let Some(before) = name[..at].chars().next_back() else { return true };
    // "fileName": the folded name has no capitals, and only ASCII is sure to have the same length.
    let capital = e.name.is_ascii() && e.name.as_bytes()[at].is_ascii_uppercase() && !e.name.as_bytes()[at - 1].is_ascii_uppercase();
    !before.is_alphanumeric() || capital
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::rules;
    use std::{fs::{self, File}, time::{Duration, SystemTime}};

    /// Files from oldest to newest.
    fn find(files: &[&str], query: &str) -> Vec<String> {
        let t = tempfile::tempdir().unwrap();
        for (n, f) in files.iter().enumerate() {
            let p = t.path().join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            File::create(p).unwrap().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(n as u64 * 100)).unwrap();
        }
        let root = t.path().canonicalize().unwrap();
        let found = search(&Index::build(&rules(&root)), &Query::parse(query), 100);
        found.hits.iter().map(|h| h.path[root.to_str().unwrap().len() + 1..].to_string()).collect()
    }

    #[test]
    fn better_names_come_first() {
        let files = ["report.pdf", "report-2024.pdf", "my report.pdf", "salesReport.pdf", "unreported.txt", "other.txt"];
        assert_eq!(find(&files, "report"), ["report.pdf", "report-2024.pdf", "salesReport.pdf", "my report.pdf", "unreported.txt"]);
    }

    #[test]
    fn newer_files_come_first_among_equals() {
        assert_eq!(find(&["a/note.txt", "b/note.txt", "c/note.txt"], "note"), ["c/note.txt", "b/note.txt", "a/note.txt"]);
        assert_eq!(find(&["x/one", "x/two", "x/.hidden"], ""), ["x/two", "x/one"]);
    }

    #[test]
    fn words_match_in_any_order_and_in_folders() {
        let files = ["tax_form_2024.pdf", "2024/tax.pdf", "2023/tax.pdf", "2024/other.pdf"];
        assert_eq!(find(&files, "2024 tax"), ["tax_form_2024.pdf", "2024/tax.pdf"]);
        assert_eq!(find(&files, "2024/tax"), ["2024/tax.pdf"]);
        assert_eq!(find(&files, "in:2023 ext:pdf"), ["2023/tax.pdf"]);
    }

    #[test]
    fn similar_names_are_a_last_resort() {
        assert_eq!(find(&["quarterly_report.pdf", "zebra.txt"], "qrtreport"), ["quarterly_report.pdf"]);
        assert!(find(&["quarterly_report.pdf"], "xyz").is_empty());
    }

    #[test]
    fn finds_accents_persian_and_patterns() {
        assert_eq!(find(&["Re\u{301}sume\u{301}.pdf"], "resume"), ["Re\u{301}sume\u{301}.pdf"]);
        assert_eq!(find(&["كتاب.txt"], "کتاب"), ["كتاب.txt"]);
        assert_eq!(find(&["img_12.png", "img_x.png"], "/img_\\d+/"), ["img_12.png"]);
        assert_eq!(find(&["Aİé.txt", "éa.txt"], "a").len(), 2);
        // The letter after the match can take more than one byte.
        assert_eq!(find(&["کتابخانه.pdf", "کتاب.pdf"], "کتاب"), ["کتاب.pdf", "کتابخانه.pdf"]);
        assert_eq!(find(&["report–2026.pdf", "report.pdf"], "report"), ["report.pdf", "report–2026.pdf"]);
    }
}
