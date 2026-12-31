//! Finds text in PDFs and images. Reading them is slow, so it happens only when the user asks,
//! and the text is kept in a file until they ask to forget it.
use crate::{config, contents::Matcher, index::{Index, Kind}, query::Query, search::Hit};
use anyhow::{Context, Result, anyhow};
use objc2::{AnyThread, ClassType, rc::{Retained, autoreleasepool}};
use objc2_app_kit::NSImage;
use objc2_foundation::*;
use objc2_pdf_kit::{PDFDisplayBox, PDFDocument, PDFPage};
use objc2_vision::*;
use rayon::prelude::*;
use rusqlite::{Connection, params};
use std::{
    cmp::Reverse,
    collections::HashMap,
    path::Path,
    sync::{Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}},
    time::Duration,
};

const IMAGES: &[&str] = &["png", "jpg", "jpeg", "heic", "webp", "tiff", "tif", "bmp", "gif"];
/// Smaller images are icons.
const ICON: u64 = 8 * 1024;
const LARGEST: u64 = 200 << 20;
/// Between the pages of a document in the stored text.
const PAGE: char = '\x0c';
/// Scanned pages that are read in one document.
const SCANS: usize = 300;
/// Files that are read at the same time. More would make the Mac slow for other work.
const THREADS: usize = 4;

struct Doc {
    modified: i64,
    size: u64,
    text: String,
}

/// The text that was read, in memory and in a file.
pub struct Library {
    db: Connection,
    docs: HashMap<String, Doc>,
    last: i64,
}

fn connect() -> Result<Connection> {
    let path = config::data_dir()?.join("documents.db");
    let db = Connection::open(&path).with_context(|| format!("cannot open {}", path.display()))?;
    db.busy_timeout(Duration::from_secs(10))?;
    // Overwrites what is deleted, so that forgotten text is gone from the file.
    db.pragma_update(None, "secure_delete", true)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS docs (
            id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE,
            modified INTEGER NOT NULL, size INTEGER NOT NULL, text TEXT NOT NULL)",
    )?;
    Ok(db)
}

pub fn pdf(path: &str) -> bool {
    path.len() > 4 && path.is_char_boundary(path.len() - 4) && path[path.len() - 4..].eq_ignore_ascii_case(".pdf")
}

/// The PDFs and images that pass the filters of a query, the most recent first.
pub fn candidates(index: &Index, q: &Query) -> Vec<Hit> {
    let mut all: Vec<Hit> = index
        .folders()
        .filter(|f| q.in_folder(&f.folded))
        .flat_map_iter(|f| {
            let fits = f.entries.iter().filter(|e| {
                let ext = e.folded().rsplit_once('.').map_or("", |(_, x)| x);
                let kind = ext == "pdf" && e.size > 0 || IMAGES.contains(&ext) && e.size >= ICON;
                kind && e.kind == Kind::File && e.size <= LARGEST && q.is_kind(e.folded(), false)
            });
            fits.map(|e| Hit::new(f, e)).collect::<Vec<_>>()
        })
        .collect();
    all.sort_unstable_by(|a, b| (Reverse(a.modified), &a.path).cmp(&(Reverse(b.modified), &b.path)));
    all
}

/// The text of a file. One that has changed since it was read counts as not read.
fn doc<'a>(docs: &'a HashMap<String, Doc>, h: &Hit) -> Option<&'a Doc> {
    docs.get(&h.path).filter(|d| d.modified == h.modified && d.size == h.size)
}

impl Library {
    pub fn open() -> Result<Library> {
        let mut l = Library { db: connect()?, docs: HashMap::new(), last: 0 };
        l.update()?;
        Ok(l)
    }

    /// Loads what was read since the last time, by this process or another.
    pub fn update(&mut self) -> Result<()> {
        if !self.db.query_row("SELECT EXISTS (SELECT 1 FROM docs)", [], |r| r.get(0))? {
            self.docs.clear();
        }
        let mut s = self.db.prepare_cached("SELECT id, path, modified, size, text FROM docs WHERE id > ?1 ORDER BY id")?;
        let mut rows = s.query([self.last])?;
        while let Some(r) = rows.next()? {
            self.last = r.get(0)?;
            self.docs.insert(r.get(1)?, Doc { modified: r.get(2)?, size: r.get::<_, i64>(3)? as u64, text: r.get(4)? });
        }
        Ok(())
    }

    pub fn unread(&self, files: &[Hit]) -> Vec<Hit> {
        files.iter().filter(|h| doc(&self.docs, h).is_none()).cloned().collect()
    }

    /// Searches what was read. Files with the words together come first, then the most recent.
    pub fn search(&self, files: &[Hit], m: &Matcher) -> Vec<Hit> {
        // The database cannot be shared between threads.
        let docs = &self.docs;
        let mut found: Vec<(bool, Hit)> = files
            .par_iter()
            .filter_map(|h| {
                let text = &doc(docs, h)?.text;
                let best = m.best(text.as_bytes())?;
                let page = pdf(&h.path).then(|| text.as_bytes()[..best.at].iter().filter(|b| **b == PAGE as u8).count() + 1);
                Some((!best.together, Hit { page, text: Some(best.text), ..h.clone() }))
            })
            .collect();
        found.sort_by_key(|f| f.0);
        found.into_iter().map(|f| f.1).collect()
    }

