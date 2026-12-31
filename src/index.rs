//! The list of all files, kept in memory. Nothing is written to disk.
use crate::{config::{self, Config}, query::fold};
use anyhow::{Result, bail};
use rayon::prelude::*;
use std::{
    collections::HashMap,
    os::macos::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Mutex, atomic::{AtomicUsize, Ordering}},
};

/// Folders that macOS shows as one file.
const PACKAGES: &[&str] = &[
    "app", "appex", "bundle", "framework", "plugin", "kext", "photoslibrary", "photolibrary", "musiclibrary", "tvlibrary",
    "imovielibrary", "fcpbundle", "logicx", "band", "sparsebundle", "xcodeproj", "xcworkspace", "playground", "rtfd",
    "pages", "numbers", "key", "scptd", "xcarchive",
];
/// Set on files whose content is only in the cloud. Reading one would download it.
pub const SF_DATALESS: u32 = 0x4000_0000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    File,
    /// A file that is only in the cloud.
    Remote,
    /// Something else that cannot be read like a file: a link, a socket, a package.
    Other,
    Folder,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: Box<str>,
    /// The name as it is searched, if that differs.
    folded: Option<Box<str>>,
    /// Seconds since 1970.
    pub modified: i64,
    pub size: u64,
    pub kind: Kind,
}

impl Entry {
    pub fn folded(&self) -> &str {
        self.folded.as_deref().unwrap_or(&self.name)
    }

    fn read(e: &std::fs::DirEntry) -> Option<Entry> {
        // A name that is not valid text cannot be typed either.
        let name = e.file_name().into_string().ok()?;
        let m = e.metadata().ok()?;
        let kind = match () {
            _ if m.is_dir() && package(&name) => Kind::Other,
            _ if m.is_dir() => Kind::Folder,
            _ if !m.is_file() => Kind::Other,
            _ if m.st_flags() & SF_DATALESS != 0 => Kind::Remote,
            _ => Kind::File,
        };
        let folded = Some(fold(&name)).filter(|f| *f != name).map(String::into_boxed_str);
        Some(Entry { name: name.into(), folded, modified: m.st_mtime(), size: m.len(), kind })
    }
}

#[derive(Debug)]
pub struct Folder {
    pub path: Box<str>,
    pub folded: Box<str>,
    pub entries: Vec<Entry>,
}

fn package(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, e)| !stem.is_empty() && PACKAGES.iter().any(|p| e.eq_ignore_ascii_case(p)))
}

/// Decides which folders are searched.
#[derive(Debug, Clone)]
pub struct Rules {
    pub roots: Vec<PathBuf>,
    names: Vec<String>,
    paths: Vec<PathBuf>,
    hidden: bool,
}

impl Rules {
    pub fn new(c: &Config) -> Result<Rules> {
        let mut rules = Rules { roots: vec![], names: vec![], paths: vec![], hidden: c.hidden };
        for s in &c.skip {
            if s.starts_with(['/', '~']) {
                let p = config::expand(s)?;
                rules.paths.push(p.canonicalize().unwrap_or(p));
            } else {
                rules.names.push(s.clone());
            }
        }
        // A folder that does not exist may be on a disk that is not connected.
        let mut roots: Vec<PathBuf> = c.folders.iter().filter_map(|f| config::expand(f).ok()?.canonicalize().ok()).filter(|p| p.is_dir()).collect();
        roots.sort();
        roots.dedup();
        for r in roots {
            // Parents sort first. A folder that a parent already covers would be listed twice.
            if !rules.covers(&r) {
                rules.roots.push(r);
            }
        }
        if rules.roots.is_empty() {
            bail!("none of the folders in the settings exist");
        }
        Ok(rules)
    }

    /// Whether to look inside this folder, judging by its own name and path.
    fn enters(&self, path: &Path, name: &str) -> bool {
        !(name.starts_with('.') && !self.hidden || package(name) || self.names.iter().any(|n| n == name) || self.paths.iter().any(|p| p == path))
    }

