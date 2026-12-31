//! What the user typed.
use regex::Regex;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// Text as it is compared: without case, accents and the two ways to type some Persian letters.
pub fn fold(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let plain = s.nfd().filter(|c| !is_combining_mark(*c) && *c != '\u{200c}');
    plain.flat_map(char::to_lowercase).map(letter).collect()
}

fn letter(c: char) -> char {
    match c {
        'ي' | 'ى' => 'ی',
        'ك' => 'ک',
        '٠'..='٩' => char::from_u32(c as u32 - '٠' as u32 + '0' as u32).unwrap(),
        '۰'..='۹' => char::from_u32(c as u32 - '۰' as u32 + '0' as u32).unwrap(),
        c => c,
    }
}

const TYPES: &[(&str, &[&str])] = &[
    ("image", &["png", "jpg", "jpeg", "gif", "heic", "webp", "tiff", "tif", "bmp", "svg", "raw", "dng", "psd", "icns", "ico"]),
    ("video", &["mp4", "mov", "mkv", "avi", "webm", "m4v"]),
    ("audio", &["mp3", "m4a", "wav", "flac", "aac", "ogg", "aiff"]),
    ("document", &["pdf", "doc", "docx", "pages", "odt", "rtf", "rtfd", "txt", "md", "epub", "xls", "xlsx", "numbers", "csv", "ppt", "pptx", "key"]),
    ("archive", &["zip", "gz", "tgz", "bz2", "xz", "zst", "7z", "rar", "dmg", "tar", "pkg"]),
    ("app", &["app"]),
];

/// `ext:pdf`, `in:projects` and `kind:image` filter; `/pattern/` is a regular expression;
/// anything else is text to find.
#[derive(Debug, Default, Clone)]
pub struct Query {
    pub text: String,
    pub words: Vec<String>,
    pub regex: Option<Regex>,
    /// The regular expression is not finished or not valid.
    pub broken: bool,
    exts: Vec<String>,
    folders: Vec<String>,
    kind: Option<String>,
}

impl Query {
    pub fn parse(s: &str) -> Query {
        let mut q = Query::default();
        let mut rest = vec![];
        // A regular expression can contain spaces and colons, so it is taken whole.
        let (filters, pattern) = match s.find('/').filter(|i| s[*i + 1..].trim_end().ends_with('/') && (*i == 0 || s[..*i].ends_with(' '))) {
            Some(i) => (&s[..i], Some(s[i + 1..].trim_end().trim_end_matches('/'))),
            None => (s, None),
        };
        for w in filters.split_whitespace() {
            match w.split_once(':') {
                Some(("ext", v)) if !v.is_empty() => q.exts.extend(v.split(',').map(|e| fold(e.trim_start_matches('.')))),
                Some(("in", v)) if !v.is_empty() => q.folders.push(fold(v)),
                Some(("kind", v)) if !v.is_empty() => q.kind = Some(fold(v)),
                _ => rest.push(w),
            }
        }
        q.text = rest.join(" ");
        q.words = rest.iter().map(|w| fold(w)).filter(|w| !w.is_empty()).collect();
        if let Some(p) = pattern.filter(|p| !p.is_empty()) {
            q.regex = regex::RegexBuilder::new(p).case_insensitive(true).multi_line(true).build().ok();
            q.broken = q.regex.is_none();
        }
        q
    }

    /// Only filters, or nothing at all.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.regex.is_none() && !self.broken
    }

    /// Whether this folder, given as a folded path, passes `in:`.
    pub fn in_folder(&self, folded: &str) -> bool {
        self.folders.iter().all(|f| folded.contains(f.as_str()))
    }

    /// Whether a folded name passes `ext:` and `kind:`.
    pub fn is_kind(&self, name: &str, folder: bool) -> bool {
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
        let kind = |k: &str| match k {
            _ if "folder".starts_with(k) => folder,
            "file" => !folder,
            _ => !folder && TYPES.iter().any(|(name, exts)| name.starts_with(k) && exts.contains(&ext)),
        };
        (self.exts.is_empty() || !folder && self.exts.iter().any(|e| e == ext)) && self.kind.as_deref().is_none_or(kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_accents_and_persian_letters() {
        assert_eq!(fold("Résumé"), "resume");
        assert_eq!(fold("Re\u{301}sume\u{301}"), "resume");
        assert_eq!(fold("كليد"), fold("کلید"));
        assert_eq!(fold("آب"), fold("اب"));
        assert_eq!(fold("۱۴۰۳"), "1403");
    }

    #[test]
    fn reads_filters_and_patterns() {
        let q = Query::parse("ext:pdf,DOCX in:work big plan");
        assert_eq!((q.text.as_str(), q.words.len()), ("big plan", 2));
        assert!(q.is_kind("a.docx", false) && !q.is_kind("a.txt", false) && !q.is_kind("a.pdf", true));
        assert!(q.in_folder("/home/work/x") && !q.in_folder("/home"));
        let q = Query::parse("ext:rs /fn \\w+: x/");
        assert!(q.regex.as_ref().unwrap().is_match("FN a: x") && !q.is_kind("a.py", false));
        assert!(Query::parse("/(/").broken);
        // A path is not a pattern.
        assert_eq!(Query::parse("src/app").words, ["src/app"]);
        assert_eq!(Query::parse("/etc").words, ["/etc"]);
        assert!(Query::parse("kind:im").is_kind("a.png", false));
        assert!(Query::parse("kind:folder").is_kind("a", true));
        assert!(Query::parse("kind:folder").is_empty());
    }
}
