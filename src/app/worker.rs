//! Searches off the main thread, so that typing never waits.
use super::with_app;
use crate::{
    contents::{self, Matcher},
    documents::{self, Library},
    query::Query,
    search::{self, Hit},
    watch::Shared,
};
use anyhow::Result;
use dispatch2::DispatchQueue;
use std::{
    sync::{Arc, atomic::{AtomicU64, Ordering}, mpsc::{Receiver, Sender, channel}},
    time::Duration,
};

/// Rows in the window. Nobody scrolls further; they type another word.
const ROWS: usize = 300;
/// How long to wait for the next key before reading files.
const PAUSE: Duration = Duration::from_millis(120);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    Names,
    Contents,
    Documents,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Names, Mode::Contents, Mode::Documents];
}

struct Job {
    id: u64,
    text: String,
    mode: Mode,
    index: Shared,
    max: u64,
}

#[derive(Default)]
pub struct Results {
    pub hits: Vec<Hit>,
    pub total: usize,
    /// More results follow.
    pub busy: bool,
    /// Some files were not looked at, because there were enough results.
    pub partial: bool,
    /// PDFs and images that pass the filters but have not been read.
    pub unread: usize,
    pub problem: Option<String>,
}

pub struct Worker {
    jobs: Sender<Job>,
    latest: Arc<AtomicU64>,
}

impl Worker {
    pub fn new() -> Worker {
        let (jobs, rx) = channel();
        let latest = Arc::new(AtomicU64::new(0));
        let current = latest.clone();
        std::thread::spawn(move || run(rx, &current));
        Worker { jobs, latest }
    }

    /// Replaces the search that is running. `max` is the size of the largest file to look into.
    pub fn search(&self, text: String, mode: Mode, index: Shared, max: u64) {
        let id = self.latest.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.jobs.send(Job { id, text, mode, index, max });
    }

    pub fn cancel(&self) {
        self.latest.fetch_add(1, Ordering::Relaxed);
    }

    pub fn is_latest(&self, id: u64) -> bool {
        self.latest.load(Ordering::Relaxed) == id
    }
}

fn send(id: u64, r: Results) {
    DispatchQueue::main().exec_async(move || {
        with_app(|a| a.show_results(id, r));
    });
}

fn run(rx: Receiver<Job>, latest: &AtomicU64) {
    let mut library = None;
    while let Ok(job) = rx.recv() {
        let stopped = || latest.load(Ordering::Relaxed) != job.id;
        if stopped() {
            continue;
        }
        let q = Query::parse(&job.text);
        let r = match job.mode {
            Mode::Names => {
                let found = search::search(&job.index.read().unwrap(), &q, ROWS);
                Results { hits: found.hits, total: found.total, ..Results::default() }
            }
            Mode::Contents => {
                std::thread::sleep(PAUSE);
                inside(&job, &q, stopped)
            }
            Mode::Documents => read_before(&job, &q, &mut library)
                .unwrap_or_else(|e| Results { problem: Some(format!("{e:#}")), ..Results::default() }),
        };
        send(job.id, r);
    }
}

fn matcher(q: &Query) -> Option<Matcher> {
    // A single letter is in nearly every file.
    Matcher::new(q).filter(|_| q.regex.is_some() || q.text.chars().count() > 1)
}

fn inside(job: &Job, q: &Query, stopped: impl Fn() -> bool + Sync) -> Results {
    let (Some(m), false) = (matcher(q), stopped()) else { return Results::default() };
    let files = contents::candidates(&job.index.read().unwrap(), q, job.max);
    let mut hits = vec![];
    let all = contents::search(files, &m, stopped, |found| {
        hits = found.to_vec();
        send(job.id, Results { hits: hits.clone(), total: hits.len(), busy: true, ..Results::default() });
    });
    Results { total: hits.len(), hits, partial: !all, ..Results::default() }
}

fn read_before(job: &Job, q: &Query, library: &mut Option<Library>) -> Result<Results> {
    let l = match library {
        Some(l) => {
            l.update()?;
            l
        }
        None => library.insert(Library::open()?),
    };
    let files = documents::candidates(&job.index.read().unwrap(), q);
    let unread = l.unread(&files).len();
    let mut hits = matcher(q).map(|m| l.search(&files, &m)).unwrap_or_default();
    let total = hits.len();
    hits.truncate(ROWS);
    Ok(Results { hits, total, unread, ..Results::default() })
}
