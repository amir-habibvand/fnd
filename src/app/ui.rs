//! Builds the search window. Behavior lives in mod.rs.
use super::{Delegate, worker::Mode};
use crate::{config, documents, tree::Row};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::{AnyObject, ProtocolObject}, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_quick_look_thumbnailing::{QLThumbnailGenerationRequest, QLThumbnailGenerationRequestRepresentationTypes, QLThumbnailGenerator, QLThumbnailRepresentation};
use std::ops::Range;

pub const W: f64 = 880.0;
pub const H: f64 = 520.0;
const LIST: f64 = 410.0;
const TOP: f64 = 56.0;
const BOTTOM: f64 = 28.0;
pub const ROW: f64 = 42.0;
pub const TREE_ROW: f64 = 24.0;
const MODES: f64 = 268.0;
const INDENT: f64 = 16.0;

define_class!(
    // SAFETY: NSPanel may be subclassed, and this class does not implement Drop.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "FndPanel"]
    pub struct Panel;

    impl Panel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> bool {
            let command = event.modifierFlags().contains(NSEventModifierFlags::Command);
            command && super::with_app(|a| a.key_down(event)).unwrap_or(false) || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if event.r#type() == NSEventType::KeyDown && super::with_app(|a| a.key_down(event)).unwrap_or(false) {
                return;
            }
            unsafe { msg_send![super(self), sendEvent: event] }
        }
    }
);

pub struct Ui {
    pub panel: Retained<Panel>,
    pub search: Retained<NSTextField>,
    pub modes: Retained<NSSegmentedControl>,
    tree: Retained<NSButton>,
    pub table: Retained<NSTableView>,
    text: Retained<NSTextView>,
    text_scroll: Retained<NSScrollView>,
    image: Retained<NSImageView>,
    info: Retained<NSTextField>,
    status: Retained<NSTextField>,
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

pub fn label(mtm: MainThreadMarker, frame: NSRect, size: f64) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(ns_string!(""), mtm);
    l.setFrame(frame);
    l.setFont(Some(&NSFont::systemFontOfSize(size)));
    l.setTextColor(Some(&NSColor::secondaryLabelColor()));
    l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    l
}

pub fn symbol(name: &str, description: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), Some(&NSString::from_str(description)))
}