    /// Whether this folder and everything above it, up to a root, is searched.
    pub fn covers(&self, folder: &Path) -> bool {
        self.roots.iter().any(|r| {
            let Ok(rest) = folder.strip_prefix(r) else { return false };
            let mut at = r.clone();
            rest.components().all(|c| {
                at.push(c);
                c.as_os_str().to_str().is_some_and(|n| self.enters(&at, n))
            })
        })
    }
}

#[derive(Default)]
pub struct Index {
    folders: HashMap<Box<str>, Folder>,
    /// Folders that macOS did not let us read.
    pub unreadable: usize,
}

impl Index {
    pub fn build(rules: &Rules) -> Index {
        let mut index = Index::default();
        for r in &rules.roots {
            index.add(r, rules);
        }
        index
    }

    /// Reads a folder and everything in it.
    fn add(&mut self, root: &Path, rules: &Rules) {
        let (found, unreadable) = walk(root, rules);
        self.unreadable += unreadable;
        self.folders.extend(found.into_iter().map(|f| (f.path.clone(), f)));
    }

    pub fn folders(&self) -> impl ParallelIterator<Item = &Folder> {
        self.folders.par_iter().map(|f| f.1)
    }

    pub fn folder(&self, path: &str) -> Option<&Folder> {
        self.folders.get(path)
    }

    pub fn len(&self) -> usize {
        self.folders.values().map(|f| f.entries.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The listed folder in which a change at `path` shows, if it matters.
    pub fn place(&self, path: &Path, rules: &Rules) -> Option<PathBuf> {
        let parent = path.parent()?;
        if !rules.covers(parent) {
            // A root itself changed, for example because its disk was disconnected.
            return rules.roots.iter().find(|r| *r == path).cloned();
        }
        let mut child = path;
        for folder in parent.ancestors() {
            if let Some(f) = folder.to_str().and_then(|p| self.folders.get(p)) {
                let name = child.file_name()?.to_str()?;
                // Something changed inside a folder that is left out because of its content.
                let left_out = child != path && f.entries.iter().any(|e| &*e.name == name);
                return (!left_out).then(|| folder.into());
            }
            child = folder;
        }
        // Above every listed folder: a root that has come back.
        rules.roots.iter().find(|r| path.starts_with(r)).cloned()
    }

    /// Lists one folder again and reads the folders that are new in it.
    pub fn refresh(&mut self, path: &Path, rules: &Rules) {
        let Some(key) = path.to_str() else { return };
        let new = match list(path) {
            Ok(f) => f,
            // A folder that exists but cannot be read keeps its old list.
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return,
            Err(_) => return self.remove(key),
        };
        let subfolders = |f: &Folder| -> Vec<Box<str>> { f.entries.iter().filter(|e| e.kind == Kind::Folder).map(|e| e.name.clone()).collect() };
        let old = self.folders.get(key).map(subfolders).unwrap_or_default();
        let now = subfolders(&new);
        self.folders.insert(key.into(), new);
        for name in old.iter().filter(|n| !now.contains(n)) {
            self.remove(&join(key, name));
        }
        for name in now.iter().filter(|n| !old.contains(n)) {
            let p = path.join(&**name);
            if rules.enters(&p, name) {
                self.add(&p, rules);
            }
        }
    }

    fn remove(&mut self, key: &str) {
        if let Some(f) = self.folders.remove(key) {
            for e in f.entries.iter().filter(|e| e.kind == Kind::Folder) {
                self.remove(&join(key, &e.name));
            }
        }
    }
}

pub fn join(folder: &str, name: &str) -> String {
    format!("{}/{name}", folder.trim_end_matches('/'))
}

fn list(path: &Path) -> std::io::Result<Folder> {
    let entries = std::fs::read_dir(path)?.filter_map(|e| Entry::read(&e.ok()?)).collect();
    let text = path.to_str().ok_or(std::io::ErrorKind::InvalidData)?;
    Ok(Folder { path: text.into(), folded: fold(text).into(), entries })
}

fn walk(root: &Path, rules: &Rules) -> (Vec<Folder>, usize) {
    fn visit<'a>(s: &rayon::Scope<'a>, path: PathBuf, top: bool, rules: &'a Rules, out: &'a Mutex<Vec<Folder>>, bad: &'a AtomicUsize) {
        let Ok(f) = list(&path) else {
            bad.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if !top && f.entries.iter().any(|e| &*e.name == "CACHEDIR.TAG") {
            return;
        }
        for e in f.entries.iter().filter(|e| e.kind == Kind::Folder) {
            let p = path.join(&*e.name);
            if rules.enters(&p, &e.name) {
                s.spawn(move |s| visit(s, p, false, rules, out, bad));
            }
        }
        out.lock().unwrap().push(f);
    }
    let (out, bad) = (Mutex::default(), AtomicUsize::new(0));
    // A folder that is a root was chosen by hand, so its marker does not count.
    let top = rules.roots.iter().any(|r| r == root);
    rayon::scope(|s| visit(s, root.into(), top, rules, &out, &bad));
    (out.into_inner().unwrap(), bad.into_inner())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::fs;

    pub fn rules(root: &Path) -> Rules {
        let c = Config { folders: vec![root.to_str().unwrap().into()], ..Config::default() };
        Rules::new(&c).unwrap()
    }

    fn names(i: &Index) -> Vec<String> {
        let mut v: Vec<_> = i.folders.values().flat_map(|f| f.entries.iter().map(|e| e.name.to_string())).collect();
        v.sort();
        v
    }

    #[test]
    fn leaves_out_what_the_rules_say() {
        let t = tempfile::tempdir().unwrap();
        for d in ["docs", ".git", "node_modules", "target", "My.app"] {
            fs::create_dir(t.path().join(d)).unwrap();
            fs::write(t.path().join(d).join(format!("in-{d}")), "").unwrap();
        }
        fs::write(t.path().join("target/CACHEDIR.TAG"), "").unwrap();
        fs::write(t.path().join(".zshrc"), "").unwrap();
        let i = Index::build(&rules(t.path()));
        assert_eq!(names(&i), [".git", ".zshrc", "My.app", "docs", "in-docs", "node_modules", "target"]);
    }

    #[test]
    fn nested_roots_are_listed_once() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("a/b")).unwrap();
        fs::create_dir_all(t.path().join(".c/d")).unwrap();
        let p = |s: &str| t.path().join(s).to_str().unwrap().to_string();
        let c = Config { folders: vec![p("a/b"), p(""), p(".c/d"), p("missing")], ..Config::default() };
        let real = t.path().canonicalize().unwrap();
        assert_eq!(Rules::new(&c).unwrap().roots, [real.clone(), real.join(".c/d")]);
    }

