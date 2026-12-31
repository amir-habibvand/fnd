//! Arranges files in folders, for the tree in the window.
use crate::{config, index::{Index, Kind, join}, search::Hit};
use std::{collections::{BTreeMap, HashSet}, path::Path};

/// One row of the window, in a list or a tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub hit: Hit,
    pub depth: usize,
    /// For a folder in a tree: whether its content is shown.
    pub open: Option<bool>,
    /// What a tree calls it. A chain of folders with nothing else in them is one row.
    pub label: Option<String>,
}

pub fn list(hits: &[Hit]) -> Vec<Row> {
    hits.iter().map(|h| Row { hit: h.clone(), depth: 0, open: None, label: None }).collect()
}

#[derive(Default)]
struct Node<'a> {
    /// Sorted: folders first, then by name without regard to case.
    children: BTreeMap<(bool, String, &'a str), Node<'a>>,
    hit: Option<&'a Hit>,
}

/// The results in their folders. Folders whose path is in `closed` hide their content.
pub fn of_hits(hits: &[Hit], closed: &HashSet<String>) -> Vec<Row> {
    let mut top = Node::default();
    for h in hits {
        let mut at = &mut top;
        let mut parts = h.path.split('/').filter(|p| !p.is_empty()).peekable();
        while let Some(p) = parts.next() {
            let file = parts.peek().is_none() && !h.folder;
            at = at.children.entry((file, p.to_lowercase(), p)).or_default();
        }
        at.hit = Some(h);
    }
    let mut out = vec![];
    for ((_, _, name), n) in &top.children {
        add(n, format!("/{name}"), format!("/{name}"), 0, closed, &mut out);
    }
    out
}

fn add(mut n: &Node, mut path: String, mut label: String, depth: usize, closed: &HashSet<String>, out: &mut Vec<Row>) {
    while n.hit.is_none()
        && let (1, Some(((false, _, name), only))) = (n.children.len(), n.children.first_key_value())
        && !only.children.is_empty() {
            path = join(&path, name);
            label = join(&label, name);
            n = only;
        }
    let open = (!n.children.is_empty()).then(|| !closed.contains(&path));
    let short = config::short(&path);
    if depth == 0 || label.contains("com~apple~CloudDocs") {
        label = short;
    }
    let hit = n.hit.cloned().unwrap_or_else(|| folder(path.clone()));
    out.push(Row { hit, depth, open, label: Some(label) });
    if open == Some(true) {
        for ((_, _, name), child) in &n.children {
            add(child, join(&path, name), name.to_string(), depth + 1, closed, out);
        }
    }
}

fn folder(path: String) -> Hit {
    Hit { path, folder: true, ..Hit::default() }
}

/// The searched folders themselves. Those whose path is in `opened` show their content.
pub fn browse(index: &Index, roots: &[impl AsRef<Path>], opened: &HashSet<String>) -> Vec<Row> {
    let mut out = vec![];
    for r in roots {
        if let Some(path) = r.as_ref().to_str() {
            visit(index, folder(path.into()), config::short(path), 0, opened, &mut out);
        }
    }
    out
}

fn visit(index: &Index, hit: Hit, label: String, depth: usize, opened: &HashSet<String>, out: &mut Vec<Row>) {
    let inside = index.folder(&hit.path).filter(|_| hit.folder);
    let open = inside.map(|_| opened.contains(&hit.path));
    out.push(Row { hit, depth, open, label: Some(label) });
    if let (Some(f), Some(true)) = (inside, open) {
        let mut entries: Vec<_> = f.entries.iter().filter(|e| !e.name.starts_with('.')).collect();
        entries.sort_by_cached_key(|e| (e.kind != Kind::Folder, e.name.to_lowercase()));
        for e in entries {
            visit(index, Hit::new(f, e), e.name.to_string(), depth + 1, opened, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::rules;

    fn shown(rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| format!("{}{}{}", " ".repeat(r.depth), match r.open { Some(true) => "v", Some(false) => ">", None => "" }, r.label.as_deref().unwrap())).collect()
    }

    #[test]
    fn groups_results_and_joins_chains() {
        let hit = |p: &str, folder| Hit { path: p.into(), folder, ..Hit::default() };
        let hits = [hit("/w/a/src/main.rs", false), hit("/w/a/src/App", true), hit("/w/b/c/x.rs", false), hit("/w/a/src/App/y.rs", false)];
        let none = HashSet::new();
        assert_eq!(shown(&of_hits(&hits, &none)), ["v/w", " va/src", "  vApp", "   y.rs", "  main.rs", " vb/c", "  x.rs"]);
        let closed = HashSet::from(["/w/a/src".to_string()]);
        assert_eq!(shown(&of_hits(&hits, &closed)), ["v/w", " >a/src", " vb/c", "  x.rs"]);
        assert!(of_hits(&[], &none).is_empty());
    }

    #[test]
    fn browses_folders() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        for d in ["b/in", "node_modules/x"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["A.txt", ".hidden", "b/z"] {
            std::fs::write(root.join(f), "").unwrap();
        }
        let r = rules(&root);
        let index = Index::build(&r);
        let path = root.to_str().unwrap();
        let rows = browse(&index, &r.roots, &HashSet::from([path.to_string()]));
        assert_eq!(shown(&rows)[1..], [" >b", " node_modules", " A.txt"]);
        let rows = browse(&index, &r.roots, &HashSet::from([path.to_string(), format!("{path}/b")]));
        assert_eq!(shown(&rows)[1..], [" vb", "  >in", "  z", " node_modules", " A.txt"]);
    }
}