pub fn build(mtm: MainThreadMarker, app: &Delegate) -> Ui {
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView | NSWindowStyleMask::NonactivatingPanel;
    let panel: Retained<Panel> = unsafe {
        msg_send![Panel::alloc(mtm), initWithContentRect: rect(0.0, 0.0, W, H), styleMask: style, backing: NSBackingStoreType::Buffered, defer: false]
    };
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setTitle(ns_string!("Fnd"));
    panel.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    panel.setTitlebarAppearsTransparent(true);
    panel.setMovableByWindowBackground(true);
    panel.setLevel(NSPopUpMenuWindowLevel);
    panel.setHidesOnDeactivate(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::MoveToActiveSpace | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::Transient,
    );
    panel.setDelegate(Some(ProtocolObject::from_ref(app)));

    let back = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), rect(0.0, 0.0, W, H));
    back.setMaterial(NSVisualEffectMaterial::Popover);
    back.setState(NSVisualEffectState::Active);
    panel.setContentView(Some(&back));

    let search = NSTextField::initWithFrame(NSTextField::alloc(mtm), rect(18.0, H - 44.0, W - MODES - 84.0, 30.0));
    search.setBordered(false);
    search.setDrawsBackground(false);
    search.setFocusRingType(NSFocusRingType::None);
    search.setFont(Some(&NSFont::systemFontOfSize(21.0)));
    if let Some(cell) = search.cell() {
        cell.setScrollable(true);
    }
    unsafe { search.setDelegate(Some(ProtocolObject::from_ref(app))) };
    back.addSubview(&search);

    let labels = NSArray::from_retained_slice(&[NSString::from_str("Names"), NSString::from_str("Contents"), NSString::from_str("PDFs & Images")]);
    let modes = unsafe {
        NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(&labels, NSSegmentSwitchTracking::SelectOne, Some(app), Some(sel!(modeClicked:)), mtm)
    };
    modes.setFrame(rect(W - MODES - 16.0, H - 41.0, MODES, 24.0));
    modes.setRefusesFirstResponder(true);
    modes.setAccessibilityLabel(Some(ns_string!("Where to search")));
    back.addSubview(&modes);
    let tree = NSButton::initWithFrame(NSButton::alloc(mtm), rect(W - MODES - 50.0, H - 42.0, 28.0, 26.0));
    tree.setImage(symbol("list.bullet.indent", "Tree").as_deref());
    tree.setButtonType(NSButtonType::PushOnPushOff);
    tree.setBordered(false);
    tree.setRefusesFirstResponder(true);
    tree.setToolTip(Some(ns_string!("Show as a tree (⌘T)")));
    tree.setAccessibilityLabel(Some(ns_string!("Show as a tree")));
    unsafe {
        tree.setTarget(Some(app));
        tree.setAction(Some(sel!(treeClicked:)));
    }
    back.addSubview(&tree);

    let table = NSTableView::initWithFrame(NSTableView::alloc(mtm), rect(0.0, 0.0, LIST, H - TOP - BOTTOM));
    let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("file"));
    column.setWidth(LIST - 34.0);
    table.addTableColumn(&column);
    table.setHeaderView(None);
    table.setRowHeight(ROW);
    table.setBackgroundColor(&NSColor::clearColor());
    table.setAccessibilityLabel(Some(ns_string!("Files")));
    unsafe {
        table.setDataSource(Some(ProtocolObject::from_ref(app)));
        table.setDelegate(Some(ProtocolObject::from_ref(app)));
        table.setTarget(Some(app));
        table.setDoubleAction(Some(sel!(rowDoubleClicked:)));
    }
    let list = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0.0, BOTTOM, LIST, H - TOP - BOTTOM));
    list.setDocumentView(Some(&table));
    list.setHasVerticalScroller(true);
    list.setDrawsBackground(false);
    back.addSubview(&list);

    let right = rect(LIST + 12.0, BOTTOM + 30.0, W - LIST - 24.0, H - TOP - BOTTOM - 36.0);
    let text_scroll = NSTextView::scrollableTextView(mtm);
    text_scroll.setFrame(right);
    text_scroll.setDrawsBackground(false);
    let text = text_scroll.documentView().and_then(|d| d.downcast::<NSTextView>().ok()).expect("a text view");
    text.setEditable(false);
    text.setDrawsBackground(false);
    text.setAccessibilityLabel(Some(ns_string!("Preview")));
    back.addSubview(&text_scroll);
    let image = NSImageView::initWithFrame(NSImageView::alloc(mtm), right);
    image.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    image.setHidden(true);
    image.setAccessibilityLabel(Some(ns_string!("Preview")));
    back.addSubview(&image);

    let info = label(mtm, rect(LIST + 16.0, BOTTOM + 6.0, W - LIST - 32.0, 18.0), 11.0);
    info.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    back.addSubview(&info);
    let status = label(mtm, rect(16.0, 6.0, W - 32.0, 17.0), 11.0);
    back.addSubview(&status);
    for (x, y, w, h) in [(0.0, H - TOP, W, 1.0), (0.0, BOTTOM, W, 1.0), (LIST, BOTTOM, 1.0, H - TOP - BOTTOM)] {
        let line = NSBox::initWithFrame(NSBox::alloc(mtm), rect(x, y, w, h));
        line.setBoxType(NSBoxType::Separator);
        back.addSubview(&line);
    }
    panel.setInitialFirstResponder(Some(&search));
    Ui { panel, search, modes, tree, table, text, text_scroll, image, info, status }
}

pub fn row(mtm: MainThreadMarker, app: &Delegate, r: &Row, index: usize) -> Retained<NSView> {
    if r.label.is_some() {
        return branch(mtm, app, r, index);
    }
    let h = &r.hit;
    let w = LIST - 34.0;
    let cell = NSTableCellView::initWithFrame(NSTableCellView::alloc(mtm), rect(0.0, 0.0, w, ROW));
    let view = icon(mtm, &h.path, rect(4.0, 7.0, 28.0, 28.0));
    let (folder, name) = h.path.rsplit_once('/').unwrap_or(("", &h.path));
    let title = label(mtm, rect(38.0, 21.0, w - 70.0, 18.0), 13.0);
    title.setTextColor(Some(&NSColor::labelColor()));
    title.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    title.setStringValue(&NSString::from_str(name));
    let below = label(mtm, rect(38.0, 5.0, w - 42.0, 15.0), 11.0);
    match &h.text {
        Some(t) => below.setStringValue(&NSString::from_str(t)),
        None => {
            // The end of a path says more than its middle.
            below.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
            below.setStringValue(&NSString::from_str(&config::short(if folder.is_empty() { "/" } else { folder })));
        }
    }
    let hint = shortcut(mtm, index, rect(w - 30.0, 21.0, 30.0, 16.0));
    for v in [&*view as &NSView, &title, &below, &hint] {
        cell.addSubview(v);
    }
    unsafe {
        cell.setTextField(Some(&title));
        cell.setImageView(Some(&view));
    }
    cell.into_super()
}

