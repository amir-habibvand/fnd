//! The settings window. Every control edits the settings file right away, so the window,
//! the file and the `fnd` command always agree.
use super::{ui, with_app};
use crate::{
    config::{self, Config},
    documents, login, skill,
};
use anyhow::{Context, Result};
use block2::RcBlock;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    cell::{OnceCell, RefCell},
    ptr::NonNull,
};

const W: f64 = 640.0;
const H: f64 = 560.0;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Folders,
    Skip,
}

impl Kind {
    /// The name is also that of the setting.
    const ALL: [(&str, Kind); 2] = [("folders", Kind::Folders), ("skip", Kind::Skip)];

    fn name(self) -> &'static str {
        Self::ALL.iter().find(|k| k.1 == self).unwrap().0
    }

    fn of(self, c: &Config) -> &Vec<String> {
        match self {
            Kind::Folders => &c.folders,
            Kind::Skip => &c.skip,
        }
    }
}

struct List {
    kind: Kind,
    table: Retained<NSTableView>,
    rows: Vec<String>,
}

pub struct Ivars {
    window: OnceCell<Retained<NSWindow>>,
    tabs: OnceCell<Retained<NSTabView>>,
    status: OnceCell<Retained<NSTextField>>,
    controls: RefCell<Vec<(String, Retained<NSControl>)>>,
    lists: RefCell<Vec<List>>,
    /// The hotkey setting that is waiting for a key press, and its event monitor.
    recording: RefCell<Option<(String, Retained<AnyObject>)>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Settings does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FndSettings"]
    #[ivars = Ivars]
    pub struct Settings;

    unsafe impl NSObjectProtocol for Settings {}

    unsafe impl NSControlTextEditingDelegate for Settings {}

    unsafe impl NSWindowDelegate for Settings {
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, w: &NSWindow) -> bool {
            // Ends editing, which saves the field that is being typed in.
            w.makeFirstResponder(None);
            self.stop_recording();
            true
        }
    }

    unsafe impl NSTableViewDataSource for Settings {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn row_count(&self, t: &NSTableView) -> isize {
            self.ivars().lists.borrow().iter().find(|l| std::ptr::eq(&*l.table, t)).map_or(0, |l| l.rows.len() as isize)
        }
    }

    unsafe impl NSTableViewDelegate for Settings {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn row_view(&self, t: &NSTableView, _c: Option<&NSTableColumn>, row: isize) -> Option<Retained<NSView>> {
            self.row(t, row as usize)
        }
    }

    impl Settings {
        #[unsafe(method(changed:))]
        fn changed_(&self, sender: &NSControl) {
            let Some(key) = sender.identifier() else { return };
            let done = self.change(&key.to_string(), sender);
            self.finish(done);
        }

        #[unsafe(method(pressed:))]
        fn pressed_(&self, sender: &NSControl) {
            let Some(command) = sender.identifier() else { return };
            let done = self.press(&command.to_string());
            self.finish(done);
        }
    }
);