    #[test]
    fn follows_changes() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let r = rules(&root);
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/b/old"), "").unwrap();
        fs::create_dir(root.join("target")).unwrap();
        fs::write(root.join("target/CACHEDIR.TAG"), "").unwrap();
        let mut i = Index::build(&r);

        // A change deep inside a new folder leads to the nearest folder that is listed.
        fs::create_dir_all(root.join("a/new/deep")).unwrap();
        fs::write(root.join("a/new/deep/file"), "").unwrap();
        let place = i.place(&root.join("a/new/deep/file"), &r).unwrap();
        assert_eq!(place, root.join("a"));
        i.refresh(&place, &r);
        assert_eq!(names(&i), ["a", "b", "deep", "file", "new", "old", "target"]);

        // A renamed folder takes its content along.
        fs::rename(root.join("a"), root.join("z")).unwrap();
        i.refresh(&root, &r);
        assert_eq!(names(&i), ["b", "deep", "file", "new", "old", "target", "z"]);
        assert!(i.folders.keys().all(|k| !k.contains("/a")));

        assert_eq!(i.place(&root.join("target/debug/x"), &r), None);
        assert_eq!(i.place(&root.join(".git/x"), &r), None);
        assert_eq!(i.place(Path::new("/elsewhere/x"), &r), None);

        fs::remove_dir_all(root.join("z")).unwrap();
        i.refresh(&root.join("z/b"), &r);
        i.refresh(&root, &r);
        assert_eq!(names(&i), ["target"]);
    }
}
