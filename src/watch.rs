//! Keeps the index up to date in the background.
use crate::index::{Index, Rules};
use notify::{EventKind, RecursiveMode, Watcher};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, RwLock, mpsc::{Receiver, Sender, channel}},
    time::Duration,
};

pub type Shared = Arc<RwLock<Index>>;

/// How long to gather changes before looking at them.
const PAUSE: Duration = Duration::from_millis(400);

enum Change {
    Path(PathBuf),
    /// macOS lost track of what changed, or the user asked.
    Everything,
    Stop,
}

/// Follows changes until it is dropped.
pub struct Handle(Sender<Change>);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.0.send(Change::Stop);
    }
}

impl Handle {
    pub fn rebuild(&self) {
        let _ = self.0.send(Change::Everything);
    }
}

/// Reads all files and then follows changes. Calls `changed` after each update,
/// with an error if changes cannot be followed.
pub fn start(rules: Rules, index: Shared, changed: impl Fn(Option<String>) + Send + 'static) -> Handle {
    let (tx, rx) = channel();
    let handle = Handle(tx.clone());
    std::thread::spawn(move || {
        // Watching starts first, so that nothing changes unnoticed in between.
        let mut problem = None;
        let watcher = notify::recommended_watcher(move |e: notify::Result<notify::Event>| match e {
            Ok(e) if e.need_rescan() => drop(tx.send(Change::Everything)),
            Ok(e) if matches!(e.kind, EventKind::Access(_)) => {}
            Ok(e) => e.paths.into_iter().for_each(|p| drop(tx.send(Change::Path(p)))),
            Err(_) => {}
        });
        let _watcher = match watcher {
            Ok(mut w) => {
                for r in &rules.roots {
                    if let Err(e) = w.watch(r, RecursiveMode::Recursive) {
                        problem = Some(format!("Changes in {} are not noticed: {e}", r.display()));
                    }
                }
                Some(w)
            }
            Err(e) => {
                problem = Some(format!("Changes are not noticed: {e}"));
                None
            }
        };
        *index.write().unwrap() = Index::build(&rules);
        changed(problem);
        follow(&rules, &index, &rx, || changed(None));
    });
    handle
}

fn follow(rules: &Rules, index: &Shared, rx: &Receiver<Change>, changed: impl Fn()) {
    while let Ok(first) = rx.recv() {
        std::thread::sleep(PAUSE);
        let mut folders = BTreeSet::new();
        let mut everything = false;
        {
            let index = index.read().unwrap();
            for c in std::iter::once(first).chain(rx.try_iter()) {
                match c {
                    Change::Stop => return,
                    Change::Everything => everything = true,
                    Change::Path(p) => folders.extend(index.place(&p, rules)),
                }
            }
        }
        if everything {
            let new = Index::build(rules);
            *index.write().unwrap() = new;
        } else if folders.is_empty() {
            continue;
        } else {
            for f in folders {
                index.write().unwrap().refresh(&f, rules);
            }
        }
        changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{index::tests::rules, query::Query, search};
    use std::{fs, time::Instant};

    #[test]
    fn notices_changes() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("first"), "").unwrap();
        let index = Shared::default();
        let (tx, rx) = channel();
        let _handle = start(rules(t.path()), index.clone(), move |p| drop(tx.send(p)));
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), None);
        let wait = |name: &str, there: bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while (search::search(&index.read().unwrap(), &Query::parse(name), 9).total > 0) != there {
                assert!(Instant::now() < end, "{name} is not {}", if there { "found" } else { "gone" });
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        wait("first", true);
        fs::create_dir_all(t.path().join("deep/er")).unwrap();
        fs::write(t.path().join("deep/er/second"), "").unwrap();
        wait("second", true);
        fs::rename(t.path().join("deep"), t.path().join("moved")).unwrap();
        wait("deep", false);
        wait("moved/er/second", true);
        fs::remove_dir_all(t.path().join("moved")).unwrap();
        wait("second", false);
    }
}
