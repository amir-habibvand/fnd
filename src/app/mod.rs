//! The menu bar app and its search window.
mod settings;
mod ui;
mod worker;

use crate::{
    config::{self, Config},
    contents::{self, Matcher},
    documents::{self, Library},
    index::Rules,
    login,
    query::Query,
    search::Hit,
    tree::{self, Row},
    watch::{self, Shared},
};
use anyhow::{Context, Result, bail};
use dispatch2::DispatchQueue;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashSet,
    fs::File,
    io::{Read, Write},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant, SystemTime},
};
use settings::Settings;
use ui::Ui;
use worker::{Mode, Results, Worker};

const KEYS: &str = "↩ open   ⌘O show in Finder   ⌘C copy   ⇧⌘C copy path   ⌘T tree   ⇥ where to search";
/// Seconds between looks at the settings file.
const POLL: f64 = 1.0;
/// How much of a text file the preview reads.
const PREVIEW: u64 = 256 * 1024;

const UNREAD: &str = "Fnd can find the text in your PDFs, scans, photos and screenshots.

It reads them only when you ask, because that can take a few minutes. macOS does the reading, on this Mac, and Fnd remembers the text until you delete it in the settings.

Press ⌘R to read them now, or type a filter first to read only some:

    in:documents
    ext:pdf in:taxes";

/// The reading of PDFs and images that is going on.
struct Reading {
    stop: Arc<AtomicBool>,
    done: usize,
    total: usize,
}

pub struct State {
    config: RefCell<Config>,
    config_time: Cell<Option<SystemTime>>,
    /// Why the settings file could not be used at the start.
    problem: Option<String>,
    index: RefCell<Shared>,
    worker: Worker,
    watching: RefCell<Option<watch::Handle>>,
    /// All files have been listed once.
    ready: Cell<bool>,
    mode: Cell<Mode>,
    tree: Cell<bool>,
    results: RefCell<Vec<Hit>>,
    rows: RefCell<Vec<Row>>,
    /// Folders closed in a tree of results, and those opened while browsing.
    closed: RefCell<HashSet<String>>,
    opened: RefCell<HashSet<String>>,
    reading: RefCell<Option<Reading>>,
    /// The user chose a row, so new results must not move the selection.
    moved: Cell<bool>,
    ui: OnceCell<Ui>,
    settings: OnceCell<Retained<Settings>>,
    status_item: OnceCell<Retained<NSStatusItem>>,
    hotkeys: OnceCell<GlobalHotKeyManager>,
    hotkey: Cell<Option<HotKey>>,
    _lock: File,
}

thread_local!(static APP: OnceCell<Retained<Delegate>> = const { OnceCell::new() });