    /// Drops the text of files that are gone. `searched` says whether a folder is one that is
    /// searched now; the others may be on a disk that is not connected.
    pub fn prune(&mut self, searched: impl Fn(&Path) -> bool) -> Result<()> {
        let gone = |p: &str| {
            let p = Path::new(p);
            matches!(p.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) && p.parent().is_some_and(&searched)
        };
        let old: Vec<String> = self.docs.keys().filter(|p| gone(p)).cloned().collect();
        for p in old {
            self.db.execute("DELETE FROM docs WHERE path = ?1", [&p])?;
            self.docs.remove(&p);
        }
        Ok(())
    }
}

/// How many files were read, and the size of their text in bytes.
pub fn stored() -> Result<(usize, u64)> {
    let row = |r: &rusqlite::Row| Ok((r.get::<_, i64>(0)? as usize, r.get::<_, i64>(1)? as u64));
    Ok(connect()?.query_row("SELECT count(*), coalesce(sum(length(CAST(text AS BLOB))), 0) FROM docs", [], row)?)
}

/// Deletes all text that was read.
pub fn forget() -> Result<()> {
    connect()?.execute_batch("DELETE FROM docs; VACUUM;")?;
    Ok(())
}

/// Reads files and stores their text. Calls `progress` after each with the number done so far.
/// Returns how many could not be read; they are remembered too, so that they are not tried each time.
pub fn read(files: &[Hit], stop: &AtomicBool, progress: impl Fn(usize) + Sync) -> Result<usize> {
    let db = Mutex::new(connect()?);
    let (done, failed) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(THREADS)
        // Lets everything else on the Mac go first.
        .start_handler(|_| {
            unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) };
        })
        .build()?;
    pool.install(|| {
        files.par_iter().with_max_len(1).try_for_each(|h| {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let text = extract(&h.path, stop).unwrap_or_else(|_| {
                failed.fetch_add(1, Ordering::Relaxed);
                String::new()
            });
            // A document that was stopped halfway is not finished.
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            db.lock().unwrap().execute(
                "INSERT OR REPLACE INTO docs (path, modified, size, text) VALUES (?1, ?2, ?3, ?4)",
                params![h.path, h.modified, h.size as i64, text],
            )?;
            progress(done.fetch_add(1, Ordering::Relaxed) + 1);
            anyhow::Ok(())
        })
    })?;
    Ok(failed.into_inner())
}

fn url(path: &str) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(path))
}

fn extract(path: &str, stop: &AtomicBool) -> Result<String> {
    if !pdf(path) {
        return autoreleasepool(|_| {
            let handler = unsafe { VNImageRequestHandler::initWithURL_options(VNImageRequestHandler::alloc(), &url(path), &NSDictionary::new()) };
            recognize(&handler)
        });
    }
    let doc = open_pdf(path)?;
    let mut out = String::new();
    let mut scans = 0;
    for n in 0..unsafe { doc.pageCount() } {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if n > 0 {
            out.push(PAGE);
        }
        autoreleasepool(|_| {
            let Some(page) = (unsafe { doc.pageAtIndex(n) }) else { return };
            let text = unsafe { page.string() }.map(|s| s.to_string().replace(PAGE, " ")).unwrap_or_default();
            // A page with hardly any text is a scan or a picture.
            if text.trim().chars().count() < 16 && scans < SCANS {
                scans += 1;
                if let Some(seen) = scan(&page).filter(|s| s.len() > text.len()) {
                    return out.push_str(&seen);
                }
            }
            out.push_str(&text);
        });
    }
    Ok(out)
}

fn open_pdf(path: &str) -> Result<Retained<PDFDocument>> {
    let doc = unsafe { PDFDocument::initWithURL(PDFDocument::alloc(), &url(path)) }.context("this is not a PDF")?;
    if unsafe { doc.isLocked() } {
        return Err(anyhow!("this PDF needs a password"));
    }
    Ok(doc)
}

fn scan(page: &PDFPage) -> Option<String> {
    // About 200 dots per inch for a letter or A4 page.
    let image = unsafe { page.thumbnailOfSize_forBox(NSSize::new(1700.0, 2200.0), PDFDisplayBox::CropBox) };
    let data = image.TIFFRepresentation()?;
    let handler = VNImageRequestHandler::initWithData_options(VNImageRequestHandler::alloc(), &data, &NSDictionary::new());
    recognize(&handler).ok()
}