impl Settings {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            window: OnceCell::new(),
            tabs: OnceCell::new(),
            status: OnceCell::new(),
            controls: RefCell::default(),
            lists: RefCell::default(),
            recording: RefCell::default(),
        });
        unsafe { msg_send![super(this), init] }
    }

    pub fn visible(&self) -> bool {
        self.ivars().window.get().is_some_and(|w| w.isVisible())
    }

    pub fn window(&self) -> &NSWindow {
        self.ivars().window.get_or_init(|| self.build())
    }

    pub fn show(&self) {
        let w = self.window();
        if !w.isVisible() {
            w.center();
            self.note("");
        }
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        w.makeKeyAndOrderFront(None);
        self.refresh();
    }

    #[cfg(debug_assertions)]
    pub fn select_tab(&self, n: isize) {
        self.window();
        self.ivars().tabs.get().unwrap().selectTabViewItemAtIndex(n);
        self.refresh();
    }

    /// Uses controls like a person would: `hidden` clicks and `max_file_mb=9` types.
    /// `hotkey=8` presses the recorder and then Control with key code 8.
    #[cfg(debug_assertions)]
    pub fn simulate(&self, steps: &str) {
        for step in steps.split_whitespace() {
            let (key, value) = step.split_once('=').unwrap_or((step, ""));
            let control = self.ivars().controls.borrow().iter().find(|c| c.0 == key).expect("a control").1.clone();
            if let Some(b) = control.downcast_ref::<NSButton>() {
                unsafe { b.performClick(None) };
                if let Ok(code) = value.parse() {
                    let e = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                        NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::Control, 0.0, 0, None, ns_string!(""), ns_string!(""), false, code,
                    );
                    self.recorded(&e.unwrap());
                }
            } else {
                control.setStringValue(&NSString::from_str(value));
                unsafe { control.sendAction_to(control.action(), control.target().as_deref()) };
            }
            eprintln!("{step}: {}", self.ivars().status.get().unwrap().stringValue());
        }
    }

    pub fn note(&self, text: &str) {
        if let Some(s) = self.ivars().status.get() {
            s.setStringValue(&NSString::from_str(text));
            s.setToolTip(Some(&NSString::from_str(text)));
        }
    }

    fn finish(&self, done: Result<&str>) {
        match done {
            Ok(m) => self.note(m),
            Err(e) => self.note(&format!("Not changed: {e:#}")),
        }
        self.refresh();
    }

    fn row(&self, t: &NSTableView, n: usize) -> Option<Retained<NSView>> {
        let lists = self.ivars().lists.borrow();
        let text = lists.iter().find(|l| std::ptr::eq(&*l.table, t))?.rows.get(n)?;
        let l = NSTextField::labelWithString(&NSString::from_str(text), self.mtm());
        l.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        Some(l.into_super().into_super())
    }

    // ---- values ----

    /// Shows the current values, except in a field that is being edited.
    pub fn refresh(&self) {
        let s = self.ivars();
        let config = match Config::load() {
            Ok(c) => c,
            Err(e) => return self.note(&format!("{e:#}")),
        };
        for (key, c) in s.controls.borrow().iter() {
            let state = |on: bool| {
                if let Some(b) = c.downcast_ref::<NSButton>() {
                    b.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
                }
            };
            match key.as_str() {
                "login" => state(login::enabled()),
                "access-state" => c.setStringValue(if super::has_access() {
                    ns_string!("Fnd may search all your folders.")
                } else {
                    ns_string!("Fnd does not have Full Disk Access, so some folders may be missing.")
                }),
                "skill" => c.setStringValue(if skill::installed() { ns_string!("The skill is installed.") } else { ns_string!("The skill is not installed.") }),
                "documents-state" => c.setStringValue(&NSString::from_str(&documents_state())),
                "hotkey" => {
                    let Some(b) = c.downcast_ref::<NSButton>() else { continue };
                    let waiting = s.recording.borrow().is_some();
                    let text = if waiting { "Press keys, or Esc".into() } else { pretty(&config.hotkey) };
                    b.setTitle(&NSString::from_str(&text));
                }
                _ => {
                    let Ok(v) = config::get(&config, key) else { continue };
                    if let Some(on) = v.as_bool() {
                        state(on);
                    } else if c.currentEditor().is_none() {
                        c.setStringValue(&NSString::from_str(&current(&config, key)));
                    }
                }
            }
        }
        let mut tables = vec![];
        for l in s.lists.borrow_mut().iter_mut() {
            let rows = l.kind.of(&config);
            if *rows != l.rows {
                l.rows = rows.clone();
                tables.push(l.table.clone());
            }
        }
        // The table asks for its rows again, so the list must not be borrowed here.
        tables.iter().for_each(|t| t.reloadData());
    }

    fn change(&self, key: &str, sender: &NSControl) -> Result<&'static str> {
        let on = sender.downcast_ref::<NSButton>().map(|b| b.state() == NSControlStateValueOn);
        let value = on.map_or_else(|| sender.stringValue().to_string().trim().to_owned(), |on| on.to_string());
        match key {
            "login" => login::set(on == Some(true))?,
            // Leaving a field also ends up here, without a change.
            _ if current(&Config::load()?, key) == value => return Ok(""),
            _ => config::set(key, &[value])?,
        }
        Ok("Saved.")
    }

    // ---- buttons ----

    fn press(&self, command: &str) -> Result<&'static str> {
        let (name, arg) = command.split_once(':').unwrap_or((command, ""));
        if let Some((_, kind)) = Kind::ALL.iter().find(|k| k.0 == arg) {
            return self.edit_list(name, *kind);
        }
        match name {
            "record" => self.record(arg),
            "skill-install" => return skill::install(None, false).map(|_| "Installed. It is updated together with Fnd."),
            "skill-remove" => return skill::remove(None).map(|_| "Removed."),
            "access" => super::open_access(),
            "config" => super::open_settings_file()?,
            "read" => {
                if with_app(|a| a.reading()).flatten().is_some() {
                    return Ok("Fnd is already reading.");
                }
                with_app(|a| a.read_documents(""));
                return Ok("Reading… You can close this window.");
            }
            "stop" => {
                if with_app(|a| a.reading()).flatten().is_none() {
                    return Ok("Nothing is being read.");
                }
                with_app(|a| a.stop_reading());
                return Ok("Stopping after the files that are open now…");
            }
            "reset" => {
                let detail = "The hotkey and the lists of folders go back to the defaults. Your current file is saved as config.toml.old.";
                if form(self.mtm(), "Restore the default settings?", detail, "Restore", &[]).is_some() {
                    config::reset()?;
                    return Ok("The default settings are back.");
                }
            }
            "forget" => {
                let detail = "Fnd deletes the text it read from your PDFs and images. The files themselves stay as they are.";
                if form(self.mtm(), "Forget what was read?", detail, "Forget", &[]).is_some() {
                    with_app(|a| a.stop_reading());
                    documents::forget()?;
                    return Ok("The text of your PDFs and images is deleted.");
                }
            }
            _ => {}
        }
        Ok("")
    }

    fn edit_list(&self, name: &str, kind: Kind) -> Result<&'static str> {
        let mtm = self.mtm();
        let table = self.ivars().lists.borrow().iter().find(|l| l.kind == kind).map(|l| l.table.clone()).context("no such list")?;
        let mut all = kind.of(&Config::load()?).clone();
        let at = match name {
            "add" => None,
            _ => Some(usize::try_from(table.selectedRow()).ok().filter(|n| *n < all.len()).context("select a row first")?),
        };
        if name == "remove" {
            all.remove(at.unwrap());
            config::set(kind.name(), &all)?;
            return Ok("Removed.");
        }
        let new = match kind {
            Kind::Folders => {
                let p = NSOpenPanel::openPanel(mtm);
                p.setCanChooseFiles(false);
                p.setCanChooseDirectories(true);
                p.setMessage(Some(ns_string!("Choose a folder or disk to search.")));
                let Some(path) = chosen(&p) else { return Ok("") };
                config::tilde(&path.to_string_lossy())
            }
            Kind::Skip => {
                let old = at.map(|n| all[n].clone()).unwrap_or_default();
                let detail = "A name such as node_modules leaves out every folder called that. A path such as ~/Movies leaves out only that one.";
                let button = if at.is_some() { "Save" } else { "Add" };
                let Some(v) = form(mtm, "Leave out a folder", detail, button, &[Field::Line("Name or path", &old)]) else { return Ok("") };
                v[0].trim().trim_end_matches('/').to_owned()
            }
        };
        if !all.contains(&new) {
            put(&mut all, at, new);
        }
        config::set(kind.name(), &all)?;
        Ok("Saved.")
    }

    // ---- hotkeys ----

    fn record(&self, key: &str) {
        self.stop_recording();
        // The current hotkey would otherwise catch the key press.
        with_app(|a| a.release_hotkey());
        let handler = RcBlock::new(|e: NonNull<NSEvent>| {
            with_app(|a| a.settings().recorded(unsafe { e.as_ref() }));
            std::ptr::null_mut()
        });
        let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler) };
        self.ivars().recording.replace(monitor.map(|m| (key.to_owned(), m)));
    }

    fn stop_recording(&self) -> Option<String> {
        let (key, monitor) = self.ivars().recording.take()?;
        unsafe { NSEvent::removeMonitor(&monitor) };
        with_app(|a| a.register_hotkey().unwrap_or_else(|e| a.report(&format!("{e:#}"))));
        Some(key)
    }

    fn recorded(&self, e: &NSEvent) {
        const ESC: u16 = 53;
        let flags = e.modifierFlags();
        let mut keys: Vec<&str> = vec![];
        for (flag, name) in [
            (NSEventModifierFlags::Control, "ctrl"),
            (NSEventModifierFlags::Option, "alt"),
            (NSEventModifierFlags::Shift, "shift"),
            (NSEventModifierFlags::Command, "cmd"),
        ] {
            if flags.contains(flag) {
                keys.push(name);
            }
        }
        if e.keyCode() == ESC && keys.is_empty() {
            self.stop_recording();
            return self.finish(Ok(""));
        }
        let Some(name) = key_name(e.keyCode()) else { return self.note("This key cannot be used.") };
        // Without one of these, the hotkey would block normal typing.
        let safe = keys.iter().any(|k| *k != "shift") || (name.len() > 1 && name.starts_with('f'));
        if !safe {
            return self.note("Add ⌃, ⌥ or ⌘ to the key.");
        }
        keys.push(name);
        let hotkey = keys.join("+");
        if let Some(setting) = self.stop_recording() {
            self.finish(config::set(&setting, &[hotkey]).map(|_| "Saved."));
        }
    }

    // ---- layout ----

    fn build(&self) -> Retained<NSWindow> {
        let mtm = self.mtm();
        let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable;
        let w = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), ui::rect(0.0, 0.0, W, H), style, NSBackingStoreType::Buffered, false)
        };
        unsafe { w.setReleasedWhenClosed(false) };
        w.setTitle(ns_string!("Fnd Settings"));
        w.setDelegate(Some(ProtocolObject::from_ref(self)));
        let content = w.contentView().expect("a content view");
        let tabs = NSTabView::initWithFrame(NSTabView::alloc(mtm), ui::rect(12.0, 34.0, W - 24.0, H - 42.0));
        content.addSubview(&tabs);
        let status = ui::label(mtm, ui::rect(18.0, 10.0, W - 36.0, 18.0), 12.0);
        content.addSubview(&status);
        let _ = self.ivars().status.set(status);

        let size = tabs.contentRect().size;
        let page = |title: &str, fill: &dyn Fn(&mut Page)| {
            let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, size));
            let mut p = Page { s: self, view, w: size.width - 32.0, y: size.height - 14.0 };
            fill(&mut p);
            let item = unsafe { NSTabViewItem::initWithIdentifier(NSTabViewItem::alloc(), None) };
            item.setLabel(&NSString::from_str(title));
            item.setView(Some(&p.view));
            tabs.addTabViewItem(&item);
        };
        page("General", &|p| {
            p.hotkey("hotkey", "Open the search window:");
            p.gap();
            p.check("tree", "Show results as a tree of folders");
            p.check("login", "Launch at login");
            p.gap();
            p.state("access-state");
            p.text("With Full Disk Access, macOS does not ask about each folder. Restart Fnd after turning it on.", 1);
            p.buttons(&[("access", "Open System Settings…")]);
            p.gap();
            p.text("AI agents: a skill teaches Claude Code, Codex, Cursor and others to find your files carefully. What an agent reads is sent to the AI service behind it.", 2);
            p.state("skill");
            p.buttons(&[("skill-install", "Install Skill"), ("skill-remove", "Remove Skill")]);
            p.gap();
            p.text("All settings are also in a text file, and can be changed with the fnd command.", 1);
            p.buttons(&[("config", "Open Settings File"), ("reset", "Restore Defaults…")]);
            p.gap();
            p.text(
                &format!(
                    "Fnd {}. Free software under the GNU General Public License, version 3. It comes with absolutely no warranty. You may share and change it under that license.",
                    env!("CARGO_PKG_VERSION")
                ),
                2,
            );
        });
        page("Folders", &|p| {
            p.list(Kind::Folders, "Search in these folders:", 104.0, false);
            p.gap();
            p.list(Kind::Skip, "Leave out these folders:", 104.0, true);
            p.gap();
            p.check("hidden", "Look inside folders whose name starts with a dot");
            p.field("max_file_mb", "Search inside files up to", 60.0, "MB");
        });
        page("PDFs & Images", &|p| {
            p.text("Fnd can find the text in PDFs, scans, photos and screenshots. It reads them only when you ask, because that takes a while. macOS does the reading, on this Mac.", 2);
            p.gap();
            p.state("documents-state");
            p.buttons(&[("read", "Read Now"), ("stop", "Stop"), ("forget", "Forget…")]);
            p.gap();
            p.text("The text is kept in Fnd's folder, so that each file is read only once. Any program that runs as you could open that file. New and changed files are read the next time you ask.", 2);
            p.text("To read only some files, press ⇥ in the search window until PDFs & Images is selected, type a filter such as in:documents, and press ⌘R.", 2);
        });
        let _ = self.ivars().tabs.set(tabs);
        w
    }
}