/// Runs only on the main thread, where APP lives; elsewhere it does nothing.
fn with_app<T>(f: impl FnOnce(&Delegate) -> T) -> Option<T> {
    let app = APP.with(|a| a.get().cloned())?;
    Some(f(&app))
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Delegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FndDelegate"]
    #[ivars = State]
    pub struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _n: &NSNotification) {
            self.start();
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopened(&self, _app: &NSApplication, _visible: bool) -> bool {
            if settings_wanted() {
                self.settings().show();
            } else {
                self.show();
            }
            false
        }
    }

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowDidResignKey:))]
        fn resigned(&self, _n: &NSNotification) {
            #[cfg(debug_assertions)]
            if std::env::var_os("FND_SNAPSHOT").is_some() {
                return;
            }
            self.hide();
        }
    }

    unsafe impl NSControlTextEditingDelegate for Delegate {
        #[unsafe(method(controlTextDidChange:))]
        fn typed(&self, _n: &NSNotification) {
            self.ivars().moved.set(false);
            self.ivars().closed.borrow_mut().clear();
            self.search();
        }
    }

    unsafe impl NSTextFieldDelegate for Delegate {}

    unsafe impl NSTableViewDataSource for Delegate {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn row_count(&self, _t: &NSTableView) -> isize {
            self.ivars().rows.borrow().len() as isize
        }
    }

    unsafe impl NSTableViewDelegate for Delegate {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn row_view(&self, _t: &NSTableView, _c: Option<&NSTableColumn>, row: isize) -> Option<Retained<NSView>> {
            let index = usize::try_from(row).unwrap_or(usize::MAX);
            self.ivars().rows.borrow().get(index).map(|r| ui::row(self.mtm(), self, r, index))
        }

        #[unsafe(method(tableView:heightOfRow:))]
        fn row_height(&self, _t: &NSTableView, _row: isize) -> f64 {
            if self.ivars().tree.get() { ui::TREE_ROW } else { ui::ROW }
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_changed(&self, _n: &NSNotification) {
            self.preview_soon();
        }
    }

    unsafe impl NSMenuDelegate for Delegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_opens(&self, menu: &NSMenu) {
            self.fill_menu(menu);
        }
    }

    impl Delegate {
        #[unsafe(method(preview:))]
        fn preview_(&self, _o: Option<&AnyObject>) {
            self.preview();
        }

        #[unsafe(method(modeClicked:))]
        fn mode_clicked(&self, _o: Option<&AnyObject>) {
            self.set_mode(Mode::ALL[self.ui().modes.selectedSegment().clamp(0, 2) as usize]);
        }

        #[unsafe(method(treeClicked:))]
        fn tree_clicked(&self, _o: Option<&AnyObject>) {
            self.set_tree(!self.ivars().tree.get());
        }

        #[unsafe(method(chevronClicked:))]
        fn chevron_clicked(&self, b: &NSButton) {
            self.toggle(usize::try_from(b.tag()).unwrap_or(usize::MAX));
        }

        #[unsafe(method(tick:))]
        fn tick_(&self, _t: &AnyObject) {
            self.tick();
        }

        #[unsafe(method(rowDoubleClicked:))]
        fn double_clicked(&self, _o: Option<&AnyObject>) {
            let row = self.selected();
            if self.ivars().rows.borrow().get(row.unwrap_or(usize::MAX)).is_some_and(|r| r.open.is_some()) {
                self.toggle(row.unwrap());
            } else {
                self.open(row);
            }
        }

        #[unsafe(method(menuShow:))]
        fn menu_show(&self, _o: Option<&AnyObject>) {
            self.show();
        }

        #[unsafe(method(menuAccess:))]
        fn menu_access(&self, _o: Option<&AnyObject>) {
            open_access();
        }

        #[unsafe(method(menuRebuild:))]
        fn menu_rebuild(&self, _o: Option<&AnyObject>) {
            if let Some(w) = &*self.ivars().watching.borrow() {
                w.rebuild();
            }
        }

        #[unsafe(method(menuSettings:))]
        fn menu_settings(&self, _o: Option<&AnyObject>) {
            self.settings().show();
        }

        #[unsafe(method(menuLogin:))]
        fn menu_login(&self, _o: Option<&AnyObject>) {
            if let Err(e) = login::set(!login::enabled()) {
                self.report(&format!("{e:#}"));
            }
        }

        #[unsafe(method(menuQuit:))]
        fn menu_quit(&self, _o: Option<&AnyObject>) {
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }

        #[cfg(debug_assertions)]
        #[unsafe(method(snapshotKeys:))]
        fn snapshot_keys_(&self, _o: Option<&AnyObject>) {
            self.snapshot_keys();
        }

        #[cfg(debug_assertions)]
        #[unsafe(method(capture:))]
        fn capture_(&self, _o: Option<&AnyObject>) {
            self.capture();
        }
    }
);

fn lock_file() -> Result<File> {
    // Not emptied when opened, because it holds the number of the running process.
    Ok(File::options().read(true).write(true).create(true).truncate(false).open(config::data_dir()?.join("app.lock"))?)
}

/// The process of the running app.
pub fn running() -> Result<Option<i32>> {
    let mut f = lock_file()?;
    if f.try_lock().is_ok() {
        return Ok(None);
    }
    let mut pid = String::new();
    f.read_to_string(&mut pid)?;
    Ok(Some(pid.trim().parse().context("app.lock does not name a process")?))
}