/// Text recognition with Apple's Vision framework. It runs on this Mac only.
fn recognize(handler: &VNImageRequestHandler) -> Result<String> {
    let request = VNRecognizeTextRequest::new();
    request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    request.setAutomaticallyDetectsLanguage(true);
    let base: &VNRequest = request.as_super().as_super();
    handler.performRequests_error(&NSArray::from_slice(&[base])).map_err(|e| anyhow!("text recognition failed: {e}"))?;
    let mut lines = vec![];
    for o in request.results().iter().flat_map(|r| r.iter()) {
        if let Some(t) = o.topCandidates(1).firstObject() {
            lines.push(t.string().to_string());
        }
    }
    Ok(lines.join("\n"))
}

/// A picture of one page, counted from 1.
pub fn picture(path: &str, page: usize, size: NSSize) -> Option<Retained<NSImage>> {
    autoreleasepool(|_| {
        let doc = open_pdf(path).ok()?;
        let page = unsafe { doc.pageAtIndex(page.checked_sub(1)?) }?;
        let lazy = unsafe { page.thumbnailOfSize_forBox(size, PDFDisplayBox::CropBox) };
        // The picture is drawn only when it is needed, which has to be before the document is closed.
        NSImage::initWithData(NSImage::alloc(), &*lazy.TIFFRepresentation()?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::rules;
    use std::fs;

    /// A PDF with one line of text on each page.
    fn write_pdf(path: &Path, pages: &[&str]) {
        let kids: Vec<String> = (0..pages.len()).map(|n| format!("{} 0 R", 4 + n * 2)).collect();
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        for (n, text) in pages.iter().enumerate() {
            objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>", 5 + n * 2));
            let draw = format!("BT /F1 28 Tf 60 600 Td ({text}) Tj ET");
            objects.push(format!("<< /Length {} >>\nstream\n{draw}\nendstream", draw.len()));
        }
        let (mut out, mut at) = (String::from("%PDF-1.4\n"), vec![]);
        for (n, o) in objects.iter().enumerate() {
            at.push(out.len());
            out += &format!("{} 0 obj\n{o}\nendobj\n", n + 1);
        }
        let xref = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", at.len() + 1);
        at.iter().for_each(|a| out += &format!("{a:010} 00000 n \n"));
        out += &format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF", at.len() + 1);
        fs::write(path, out).unwrap();
    }

    #[test]
    fn reads_pages_and_images() {
        let t = tempfile::tempdir().unwrap();
        let pdf = t.path().join("a.pdf");
        write_pdf(&pdf, &["The first page of the lease", "Notice period of three months"]);
        let go = AtomicBool::new(false);
        let text = extract(pdf.to_str().unwrap(), &go).unwrap();
        let pages: Vec<_> = text.split(PAGE).map(str::trim).collect();
        assert_eq!(pages, ["The first page of the lease", "Notice period of three months"]);

        // The same page as a picture has to be recognized.
        let image = picture(pdf.to_str().unwrap(), 2, NSSize::new(1200.0, 1600.0)).unwrap();
        let scan = t.path().join("scan.tiff");
        fs::write(&scan, image.TIFFRepresentation().unwrap().to_vec()).unwrap();
        assert!(extract(scan.to_str().unwrap(), &go).unwrap().contains("three months"));

        fs::write(t.path().join("bad.pdf"), "no").unwrap();
        assert!(extract(t.path().join("bad.pdf").to_str().unwrap(), &go).is_err());
    }

    #[test]
    fn finds_only_what_was_read_and_is_unchanged() {
        let t = tempfile::tempdir().unwrap();
        write_pdf(&t.path().join("lease.pdf"), &["one", "Notice period of three months"]);
        fs::write(t.path().join("icon.png"), "small").unwrap();
        let r = rules(t.path());
        let files = candidates(&Index::build(&r), &Query::default());
        assert_eq!(files.len(), 1);
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE docs (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT UNIQUE, modified INTEGER, size INTEGER, text TEXT)").unwrap();
        let mut l = Library { db, docs: HashMap::new(), last: 0 };
        let m = Matcher::new(&Query::parse("three months")).unwrap();
        assert_eq!((l.search(&files, &m).len(), l.unread(&files).len()), (0, 1));

        let put = |l: &Library, text: &str| {
            l.db.execute("INSERT OR REPLACE INTO docs (path, modified, size, text) VALUES (?1, ?2, ?3, ?4)", params![files[0].path, files[0].modified, files[0].size as i64, text]).unwrap();
        };
        put(&l, "one\x0cNotice period of three months\nmore");
        l.update().unwrap();
        let found = l.search(&files, &m);
        assert_eq!((found[0].page, found[0].text.as_deref()), (Some(2), Some("Notice period of three months")));
        put(&l, "new");
        l.update().unwrap();
        assert!(l.search(&files, &m).is_empty());
        let changed = Hit { size: 1, ..files[0].clone() };
        assert_eq!(l.unread(&[changed]).len(), 1);

        fs::remove_file(t.path().join("lease.pdf")).unwrap();
        l.prune(|_| false).unwrap();
        assert_eq!(l.docs.len(), 1);
        l.prune(|f| r.covers(f)).unwrap();
        assert_eq!(l.docs.len(), 0);
        l.update().unwrap();
        assert_eq!(l.docs.len(), 0);
    }
}