fn documents_state() -> String {
    if let Some(p) = with_app(|a| a.reading()).flatten() {
        return p;
    }
    match documents::stored() {
        Ok((0, _)) => "Nothing has been read yet.".into(),
        Ok((n, bytes)) => format!("{n} files have been read. Their text takes {}.", super::size(bytes)),
        Err(e) => format!("{e:#}"),
    }
}

struct Page<'a> {
    s: &'a Settings,
    view: Retained<NSView>,
    w: f64,
    /// Where the next control starts, counted from the bottom as AppKit does.
    y: f64,
}

const LEFT: f64 = 16.0;
const LABEL: f64 = 190.0;

impl Page<'_> {
    fn place(&mut self, height: f64) -> f64 {
        self.y -= height;
        self.y
    }

    fn gap(&mut self) {
        self.y -= 10.0;
    }

    fn add(&self, key: &str, c: Retained<NSControl>) {
        c.setIdentifier(Some(&NSString::from_str(key)));
        self.view.addSubview(&c);
        self.s.ivars().controls.borrow_mut().push((key.into(), c));
    }

    fn label(&self, text: &str, y: f64) {
        let l = NSTextField::labelWithString(&NSString::from_str(text), self.s.mtm());
        l.setFrame(ui::rect(LEFT, y, LABEL, 18.0));
        l.setAlignment(NSTextAlignment::Right);
        self.view.addSubview(&l);
    }

    fn text(&mut self, text: &str, lines: usize) {
        let h = lines as f64 * 15.0 + 2.0;
        let y = self.place(h + 6.0);
        let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), self.s.mtm());
        l.setFrame(ui::rect(LEFT, y + 4.0, self.w, h));
        l.setFont(Some(&NSFont::systemFontOfSize(11.5)));
        l.setTextColor(Some(&NSColor::secondaryLabelColor()));
        self.view.addSubview(&l);
    }

    /// A line of text that changes.
    fn state(&mut self, key: &str) {
        let y = self.place(26.0);
        let l = ui::label(self.s.mtm(), ui::rect(LEFT, y + 4.0, self.w, 18.0), 12.5);
        self.add(key, l.into_super());
    }

    fn check(&mut self, key: &str, title: &str) {
        let y = self.place(26.0);
        let b = unsafe { NSButton::checkboxWithTitle_target_action(&NSString::from_str(title), Some(self.s), Some(sel!(changed:)), self.s.mtm()) };
        b.setFrame(ui::rect(LEFT, y + 3.0, self.w, 20.0));
        self.add(key, b.into_super());
    }

    fn named(&self, c: &NSControl, label: &str) {
        c.setAccessibilityLabel(Some(&NSString::from_str(label.trim_end_matches(':'))));
        unsafe {
            c.setTarget(Some(self.s));
            c.setAction(Some(sel!(changed:)));
        }
    }

    fn field(&mut self, key: &str, label: &str, width: f64, unit: &str) {
        let y = self.place(30.0);
        self.label(label, y + 5.0);
        let f = NSTextField::initWithFrame(NSTextField::alloc(self.s.mtm()), ui::rect(LEFT + LABEL + 8.0, y + 3.0, width, 22.0));
        self.named(&f, label);
        if let Some(c) = f.cell() {
            c.setSendsActionOnEndEditing(true);
        }
        if !unit.is_empty() {
            let u = NSTextField::labelWithString(&NSString::from_str(unit), self.s.mtm());
            let x = LEFT + LABEL + 16.0 + width;
            u.setFrame(ui::rect(x, y + 5.0, self.w - x + LEFT, 18.0));
            self.view.addSubview(&u);
        }
        self.add(key, f.into_super());
    }

    fn button(&self, command: &str, title: &str, x: f64, y: f64, width: Option<f64>) -> Retained<NSButton> {
        let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(self.s), Some(sel!(pressed:)), self.s.mtm()) };
        b.sizeToFit();
        b.setFrame(ui::rect(x, y, width.unwrap_or(b.frame().size.width), 28.0));
        b.setIdentifier(Some(&NSString::from_str(command)));
        self.view.addSubview(&b);
        b
    }

    fn buttons(&mut self, all: &[(&str, &str)]) {
        let y = self.place(36.0);
        let mut x = LEFT - 4.0;
        for (command, title) in all {
            x += self.button(command, title, x, y + 4.0, None).frame().size.width + 6.0;
        }
    }

    fn hotkey(&mut self, key: &str, label: &str) {
        let y = self.place(34.0);
        self.label(label, y + 7.0);
        let b = self.button(&format!("record:{key}"), "", LEFT + LABEL + 4.0, y + 2.0, Some(170.0));
        b.setAccessibilityLabel(Some(&NSString::from_str(label.trim_end_matches(':'))));
        self.s.ivars().controls.borrow_mut().push((key.into(), b.into_super()));
    }

    fn list(&mut self, kind: Kind, label: &str, height: f64, edit: bool) {
        let mtm = self.s.mtm();
        let y = self.place(22.0);
        let l = NSTextField::labelWithString(&NSString::from_str(label), mtm);
        l.setFrame(ui::rect(LEFT, y, self.w, 18.0));
        self.view.addSubview(&l);
        let y = self.place(height);
        let frame = ui::rect(LEFT, y, self.w, height);
        let table = NSTableView::initWithFrame(NSTableView::alloc(mtm), frame);
        let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("row"));
        column.setWidth(self.w - 40.0);
        table.addTableColumn(&column);
        table.setHeaderView(None);
        table.setRowHeight(20.0);
        table.setAccessibilityLabel(Some(&NSString::from_str(label.trim_end_matches(':'))));
        table.setIdentifier(Some(&NSString::from_str(&format!("edit:{}", kind.name()))));
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(self.s)));
            table.setDelegate(Some(ProtocolObject::from_ref(self.s)));
            if edit {
                table.setTarget(Some(self.s));
                table.setDoubleAction(Some(sel!(pressed:)));
            }
        }
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        scroll.setDocumentView(Some(&table));
        scroll.setHasVerticalScroller(true);
        scroll.setBorderType(NSBorderType::BezelBorder);
        self.view.addSubview(&scroll);
        self.s.ivars().lists.borrow_mut().push(List { kind, table, rows: vec![] });
        let n = kind.name();
        let (add, remove, change) = (format!("add:{n}"), format!("remove:{n}"), format!("edit:{n}"));
        let mut all = vec![(add.as_str(), "Add…"), (remove.as_str(), "Remove")];
        if edit {
            all.push((change.as_str(), "Edit…"));
        }
        self.buttons(&all);
    }
}