fn icon(mtm: MainThreadMarker, path: &str, frame: NSRect) -> Retained<NSImageView> {
    let view = NSImageView::initWithFrame(NSImageView::alloc(mtm), frame);
    view.setImage(Some(&NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(path))));
    view
}

fn shortcut(mtm: MainThreadMarker, index: usize, frame: NSRect) -> Retained<NSTextField> {
    let hint = label(mtm, frame, 11.0);
    hint.setAlignment(NSTextAlignment::Right);
    if index < 9 {
        hint.setStringValue(&NSString::from_str(&format!("⌘{}", index + 1)));
    }
    hint
}

/// A row of the tree.
fn branch(mtm: MainThreadMarker, app: &Delegate, r: &Row, index: usize) -> Retained<NSView> {
    let w = LIST - 34.0;
    // Very deep folders stop moving to the right, so that their names stay readable.
    let x = r.depth.min(12) as f64 * INDENT;
    let cell = NSTableCellView::initWithFrame(NSTableCellView::alloc(mtm), rect(0.0, 0.0, w, TREE_ROW));
    if let Some(open) = r.open {
        let (name, what) = if open { ("chevron.down", "Close folder") } else { ("chevron.right", "Open folder") };
        let b = NSButton::initWithFrame(NSButton::alloc(mtm), rect(x, 4.0, 16.0, 16.0));
        b.setImage(symbol(name, what).as_deref());
        b.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        b.setBordered(false);
        b.setRefusesFirstResponder(true);
        b.setTag(index as isize);
        b.setAccessibilityLabel(Some(&NSString::from_str(what)));
        unsafe {
            b.setTarget(Some(app));
            b.setAction(Some(sel!(chevronClicked:)));
        }
        cell.addSubview(&b);
    }
    let view = icon(mtm, &r.hit.path, rect(x + 18.0, 3.0, 18.0, 18.0));
    let left = x + 41.0;
    let title = label(mtm, rect(left, 3.0, w - left - 34.0, 18.0), 13.0);
    title.setTextColor(Some(&NSColor::labelColor()));
    title.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    title.setStringValue(&NSString::from_str(r.label.as_deref().unwrap_or_default()));
    if let Some(t) = &r.hit.text {
        // The matching text gets the room that the name leaves.
        let room = w - left - 34.0;
        let used = title.cell().map_or(room, |c| c.cellSize().width.ceil()).min(room);
        title.setFrame(rect(left, 3.0, used, 18.0));
        if room - used > 40.0 {
            let more = label(mtm, rect(left + used + 6.0, 3.0, room - used - 6.0, 16.0), 11.0);
            more.setStringValue(&NSString::from_str(t));
            cell.addSubview(&more);
        }
    }
    let hint = shortcut(mtm, index, rect(w - 30.0, 4.0, 30.0, 16.0));
    for v in [&*view as &NSView, &title, &hint] {
        cell.addSubview(v);
    }
    unsafe {
        cell.setTextField(Some(&title));
        cell.setImageView(Some(&view));
    }
    cell.into_super()
}

impl Ui {
    pub fn set_status(&self, s: &str) {
        self.status.setStringValue(&NSString::from_str(s));
    }

    pub fn set_info(&self, s: &str) {
        self.info.setStringValue(&NSString::from_str(s));
    }

    pub fn set_mode(&self, mode: Mode) {
        self.modes.setSelectedSegment(mode as isize);
        let hint = match mode {
            Mode::Names => "Search file names",
            Mode::Contents => "Search inside files",
            Mode::Documents => "Search PDFs and images",
        };
        self.search.setPlaceholderString(Some(&NSString::from_str(hint)));
        self.search.setAccessibilityLabel(Some(&NSString::from_str(hint)));
    }