pub fn stop() -> Result<()> {
    let Some(pid) = running()? else { return Ok(()) };
    // The lock is held, so the number belongs to the running app and not to a later process.
    if pid <= 1 || unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
        bail!("cannot stop Fnd: {}", std::io::Error::last_os_error());
    }
    let end = Instant::now() + Duration::from_secs(3);
    while running()?.is_some() {
        if Instant::now() > end {
            bail!("Fnd does not stop");
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}

fn settings_request() -> Result<std::path::PathBuf> {
    Ok(config::data_dir()?.join("show-settings"))
}

/// Makes the app show its settings, and not the search window, when it is opened next.
pub fn ask_for_settings() -> Result<()> {
    File::create(settings_request()?)?;
    Ok(())
}

fn settings_wanted() -> bool {
    settings_request().is_ok_and(|p| std::fs::remove_file(p).is_ok())
}

/// Starts the app and returns when it quits.
pub fn run() -> Result<()> {
    let mtm = MainThreadMarker::new().context("the app must start on the main thread")?;
    let mut lock = lock_file()?;
    if lock.try_lock().is_err() {
        bail!("Fnd is already running");
    }
    lock.set_len(0)?;
    write!(lock, "{}", std::process::id())?;
    let (config, problem) = Config::load_or_default();
    let state = State {
        problem,
        worker: Worker::new(),
        tree: Cell::new(config.tree),
        config: RefCell::new(config),
        config_time: Cell::new(config_time()),
        index: RefCell::default(),
        watching: RefCell::default(),
        ready: Cell::new(false),
        mode: Cell::new(Mode::Names),
        results: RefCell::default(),
        rows: RefCell::default(),
        closed: RefCell::default(),
        opened: RefCell::new(config::home()?.canonicalize()?.to_str().map(String::from).into_iter().collect()),
        reading: RefCell::default(),
        moved: Cell::new(false),
        ui: OnceCell::new(),
        settings: OnceCell::new(),
        status_item: OnceCell::new(),
        hotkeys: OnceCell::new(),
        hotkey: Cell::new(None),
        _lock: lock,
    };
    let this = Delegate::alloc(mtm).set_ivars(state);
    let delegate: Retained<Delegate> = unsafe { msg_send![super(this), init] };
    APP.with(|a| a.set(delegate.clone())).ok();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
    Ok(())
}

/// Whether Fnd may read all folders. Only programs with Full Disk Access can open this file.
fn has_access() -> bool {
    config::home().is_ok_and(|h| File::open(h.join("Library/Application Support/com.apple.TCC/TCC.db")).is_ok())
}

fn open_access() {
    let url = ns_string!("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles");
    if let Some(u) = NSURL::URLWithString(url) {
        NSWorkspace::sharedWorkspace().openURL(&u);
    }
}

fn open_settings_file() -> Result<()> {
    if !std::process::Command::new("/usr/bin/open").arg("-t").arg(config::path()?).status()?.success() {
        bail!("macOS could not open the settings file");
    }
    Ok(())
}

fn config_time() -> Option<SystemTime> {
    std::fs::metadata(config::path().ok()?).ok()?.modified().ok()
}

impl Delegate {
    fn settings(&self) -> &Settings {
        self.ivars().settings.get_or_init(|| Settings::new(self.mtm()))
    }

    fn ui(&self) -> &Ui {
        self.ivars().ui.get_or_init(|| ui::build(self.mtm(), self))
    }

    fn start(&self) {
        let s = self.ivars();
        self.ui().set_mode(Mode::Names);
        self.ui().set_tree(s.tree.get());
        self.add_edit_menu();
        self.watch();
        #[cfg(debug_assertions)]
        if std::env::var_os("FND_SNAPSHOT").is_some() {
            return self.later(sel!(snapshotKeys:), 1.0);
        }
        let bar = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        let menu = NSMenu::new(self.mtm());
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(ProtocolObject::from_ref(self)));
        bar.setMenu(Some(&menu));
        let _ = s.status_item.set(bar);
        self.icon("doc.text.magnifyingglass", "Fnd");
        if let Err(e) = self.register_hotkey() {
            self.report(&format!("The hotkey does not work: {e:#}"));
        }
        if let Some(p) = &s.problem {
            self.report(p);
        }
        let timer = unsafe { NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(POLL, self, sel!(tick:), None, true) };
        // Lets macOS combine it with other work, which saves energy.
        timer.setTolerance(POLL / 2.0);
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
        if settings_wanted() {
            self.settings().show();
        }
    }

    /// The menu is never visible, but it gives text fields their usual shortcuts.
    fn add_edit_menu(&self) {
        let mtm = self.mtm();
        let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Edit"));
        for (title, action, key) in [
            ("Undo", sel!(undo:), "z"),
            ("Redo", sel!(redo:), "Z"),
            ("Cut", sel!(cut:), "x"),
            ("Copy", sel!(copy:), "c"),
            ("Paste", sel!(paste:), "v"),
            ("Select All", sel!(selectAll:), "a"),
            ("Close", sel!(performClose:), "w"),
        ] {
            unsafe { edit.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), Some(action), &NSString::from_str(key)) };
        }
        let (bar, holder) = (NSMenu::new(mtm), NSMenuItem::new(mtm));
        holder.setSubmenu(Some(&edit));
        bar.addItem(&holder);
        NSApplication::sharedApplication(mtm).setMainMenu(Some(&bar));
    }

    /// Lists all files and follows changes, from the start.
    fn watch(&self) {
        let s = self.ivars();
        s.ready.set(false);
        // The old one stops when it is replaced, and may still fill its own list until then.
        let index = Shared::default();
        s.index.replace(index.clone());
        s.watching.replace(None);
        match Rules::new(&s.config.borrow()) {
            Ok(rules) => {
                let current = index.clone();
                let handle = watch::start(rules, index, move |problem| {
                    let from = current.clone();
                    DispatchQueue::main().exec_async(move || {
                        with_app(|a| a.files_changed(&from, problem));
                    });
                });
                s.watching.replace(Some(handle));
            }
            Err(e) => self.report(&format!("{e:#}")),
        }
    }

    /// Applies changes to the settings file.
    fn tick(&self) {
        let s = self.ivars();
        let time = config_time();
        if time == s.config_time.replace(time) {
            return;
        }
        match Config::load() {
            Ok(new) => {
                let old = s.config.replace(new.clone());
                if old.hotkey != new.hotkey
                    && let Err(e) = self.register_hotkey() {
                        self.report(&format!("The hotkey does not work: {e:#}"));
                    }
                if old.tree != new.tree {
                    self.set_tree(new.tree);
                }
                if (&old.folders, &old.skip, old.hidden) != (&new.folders, &new.skip, new.hidden) {
                    self.watch();
                }
            }
            Err(e) => self.report(&format!("Settings not changed: {e:#}")),
        }
        if self.settings().visible() {
            self.settings().refresh();
        }
    }

    fn release_hotkey(&self) {
        if let (Some(k), Some(m)) = (self.ivars().hotkey.take(), self.ivars().hotkeys.get()) {
            let _ = m.unregister(k);
        }
    }

    fn register_hotkey(&self) -> Result<()> {
        let s = self.ivars();
        self.release_hotkey();
        let name = s.config.borrow().hotkey.clone();
        let key: HotKey = name.parse().with_context(|| format!("{name:?} is not a hotkey"))?;
        if s.hotkeys.get().is_none() {
            let _ = s.hotkeys.set(GlobalHotKeyManager::new()?);
        }
        s.hotkeys.get().expect("just set").register(key).with_context(|| format!("another app may be using {name}"))?;
        s.hotkey.set(Some(key));
        // Carbon calls this on the main thread, where APP lives.
        GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
            if e.state() == HotKeyState::Pressed {
                with_app(|a| if a.ui().panel.isVisible() { a.hide() } else { a.show() });
            }
        }));
        Ok(())
    }

    fn files_changed(&self, from: &Shared, problem: Option<String>) {
        let s = self.ivars();
        if !Arc::ptr_eq(from, &s.index.borrow()) {
            return;
        }
        let first = !s.ready.replace(true);
        if let Some(p) = problem {
            self.report(&p);
        }
        // Searching contents again on every change would keep the disk busy.
        if self.ui().panel.isVisible() && (first || s.mode.get() != Mode::Contents) {
            self.search();
        }
    }

    // ---- PDFs and images ----

    /// Progress as text, while PDFs and images are being read.
    fn reading(&self) -> Option<String> {
        self.ivars().reading.borrow().as_ref().map(|r| format!("Reading PDFs and images: {} of {}", r.done, r.total))
    }

    fn stop_reading(&self) {
        if let Some(r) = &*self.ivars().reading.borrow() {
            r.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Reads the PDFs and images that pass the filters in `query`, or stops reading.
    fn read_documents(&self, query: &str) {
        let s = self.ivars();
        if s.reading.borrow().is_some() {
            self.stop_reading();
            return self.ui().set_status("Stopping after the files that are open now…");
        }
        if !s.ready.get() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        s.reading.replace(Some(Reading { stop: stop.clone(), done: 0, total: 0 }));
        let (q, index) = (Query::parse(query), s.index.borrow().clone());
        let rules = Rules::new(&s.config.borrow());
        let tell = |done: usize, total: usize| {
            DispatchQueue::main().exec_async(move || {
                with_app(|a| a.read_so_far(done, total));
            });
        };
        std::thread::spawn(move || {
            let work = || -> Result<String> {
                let mut library = Library::open()?;
                let rules = rules?;
                library.prune(|f| rules.covers(f))?;
                let files = library.unread(&documents::candidates(&index.read().unwrap(), &q));
                tell(0, files.len());
                let last = std::sync::Mutex::new(Instant::now());
                let failed = documents::read(&files, &stop, |n| {
                    let mut last = last.lock().unwrap();
                    if last.elapsed() > Duration::from_millis(700) {
                        *last = Instant::now();
                        tell(n, files.len());
                    }
                })?;
                Ok(match failed {
                    0 => String::new(),
                    n => format!("{n} files could not be read, for example because they need a password."),
                })
            };
            let end = work().unwrap_or_else(|e| format!("Not read: {e:#}"));
            DispatchQueue::main().exec_async(move || {
                with_app(|a| a.finished_reading(&end));
            });
        });
        self.search();
    }

    fn read_so_far(&self, done: usize, total: usize) {
        if let Some(r) = &mut *self.ivars().reading.borrow_mut() {
            (r.done, r.total) = (done, total);
        }
        self.documents_changed();
    }

    fn finished_reading(&self, message: &str) {
        self.ivars().reading.replace(None);
        self.documents_changed();
        if self.settings().visible() {
            self.settings().note(message);
        } else if !message.is_empty() {
            self.report(message);
        }
    }

    fn documents_changed(&self) {
        if self.ui().panel.isVisible() && self.ivars().mode.get() == Mode::Documents {
            self.search();
        }
        if self.settings().visible() {
            self.settings().refresh();
        }
    }

    // ---- window ----

    fn show(&self) {
        let ui = self.ui();
        let mouse = NSEvent::mouseLocation();
        let screens = NSScreen::screens(self.mtm());
        let screen = screens.iter().find(|s| {
            let f = s.frame();
            mouse.x >= f.origin.x && mouse.x < f.origin.x + f.size.width && mouse.y >= f.origin.y && mouse.y <= f.origin.y + f.size.height
        });
        if let Some(f) = screen.or_else(|| NSScreen::mainScreen(self.mtm())).map(|s| s.visibleFrame()) {
            let x = f.origin.x + (f.size.width - ui::W) / 2.0;
            let y = f.origin.y + (f.size.height - ui::H) * 0.6;
            ui.panel.setFrameOrigin(NSPoint::new(x, y));
        }
        ui.panel.makeKeyAndOrderFront(None);
        // The last search stays, selected, so that typing replaces it.
        unsafe { ui.search.selectText(None) };
        self.ivars().moved.set(false);
        self.search();
    }

    fn hide(&self) {
        self.ivars().worker.cancel();
        self.ui().panel.orderOut(None);
    }

    fn set_mode(&self, mode: Mode) {
        let s = self.ivars();
        s.mode.set(mode);
        s.moved.set(false);
        self.ui().set_mode(mode);
        s.results.borrow_mut().clear();
        self.arrange();
        self.search();
    }

    fn set_tree(&self, on: bool) {
        let s = self.ivars();
        s.tree.set(on);
        // Stays on the same file.
        s.moved.set(true);
        self.ui().set_tree(on);
        self.arrange();
        // The bottom line is different while browsing.
        self.search();
    }

    fn typed_text(&self) -> String {
        self.ui().search.stringValue().to_string()
    }

    fn search(&self) {
        let (s, ui) = (self.ivars(), self.ui());
        if !s.ready.get() {
            return ui.set_status("Reading the list of your files…");
        }
        if s.mode.get() == Mode::Contents {
            ui.set_status("Searching…");
        }
        s.worker.search(self.typed_text(), s.mode.get(), s.index.borrow().clone(), s.config.borrow().max_file_mb << 20);
    }

    fn show_results(&self, id: u64, r: Results) {
        let s = self.ivars();
        if !s.worker.is_latest(id) {
            return;
        }
        let q = Query::parse(&self.typed_text());
        let mode = s.mode.get();
        let count = match (r.total, r.partial) {
            (n, true) => format!("the first {n} files"),
            (1, _) => "1 result".into(),
            (n, _) => format!("{n} results"),
        };
        let short = q.text.chars().count() < 2 && q.regex.is_none();
        self.ui().set_status(&match r.total {
            _ if r.problem.is_some() => r.problem.unwrap_or_default(),
            _ if q.broken => "This regular expression is not finished.".into(),
            _ if r.busy => format!("Searching… {count}"),
            n if mode == Mode::Documents => {
                let found = if short { String::new() } else if n == 0 { "Nothing found   ·   ".into() } else { format!("{count}   ·   ") };
                match self.reading() {
                    Some(p) => format!("{found}{p}   ⌘R stop"),
                    None if r.unread > 0 => format!("{found}{} PDFs and images are not read yet   ⌘R read them", r.unread),
                    None if short => "Everything is read. Type at least two letters to search.".into(),
                    None => format!("{found}{KEYS}"),
                }
            }
            0 if mode == Mode::Contents && short => "Type at least two letters to search inside files.".into(),
            0 => "Nothing found.   ⇥ where to search".into(),
            _ if self.browsing() => format!("→ open folder   ← close folder   {KEYS}"),
            _ => format!("{count}   ·   {KEYS}"),
        });
        s.results.replace(r.hits);
        self.arrange();
        if mode == Mode::Documents && s.rows.borrow().is_empty() {
            let text = if r.unread > 0 && self.reading().is_none() { UNREAD } else { "" };
            self.ui().show_text(text, false, vec![], 0);
        }
    }

    /// Whether the tree shows all folders, and not only those with results.
    fn browsing(&self) -> bool {
        let s = self.ivars();
        s.tree.get() && s.mode.get() == Mode::Names && self.typed_text().trim().is_empty()
    }

    /// Turns the results into rows.
    fn arrange(&self) {
        let s = self.ivars();
        let rows = if self.browsing() {
            let index = s.index.borrow().clone();
            let roots = Rules::new(&s.config.borrow()).map(|r| r.roots).unwrap_or_default();
            tree::browse(&index.read().unwrap(), &roots, &s.opened.borrow())
        } else if s.tree.get() {
            tree::of_hits(&s.results.borrow(), &s.closed.borrow())
        } else {
            tree::list(&s.results.borrow())
        };
        // Results often arrive again unchanged.
        if *s.rows.borrow() == rows {
            return;
        }
        let old = s.moved.get().then(|| self.row(self.selected())).flatten().map(|h| h.path);
        // In a tree, the best result is not the first row.
        let wanted = old.or_else(|| s.results.borrow().first().map(|h| h.path.clone()));
        let at = wanted.and_then(|w| rows.iter().position(|r| r.hit.path == w)).unwrap_or(0);
        let any = !rows.is_empty();
        s.rows.replace(rows);
        self.ui().table.reloadData();
        if any {
            self.select(at);
        }
        // Another file can be in the same row.
        self.preview_soon();
    }

    /// Opens or closes a folder in the tree.
    fn toggle(&self, row: usize) {
        let s = self.ivars();
        let Some((path, open)) = s.rows.borrow().get(row).and_then(|r| Some((r.hit.path.clone(), r.open?))) else { return };
        self.select(row);
        s.moved.set(true);
        // One set holds the open folders, the other the closed ones.
        let browsing = self.browsing();
        let set = if browsing { &s.opened } else { &s.closed };
        if browsing == open {
            set.borrow_mut().remove(&path);
        } else {
            set.borrow_mut().insert(path);
        }
        self.arrange();
    }

    /// Right opens a folder or goes into it. Left closes it or goes to the one around it.
    fn step(&self, into: bool) {
        let Some(at) = self.selected() else { return };
        let (open, up) = {
            let rows = self.ivars().rows.borrow();
            let Some(r) = rows.get(at) else { return };
            (r.open, rows[..at].iter().rposition(|p| p.depth < r.depth))
        };
        match (into, open, up) {
            (true, Some(false), _) | (false, Some(true), _) => self.toggle(at),
            (true, Some(true), _) => self.move_by(1),
            (false, _, Some(up)) => {
                self.ivars().moved.set(true);
                self.select(up);
            }
            _ => {}
        }
    }

    fn select(&self, row: usize) {
        let t = &self.ui().table;
        t.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row), false);
        t.scrollRowToVisible(row as isize);
    }

    fn selected(&self) -> Option<usize> {
        usize::try_from(self.ui().table.selectedRow()).ok()
    }

    fn row(&self, row: Option<usize>) -> Option<Hit> {
        self.ivars().rows.borrow().get(row?).map(|r| r.hit.clone())
    }

    fn move_by(&self, delta: isize) {
        let len = self.ivars().rows.borrow().len() as isize;
        if len > 0 {
            let at = self.selected().map_or(0, |r| r as isize + delta);
            self.ivars().moved.set(true);
            self.select(at.clamp(0, len - 1) as usize);
        }
    }

    // ---- preview ----

    /// Waits a moment, so that holding an arrow key does not open every file on the way.
    fn preview_soon(&self) {
        unsafe { NSObject::cancelPreviousPerformRequestsWithTarget_selector_object(self, sel!(preview:), None) };
        self.later(sel!(preview:), 0.07);
    }

    fn preview(&self) {
        let ui = self.ui();
        let Some(h) = self.row(self.selected()) else {
            ui.set_info("");
            return ui.show_text("", false, vec![], 0);
        };
        let Ok(info) = std::fs::symlink_metadata(&h.path) else {
            ui.set_info("");
            return ui.show_text("This file is gone.", false, vec![], 0);
        };
        let time = info.modified().ok().map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%b %-d, %Y, %H:%M").to_string());
        let size = info.is_file().then(|| size(info.len()));
        // For contents, the row shows the line, so the folder goes here.
        let place = h.line.map(|n| format!("line {n}")).or(h.page.map(|n| format!("page {n}")));
        let parts = match h.text {
            Some(_) => [place, h.path.rsplit_once('/').map(|p| config::short(p.0))],
            None => [time, size],
        };
        ui.set_info(&parts.into_iter().flatten().collect::<Vec<_>>().join("  ·  "));

        let ext = h.path.rsplit_once('.').map_or("", |(_, e)| e).to_lowercase();
        let code = !["txt", "md", "text", "markdown"].contains(&ext.as_str());
        if h.folder {
            return ui.show_text(&listing(&h.path), false, vec![], 0);
        }
        if contents::in_cloud(&info) {
            return ui.show_text("This file is only in the cloud. Open it to download it.", false, vec![], 0);
        }
        let text = match h.line {
            Some(n) => contents::excerpt(&h.path, n, self.ivars().config.borrow().max_file_mb << 20),
            None if contents::binary(&ext) || ["svg", "rtf"].contains(&ext.as_str()) => None,
            None => contents::excerpt(&h.path, 1, PREVIEW),
        };
        match text {
            Some((text, first)) => {
                let q = Query::parse(&self.typed_text());
                let marks = h.line.and_then(|_| Matcher::new(&q)).map(|m| m.ranges(&text)).unwrap_or_default();
                ui.show_text(&text, code, marks, h.line.map_or(0, |n| n.saturating_sub(first)));
            }
            None => {
                // Videos and large documents take a moment. Until then, the old preview would mislead.
                ui.show_text("", false, vec![], 0);
                ui::draw(h.path, h.page);
            }
        }
    }

    fn show_picture(&self, path: &str, image: Option<&NSImage>) {
        // The selection may have moved on.
        if self.row(self.selected()).is_some_and(|h| h.path == path) {
            self.ui().show_image(path, image);
        }
    }

    // ---- keys and actions ----

    /// Handles a key in the window. Returns false to let macOS handle it.
    fn key_down(&self, e: &NSEvent) -> bool {
        // An input method that is composing text needs Return, Escape and the arrows.
        if let Some(editor) = self.ui().search.currentEditor().and_then(|e| e.downcast::<NSTextView>().ok())
            && NSTextInputClient::hasMarkedText(&*editor) {
                return false;
            }
        let flags = e.modifierFlags();
        let cmd = flags.contains(NSEventModifierFlags::Command);
        let shift = flags.contains(NSEventModifierFlags::Shift);
        let ctrl = flags.contains(NSEventModifierFlags::Control);
        let chars = e.charactersIgnoringModifiers().map(|c| c.to_string().to_lowercase()).unwrap_or_default();
        match e.keyCode() {
            53 => self.hide(),
            36 | 76 if cmd => self.reveal(),
            36 | 76 => self.open(self.selected()),
            48 => {
                let step = if shift { 2 } else { 1 };
                self.set_mode(Mode::ALL[(self.ivars().mode.get() as usize + step) % 3]);
            }
            // With ⌥ or ⌘, they still move in the text.
            123 | 124 if self.ivars().tree.get() && !cmd && !shift && !flags.contains(NSEventModifierFlags::Option) => self.step(e.keyCode() == 124),
            125 if !cmd => self.move_by(1),
            126 if !cmd => self.move_by(-1),
            121 => self.move_by(9),
            116 => self.move_by(-9),
            _ if ctrl && chars == "n" => self.move_by(1),
            _ if ctrl && chars == "p" => self.move_by(-1),
            _ if cmd => {
                let app = NSApplication::sharedApplication(self.mtm());
                let edit = |action: Sel| unsafe { app.sendAction_to_from(action, None, None) };
                match chars.as_str() {
                    "o" => self.reveal(),
                    "c" => self.copy(shift),
                    "t" => self.set_tree(!self.ivars().tree.get()),
                    "r" if self.ivars().mode.get() == Mode::Documents => self.read_documents(&self.typed_text()),
                    "," => self.settings().show(),
                    // An accessory app has no Edit menu to provide these.
                    "v" => drop(edit(sel!(paste:))),
                    "x" => drop(edit(sel!(cut:))),
                    "a" => drop(edit(sel!(selectAll:))),
                    "z" => drop(edit(if shift { sel!(redo:) } else { sel!(undo:) })),
                    d if d.len() == 1 && ("1"..="9").contains(&d) => self.open(d.parse::<usize>().ok().map(|n| n - 1)),
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }

    fn url(&self, row: Option<usize>) -> Option<Retained<NSURL>> {
        let h = self.row(row)?;
        if std::fs::symlink_metadata(&h.path).is_err() {
            self.ui().set_status("This file is gone.");
            return None;
        }
        Some(NSURL::fileURLWithPath(&NSString::from_str(&h.path)))
    }

    fn open(&self, row: Option<usize>) {
        let Some(url) = self.url(row) else { return };
        if NSWorkspace::sharedWorkspace().openURL(&url) {
            self.hide();
        } else {
            self.ui().set_status("No app opens this file. Press ⌘O to show it in Finder.");
        }
    }

    fn reveal(&self) {
        let Some(url) = self.url(self.selected()) else { return };
        self.hide();
        NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
    }

    fn copy(&self, path: bool) {
        let (Some(h), Some(url)) = (self.row(self.selected()), self.url(self.selected())) else { return };
        let board = NSPasteboard::generalPasteboard();
        board.clearContents();
        let item: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
            if path { ProtocolObject::from_retained(NSString::from_str(&h.path)) } else { ProtocolObject::from_retained(url) };
        let ok = board.writeObjects(&NSArray::from_retained_slice(&[item]));
        self.ui().set_status(match (ok, path) {
            (false, _) => "macOS did not accept the copy.",
            (_, true) => "Copied the path.",
            _ => "Copied the file. Paste it in Finder or a message.",
        });
    }

    // ---- menu bar ----

    fn fill_menu(&self, menu: &NSMenu) {
        menu.removeAllItems();
        let add = |title: &str, action: Sel| {
            let item = unsafe { menu.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), Some(action), ns_string!("")) };
            unsafe { item.setTarget(Some(self)) };
            item
        };
        add("Search Files…", sel!(menuShow:));
        if !has_access() {
            add("Allow Full Disk Access…", sel!(menuAccess:));
        }
        menu.addItem(&NSMenuItem::separatorItem(self.mtm()));
        add("Read All Files Again", sel!(menuRebuild:));
        add("Settings…", sel!(menuSettings:));
        add("Launch at Login", sel!(menuLogin:)).setState(if login::enabled() { NSControlStateValueOn } else { NSControlStateValueOff });
        add("Quit Fnd", sel!(menuQuit:));
    }

    fn icon(&self, name: &str, text: &str) {
        if let Some(b) = self.ivars().status_item.get().and_then(|b| b.button(self.mtm())) {
            b.setImage(ui::symbol(name, text).as_deref());
            b.setToolTip(Some(&NSString::from_str(text)));
        }
    }

    fn later(&self, action: Sel, delay: f64) {
        unsafe { self.performSelector_withObject_afterDelay(action, None, delay) };
    }

    /// Shows a problem while the window may be closed.
    fn report(&self, message: &str) {
        self.ui().set_status(message);
        eprintln!("fnd: {message}");
        self.icon("exclamationmark.triangle", message);
    }

    // ---- development ----

    /// FND_SNAPSHOT=file.png saves a picture of the window and quits. FND_QUERY is typed first,
    /// then FND_KEYS, as key codes or `code+letter` for Command: `48,125` is Tab and Down.
    /// FND_TAB=1 shows that tab of the settings instead, after using the controls in FND_SET.
    /// With FND_POSE=light or dark, the window is shown for a moment and captured as macOS draws it.
    #[cfg(debug_assertions)]
    fn snapshot_keys(&self) {
        let ui = self.ui();
        if let Ok(look) = std::env::var("FND_POSE") {
            let name = unsafe { if look == "light" { NSAppearanceNameAqua } else { NSAppearanceNameDarkAqua } };
            NSApplication::sharedApplication(self.mtm()).setAppearance(NSAppearance::appearanceNamed(name).as_deref());
            let settings = std::env::var_os("FND_TAB").is_some();
            let view = if settings { self.settings().window().contentView().unwrap() } else { ui.panel.contentView().unwrap() };
            let back = NSBox::initWithFrame(NSBox::alloc(self.mtm()), view.bounds());
            back.setBoxType(NSBoxType::Custom);
            back.setBorderWidth(0.0);
            back.setFillColor(&NSColor::windowBackgroundColor());
            view.addSubview_positioned_relativeTo(&back, NSWindowOrderingMode::Below, None);
            if !settings {
                ui.panel.center();
                ui.panel.makeKeyAndOrderFront(None);
            }
        }
        ui.search.setStringValue(&NSString::from_str(&std::env::var("FND_QUERY").unwrap_or_default()));
        self.search();
        if let Ok(tab) = std::env::var("FND_TAB") {
            self.settings().select_tab(tab.parse().unwrap());
            self.settings().simulate(&std::env::var("FND_SET").unwrap_or_default());
            if std::env::var_os("FND_POSE").is_some() {
                self.settings().show();
            }
        }
        for k in std::env::var("FND_KEYS").unwrap_or_default().split(',').filter(|k| !k.is_empty()) {
            let digits = k.trim_end_matches(|c: char| c.is_alphabetic());
            let letter = NSString::from_str(&k[digits.len()..]);
            let flags = if letter.is_empty() { NSEventModifierFlags::empty() } else { NSEventModifierFlags::Command };
            let e = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                NSEventType::KeyDown, NSPoint::ZERO, flags, 0.0, 0, None, &letter, &letter, false, digits.parse().unwrap(),
            ).unwrap();
            // Results arrive from another thread, so let the app run in between.
            NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.8));
            eprintln!("key {k}: handled {}", self.key_down(&e));
        }
        self.later(sel!(capture:), 2.0);
    }

    #[cfg(debug_assertions)]
    fn capture(&self) {
        let (path, panel) = (std::env::var("FND_SNAPSHOT").unwrap(), if std::env::var_os("FND_TAB").is_some() { self.settings().window() } else { &*self.ui().panel });
        let view = panel.contentView().unwrap();
        let rep = if std::env::var_os("FND_POSE").is_some() {
            window_image(panel)
        } else {
            view.layoutSubtreeIfNeeded();
            let rep = view.bitmapImageRepForCachingDisplayInRect(view.bounds()).unwrap();
            view.cacheDisplayInRect_toBitmapImageRep(view.bounds(), &rep);
            rep
        };
        let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }.unwrap();
        std::fs::write(path, png.to_vec()).unwrap();
        std::process::exit(0);
    }
}