/// A setting as text.
fn current(c: &Config, key: &str) -> String {
    match config::get(c, key) {
        Ok(toml::Value::String(s)) => s,
        Ok(v) => v.to_string(),
        Err(_) => String::new(),
    }
}

fn chosen(p: &NSOpenPanel) -> Option<std::path::PathBuf> {
    if p.runModal() != NSModalResponseOK {
        return None;
    }
    p.URLs().firstObject()?.path().map(|p| p.to_string().into())
}

fn put<T>(list: &mut Vec<T>, at: Option<usize>, new: T) {
    match at.and_then(|n| list.get_mut(n)) {
        Some(old) => *old = new,
        None => list.push(new),
    }
}

/// The physical key's name, as the hotkey settings spell it.
fn key_name(code: u16) -> Option<&'static str> {
    const ROW: [&str; 51] = [
        "a", "s", "d", "f", "h", "g", "z", "x", "c", "v", "", "b", "q", "w", "e", "r", "y", "t", "1", "2", "3", "4", "6", "5", "=", "9", "7",
        "-", "8", "0", "]", "o", "u", "[", "i", "p", "enter", "l", "j", "'", "k", ";", "\\", ",", "/", "n", "m", ".", "tab", "space", "`",
    ];
    let name = match code {
        0..=50 => ROW[code as usize],
        122 => "f1",
        120 => "f2",
        99 => "f3",
        118 => "f4",
        96 => "f5",
        97 => "f6",
        98 => "f7",
        100 => "f8",
        101 => "f9",
        109 => "f10",
        103 => "f11",
        111 => "f12",
        123 => "left",
        124 => "right",
        125 => "down",
        126 => "up",
        _ => "",
    };
    Some(name).filter(|n| !n.is_empty())
}