    pub fn set_tree(&self, on: bool) {
        self.tree.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
        let color = if on { NSColor::controlAccentColor() } else { NSColor::secondaryLabelColor() };
        self.tree.setContentTintColor(Some(&color));
    }

    /// Shows text with some byte ranges marked, scrolled to a line counted from 0.
    pub fn show_text(&self, text: &str, code: bool, marks: Vec<Range<usize>>, line: usize) {
        self.image.setHidden(true);
        self.text_scroll.setHidden(false);
        let font = if code { NSFont::monospacedSystemFontOfSize_weight(11.5, 0.0) } else { NSFont::systemFontOfSize(13.0) };
        let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
        let attrs = NSDictionary::from_slices(&keys, &[&*font as &AnyObject, &*NSColor::labelColor() as &AnyObject]);
        let s = unsafe { NSMutableAttributedString::initWithString_attributes(NSMutableAttributedString::alloc(), &NSString::from_str(text), Some(&attrs)) };
        // AppKit counts in UTF-16 units.
        let units = |t: &str| t.encode_utf16().count();
        let mark = NSColor::systemYellowColor().colorWithAlphaComponent(0.45);
        for r in marks {
            let range = NSRange::new(units(&text[..r.start]), units(&text[r]));
            unsafe { s.addAttribute_value_range(NSBackgroundColorAttributeName, &mark, range) };
        }
        let length = s.length();
        if let Some(storage) = unsafe { self.text.textStorage() } {
            storage.setAttributedString(&s);
        }
        // Coming from the end puts the line at the top, with a little text above it.
        let above: usize = text.split_inclusive('\n').take(line.saturating_sub(8)).map(units).sum();
        self.text.scrollRangeToVisible(NSRange::new(length, 0));
        self.text.scrollRangeToVisible(NSRange::new(above, 0));
    }

    /// Shows a picture of a file, or its icon if macOS cannot draw what is in it.
    pub fn show_image(&self, path: &str, image: Option<&NSImage>) {
        self.text_scroll.setHidden(true);
        self.image.setHidden(false);
        match image {
            Some(i) => self.image.setImage(Some(i)),
            None => {
                let icon = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(path));
                icon.setSize(NSSize::new(128.0, 128.0));
                self.image.setImage(Some(&icon));
            }
        }
    }
}

/// A finished picture on its way to the main thread.
struct Picture(Option<Retained<NSImage>>);
// SAFETY: The picture is finished when it is handed over, and only the main thread uses it after that.
unsafe impl Send for Picture {}

fn deliver(path: String, picture: Picture) {
    dispatch2::DispatchQueue::main().exec_async(move || {
        // Moves the whole value, which may change threads, and not only the field in it.
        let picture = picture;
        super::with_app(|a| a.show_picture(&path, picture.0.as_deref()));
    });
}

/// Draws a file, or one page of a PDF, and passes the picture on when it is ready.
pub fn draw(path: String, page: Option<usize>) {
    let size = NSSize::new(W - LIST - 24.0, H - TOP - BOTTOM - 36.0);
    if let Some(n) = page {
        let sharp = NSSize::new(size.width * 2.0, size.height * 2.0);
        std::thread::spawn(move || {
            let picture = Picture(documents::picture(&path, n, sharp));
            deliver(path, picture);
        });
        return;
    }
    // macOS draws other files as Finder shows them.
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path));
    let done = block2::RcBlock::new(move |r: *mut QLThumbnailRepresentation, _: *mut NSError| {
        // SAFETY: The pointer is null or a valid object.
        let image = unsafe { r.as_ref() }.map(|r| unsafe { r.NSImage() });
        deliver(path.clone(), Picture(image));
    });
    unsafe {
        let kinds = QLThumbnailGenerationRequestRepresentationTypes::Thumbnail;
        let r = QLThumbnailGenerationRequest::initWithFileAtURL_size_scale_representationTypes(QLThumbnailGenerationRequest::alloc(), &url, size, 2.0, kinds);
        QLThumbnailGenerator::sharedGenerator().generateBestRepresentationForRequest_completionHandler(&r, &done);
    }
}