/// The names in a folder, for its preview.
fn listing(path: &str) -> String {
    let Ok(dir) = std::fs::read_dir(path) else { return "Fnd may not look into this folder.".into() };
    let mut names: Vec<String> = dir.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| !n.starts_with('.')).collect();
    if names.is_empty() {
        return "This folder is empty.".into();
    }
    names.sort_by_key(|n| n.to_lowercase());
    let more = names.len().saturating_sub(500);
    names.truncate(500);
    if more > 0 {
        names.push(format!("… and {more} more"));
    }
    names.join("\n")
}

fn size(bytes: u64) -> String {
    let (mut n, mut unit) = (bytes as f64, "bytes");
    for u in ["KB", "MB", "GB", "TB"] {
        if n < 1000.0 {
            break;
        }
        (n, unit) = (n / 1000.0, u);
    }
    if n < 10.0 && unit != "bytes" { format!("{n:.1} {unit}") } else { format!("{n:.0} {unit}") }
}

/// The window as macOS shows it. An app may capture its own windows without permission.
#[cfg(debug_assertions)]
fn window_image(w: &NSWindow) -> Retained<NSBitmapImageRep> {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCreateImage(bounds: NSRect, list: u32, window: u32, options: u32) -> *mut AnyObject;
    }
    // CGRectNull means the window's own bounds; 8 is "including this window", 1 leaves out the shadow.
    let null = NSRect::new(NSPoint::new(f64::INFINITY, f64::INFINITY), NSSize::ZERO);
    unsafe {
        let image = CGWindowListCreateImage(null, 8, w.windowNumber() as u32, 1);
        assert!(!image.is_null(), "macOS gave no image");
        msg_send![<NSBitmapImageRep as objc2::AnyThread>::alloc(), initWithCGImage: image.cast::<CGImage>()]
    }
}

/// Only the type's name, for the call above.
#[cfg(debug_assertions)]
#[repr(C)]
struct CGImage([u8; 0]);

#[cfg(debug_assertions)]
unsafe impl objc2::RefEncode for CGImage {
    const ENCODING_REF: objc2::Encoding = objc2::Encoding::Pointer(&objc2::Encoding::Struct("CGImage", &[]));
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes_are_short() {
        assert_eq!([0, 999, 1500, 25_000, 3_000_000_000].map(super::size), ["0 bytes", "999 bytes", "1.5 KB", "25 KB", "3.0 GB"]);
    }
}