/// `ctrl+shift+v` as `⌃⇧V`.
pub fn pretty(hotkey: &str) -> String {
    let part = |p: &str| match p.trim().to_lowercase().as_str() {
        "ctrl" | "control" => "⌃".into(),
        "alt" | "option" => "⌥".into(),
        "shift" => "⇧".into(),
        "cmd" | "command" | "super" => "⌘".into(),
        "enter" => "↩".into(),
        "tab" => "⇥".into(),
        "space" => "Space".into(),
        "left" => "←".into(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        k => k.strip_prefix("key").unwrap_or(k).to_uppercase(),
    };
    hotkey.split('+').map(part).collect()
}

pub enum Field<'a> {
    Line(&'a str, &'a str),
}

/// Shows a dialog and returns the value of each field, or `None` if it was cancelled.
pub fn form(mtm: MainThreadMarker, title: &str, detail: &str, button: &str, fields: &[Field]) -> Option<Vec<String>> {
    const WIDTH: f64 = 380.0;
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(detail));
    alert.addButtonWithTitle(&NSString::from_str(button));
    alert.addButtonWithTitle(ns_string!("Cancel"));
    let height = |f: &Field| match f {
        Field::Line(..) => 50.0,
    };
    let mut y: f64 = fields.iter().map(height).sum();
    let view = NSView::initWithFrame(NSView::alloc(mtm), ui::rect(0.0, 0.0, WIDTH, y));
    let mut read: Vec<Box<dyn Fn() -> String>> = vec![];
    let mut first: Option<Retained<NSView>> = None;
    for f in fields {
        let top = y;
        y -= height(f);
        let Field::Line(name, value) = f;
        let l = ui::label(mtm, ui::rect(0.0, top - 18.0, WIDTH, 16.0), 11.0);
        l.setStringValue(&NSString::from_str(name));
        view.addSubview(&l);
        let t = NSTextField::initWithFrame(NSTextField::alloc(mtm), ui::rect(0.0, y + 6.0, WIDTH, 24.0));
        t.setStringValue(&NSString::from_str(value));
        t.setAccessibilityLabel(Some(&NSString::from_str(name)));
        let r = t.clone();
        read.push(Box::new(move || r.stringValue().to_string()));
        let input: Retained<NSView> = t.into_super().into_super();
        view.addSubview(&input);
        first.get_or_insert(input);
    }
    if let Some(f) = &first {
        alert.setAccessoryView(Some(&view));
        alert.window().setInitialFirstResponder(Some(f));
    }
    let ok = alert.runModal() == NSAlertFirstButtonReturn;
    ok.then(|| read.iter().map(|r| r()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use global_hotkey::hotkey::HotKey;

    #[test]
    fn recorded_keys_are_valid_hotkeys() {
        let names: Vec<_> = (0..128).filter_map(key_name).collect();
        assert_eq!(names.len(), 66);
        for n in names {
            assert!(format!("ctrl+{n}").parse::<HotKey>().is_ok(), "{n}");
        }
        assert_eq!(pretty("ctrl+shift+f"), "⌃⇧F");
        assert_eq!(pretty("ctrl+shift+KeyF"), "⌃⇧F");
    }
}
