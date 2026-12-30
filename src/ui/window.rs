//! The main window: sidebar, toolbar and the page in between.
use super::kit::*;
use super::outline::{Icon, List, Row};
use super::panel::Tap;
use super::{Page, app, apps, disk, env, health, items, mac, update, welcome};
use crate::i18n::tr;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

pub struct About {
    pub id: &'static str,
    group: &'static str,
    pub title: &'static str,
    pub symbol: &'static str,
    /// What the search field looks for. Empty when the page has nothing to search.
    find: &'static str,
}

const fn page(
    id: &'static str,
    group: &'static str,
    title: &'static str,
    symbol: &'static str,
    find: &'static str,
) -> About {
    About {
        id,
        group,
        title,
        symbol,
        find,
    }
}

pub const PAGES: &[About] = &[
    page(
        "monitor",
        "",
        "Overview",
        "gauge.with.dots.needle.50percent",
        "",
    ),
    page("optimize", "", "Optimize", "bolt.heart", ""),
    page("apps", "Apps", "Uninstaller", "xmark.app", "Search Apps"),
    page(
        "leftovers",
        "Apps",
        "Leftovers",
        "questionmark.folder",
        "Search Leftovers",
    ),
    page(
        "trace",
        "Apps",
        "Install Trace",
        "record.circle",
        "Search Records",
    ),
    page(
        "updates",
        "Apps",
        "Updates",
        "arrow.down.app",
        "Search Updates",
    ),
    page("clean", "Storage", "Clean", "sparkles", "Search Files"),
    page("disk", "Storage", "Disk", "internaldrive", "Search Folder"),
    page("large", "Storage", "Large Files", "doc", "Search Files"),
    page(
        "duplicates",
        "Storage",
        "Duplicates",
        "doc.on.doc",
        "Search Files",
    ),
    page(
        "projects",
        "Storage",
        "Projects",
        "hammer",
        "Search Projects",
    ),
    page(
        "processes",
        "This Mac",
        "Processes",
        "list.bullet.rectangle",
        "Search Processes",
    ),
    page("startup", "This Mac", "Startup", "power", "Search Items"),
    page(
        "maintenance",
        "This Mac",
        "Maintenance",
        "wrench.and.screwdriver",
        "",
    ),
    page(
        "history",
        "This Mac",
        "History",
        "clock.arrow.circlepath",
        "Search History",
    ),
];

/// Where the user left off. Kept with Owl's own data, not in the system's preferences.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    page: String,
    frame: Option<[f64; 4]>,
    no_sidebar: bool,
}

impl Saved {
    fn file() -> PathBuf {
        env().data.join("window.json")
    }
    fn load() -> Self {
        std::fs::read(Self::file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
}

#[derive(Default)]
pub struct Hold {
    main: RefCell<Weak<Main>>,
    search: OnceCell<Retained<NSSearchToolbarItem>>,
    preview: RefCell<Vec<PathBuf>>,
}

define_class!(
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlWindow"]
    #[ivars = Hold]
    pub struct Window;

    unsafe impl NSObjectProtocol for Window {}

    /// Dropping an app anywhere on the window.
    impl Window {
        #[unsafe(method(draggingEntered:))]
        fn entered(&self, d: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            if dropped(d).iter().any(|p| crate::safety::is_app(p)) {
                NSDragOperation::Link
            } else {
                NSDragOperation::None
            }
        }

        #[unsafe(method(performDragOperation:))]
        fn perform(&self, d: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            let v = dropped(d);
            let ok = !v.is_empty();
            on_main(move || {
                if let Some(a) = app() {
                    a.open_apps(v);
                }
            });
            ok
        }

        // Quick Look asks the responder chain who feeds it.
        #[unsafe(method(acceptsPreviewPanelControl:))]
        fn accepts(&self, _p: &AnyObject) -> bool {
            true
        }

        #[unsafe(method(beginPreviewPanelControl:))]
        fn begin(&self, p: &AnyObject) {
            // SAFETY: setters of QLPreviewPanel; the window implements the data source methods below.
            unsafe {
                let () = msg_send![p, setDataSource: self];
                let () = msg_send![p, setDelegate: self];
            }
        }

        #[unsafe(method(endPreviewPanelControl:))]
        fn end(&self, p: &AnyObject) {
            // SAFETY: as above.
            unsafe {
                let () = msg_send![p, setDataSource: std::ptr::null::<AnyObject>()];
                let () = msg_send![p, setDelegate: std::ptr::null::<AnyObject>()];
            }
        }

        #[unsafe(method(numberOfPreviewItemsInPreviewPanel:))]
        fn items(&self, _p: &AnyObject) -> isize {
            self.ivars().preview.borrow().len() as isize
        }

        #[unsafe(method_id(previewPanel:previewItemAtIndex:))]
        fn item(&self, _p: &AnyObject, n: isize) -> Option<Retained<NSURL>> {
            self.ivars()
                .preview
                .borrow()
                .get(n as usize)
                .map(|p| NSURL::fileURLWithPath(&ns(&p.to_string_lossy())))
        }

        #[unsafe(method(search:))]
        fn searched(&self, f: &NSSearchField) {
            let m = self.ivars().main.borrow().upgrade();
            if let Some(p) = m.and_then(|m| m.page()) {
                p.search(&f.stringValue().to_string());
            }
        }
    }

    unsafe impl NSWindowDelegate for Window {
        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _n: &NSNotification) {
            if let Some(m) = self.ivars().main.borrow().upgrade() {
                m.save();
                m.gone.set(true);
            }
            on_main(|| {
                if let Some(a) = app() {
                    a.closed();
                }
            });
        }

        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn covered(&self, _n: &NSNotification) {
            if let Some(a) = app() {
                a.retune();
            }
        }
    }

    unsafe impl NSToolbarDelegate for Window {
        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn tool(
            &self,
            _t: &NSToolbar,
            id: &NSToolbarItemIdentifier,
            _i: bool,
        ) -> Option<Retained<NSToolbarItem>> {
            match id.to_string().as_str() {
                "refresh" => {
                    let i = NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(mtm()), id);
                    i.setLabel(&ns(&tr("Look Again")));
                    i.setToolTip(Some(&ns(&tr("Look again"))));
                    i.setImage(symbol("arrow.clockwise").as_deref());
                    i.setBordered(true);
                    let t = Target::new(
                        |_| {
                            if let Some(m) = app().and_then(|a| a.main.borrow().clone()) {
                                m.refresh()
                            }
                        },
                        Some(Box::new(|| {
                            app()
                                .and_then(|a| a.main.borrow().clone())
                                .is_some_and(|m| m.refreshes())
                        })),
                    );
                    keep(&i, &t);
                    // SAFETY: `fire:` exists on the target, which the item keeps alive.
                    unsafe {
                        i.setTarget(Some(&t));
                        i.setAction(Some(objc2::sel!(fire:)));
                    }
                    Some(i)
                }
                "search" => self
                    .ivars()
                    .search
                    .get()
                    .map(|s| Retained::into_super(s.clone())),
                _ => None,
            }
        }

        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn standard(&self, _t: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            tools()
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn allowed(&self, t: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            let _ = t;
            tools()
        }
    }
);

fn tools() -> Retained<NSArray<NSToolbarItemIdentifier>> {
    // SAFETY: AppKit constants.
    unsafe {
        NSArray::from_retained_slice(&[
            retain(NSToolbarToggleSidebarItemIdentifier),
            retain(NSToolbarSidebarTrackingSeparatorItemIdentifier),
            retain(NSToolbarFlexibleSpaceItemIdentifier),
            ns("refresh"),
            ns("search"),
        ])
    }
}

fn dropped(d: &ProtocolObject<dyn NSDraggingInfo>) -> Vec<PathBuf> {
    // SAFETY: reading the pasteboard of the drag as file URLs.
    let v = unsafe {
        d.draggingPasteboard()
            .readObjectsForClasses_options(&NSArray::from_slice(&[objc2::class!(NSURL)]), None)
    };
    v.map(|v| {
        v.iter()
            .filter_map(|u| u.downcast::<NSURL>().ok())
            .filter_map(|u| u.path())
            .map(|p| p.to_string().into())
            .collect()
    })
    .unwrap_or_default()
}

/// A line below the sidebar that does something. It looks like the lines above it, so that symbols
/// and words stand in the same columns.
struct Foot {
    tap: Retained<Tap>,
    text: Retained<NSTextField>,
}

impl Foot {
    fn new(title: &str, sym: &str, tint: &NSColor, f: impl Fn() + 'static) -> Self {
        let tap = Tap::new(title, false, f);
        let image = image_view(symbol_sized(sym, 15.0).as_deref());
        image.setContentTintColor(Some(tint));
        width(&image, 20.0);
        let text = label("", Style::Body);
        text.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        yields(&text);
        let r = row(&[&image, &text], 11.0);
        fill(&r, &tap, [0.0, 8.0, 0.0, 8.0]);
        height(&tap, 28.0);
        let s = Self { tap, text };
        s.say(title);
        s
    }

    fn say(&self, title: &str) {
        set(&self.text, title);
        self.tap.setAccessibilityLabel(Some(&ns(&tr(title))));
    }
}

pub struct Main {
    win: Retained<Window>,
    side: List,
    split: Retained<NSSplitViewController>,
    host: View,
    pages: RefCell<HashMap<&'static str, Rc<dyn Page>>>,
    apps: RefCell<Option<Rc<apps::Apps>>>,
    disk: RefCell<Option<Rc<disk::Disk>>>,
    now: Cell<&'static str>,
    gone: Cell<bool>,
    access: Foot,
    /// There only when a newer Owl is.
    update: Foot,
    /// There only after Owl ended unexpectedly.
    ended: Foot,
}

impl Main {
    pub fn new() -> Rc<Self> {
        let s = Saved::load();
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView;
        let win = Window::alloc(mtm()).set_ivars(Hold::default());
        // SAFETY: the designated initializer of NSWindow.
        let win: Retained<Window> = unsafe {
            msg_send![super(win), initWithContentRect: rect(0.0, 0.0, 1120.0, 720.0), styleMask: style, backing: NSBackingStoreType::Buffered, defer: true]
        };
        // SAFETY: the Rust side holds the window, so AppKit must not release it on close.
        unsafe { win.setReleasedWhenClosed(false) };
        // Owl restores its own state, so macOS keeps none for it.
        win.setRestorable(false);
        win.setMinSize(size(960.0, 560.0));
        win.setTitle(&ns("Owl"));
        win.setToolbarStyle(NSWindowToolbarStyle::Unified);
        // SAFETY: an AppKit constant.
        win.registerForDraggedTypes(&NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]));

        let find = NSSearchToolbarItem::initWithItemIdentifier(
            NSSearchToolbarItem::alloc(mtm()),
            &ns("search"),
        );
        let f = find.searchField();
        // SAFETY: the window implements `search:`.
        unsafe {
            f.setTarget(Some(&win));
            f.setAction(Some(objc2::sel!(search:)));
        }
        f.setSendsSearchStringImmediately(false);
        f.setAccessibilityIdentifier(Some(&ns("Search")));
        let _ = win.ivars().search.set(find);

        let side = List::sidebar("Sections");
        let mut rows: Vec<Row> = Vec::new();
        for p in PAGES {
            if !p.group.is_empty()
                && rows
                    .iter()
                    .rfind(|r| r.head)
                    .is_none_or(|r| r.title != p.group)
            {
                rows.push(Row {
                    head: true,
                    words: true,
                    ..Row::new(p.group, p.group)
                });
            }
            rows.push(Row {
                icon: Icon::Symbol(p.symbol.into()),
                words: true,
                ..Row::new(p.id, p.title)
            });
        }
        side.set(rows);
        let left = NSView::new(mtm());
        let access = Foot::new(
            "Limited Access…",
            "exclamationmark.shield",
            &NSColor::systemOrangeColor(),
            welcome::show,
        );
        hint(
            &access.tap,
            "Without Full Disk Access, Owl cannot look everywhere",
        );
        let update = Foot::new(
            "Update…",
            "arrow.down.circle",
            &NSColor::controlAccentColor(),
            update::offer_known,
        );
        update.tap.setHidden(true);
        let ended = Foot::new(
            "Owl Ended Unexpectedly…",
            "info.circle",
            &NSColor::secondaryLabelColor(),
            super::guard::explain,
        );
        ended.tap.setHidden(true);
        let col = column(&[&side.scroll, &ended.tap, &update.tap, &access.tap], 2.0);
        col.setCustomSpacing_afterView(8.0, &side.scroll);
        col.setEdgeInsets(NSEdgeInsets {
            top: 0.0,
            left: 0.0,
            bottom: 10.0,
            right: 0.0,
        });
        col.setAlignment(NSLayoutAttribute::CenterX);
        stretch(&side.scroll, &col, 0.0);
        // As wide as the selection in the list above.
        stretch(&update.tap, &col, 10.0);
        stretch(&ended.tap, &col, 10.0);
        stretch(&access.tap, &col, 10.0);
        fill_safe(&col, &left);

        let host = NSView::new(mtm());
        let control = |v: &NSView| {
            let c = NSViewController::new(mtm());
            c.setView(v);
            c
        };
        let split = NSSplitViewController::new(mtm());
        let a = NSSplitViewItem::sidebarWithViewController(&control(&left));
        a.setMinimumThickness(190.0);
        a.setMaximumThickness(280.0);
        a.setCollapsed(s.no_sidebar);
        let b = NSSplitViewItem::splitViewItemWithViewController(&control(&host));
        b.setMinimumThickness(740.0);
        split.addSplitViewItem(&a);
        split.addSplitViewItem(&b);
        win.setContentViewController(Some(&split));
        win.setContentSize(size(1120.0, 720.0));
        win.center();
        if let Some([x, y, w, h]) = s.frame {
            let r = rect(x, y, w, h);
            // Only where a display still is.
            if NSScreen::screens(mtm()).iter().any(|s| {
                let v = s.visibleFrame();
                x < v.origin.x + v.size.width - 80.0
                    && x + w > v.origin.x + 80.0
                    && y + h > v.origin.y + 40.0
                    && y + h <= v.origin.y + v.size.height + 1.0
            }) {
                win.setFrame_display(r, false);
            }
        }
        let bar = NSToolbar::initWithIdentifier(NSToolbar::alloc(mtm()), &ns("main"));
        // The window is the delegate of its own toolbar and of itself.
        bar.setDelegate(Some(ProtocolObject::from_ref(&*win)));
        win.setDelegate(Some(ProtocolObject::from_ref(&*win)));
        bar.setAllowsUserCustomization(false);
        bar.setDisplayMode(NSToolbarDisplayMode::IconOnly);
        win.setToolbar(Some(&bar));

        let m = Rc::new(Self {
            win,
            side,
            split,
            host,
            pages: RefCell::default(),
            apps: RefCell::default(),
            disk: RefCell::default(),
            now: Cell::new(""),
            gone: Cell::new(false),
            access,
            update,
            ended,
        });
        *m.win.ivars().main.borrow_mut() = Rc::downgrade(&m);
        let w = Rc::downgrade(&m);
        m.side.on_select(move |k| {
            if let (Some(m), Some(k)) = (w.upgrade(), k.first()) {
                m.open(k);
            }
        });
        let w = Rc::downgrade(&m);
        m.side.on_press(move |k| {
            if let Some(m) = w.upgrade().filter(|m| m.now.get() == k)
                && let Some(p) = m.page()
            {
                p.again();
            }
        });
        m.go(if PAGES.iter().any(|p| p.id == s.page) {
            &s.page
        } else {
            "monitor"
        });
        m.win.makeFirstResponder(Some(&*m.side.view));
        m
    }

    pub fn window(&self) -> Retained<NSWindow> {
        Retained::into_super(self.win.clone())
    }

    pub fn front(&self) {
        self.gone.set(false);
        self.access
            .tap
            .setHidden(env().full_disk_access() || !env().live);
        if let Some(a) = app() {
            self.mention(a.guard.ended());
        }
        self.win.makeKeyAndOrderFront(None);
        on_main(update::refresh);
    }

    /// Shows or hides the line about an unexpected end of Owl.
    pub fn mention(&self, ended: bool) {
        self.ended.tap.setHidden(!ended);
    }

    /// Shows or hides the button for a new version of Owl.
    pub fn offer(&self, version: Option<&str>, working: bool) {
        self.update.tap.setHidden(version.is_none());
        self.update.tap.setEnabled(!working);
        if let Some(v) = version {
            self.update.say(&format!("Update to Owl {v}"));
        }
    }

    pub fn visible(&self) -> bool {
        !self.gone.get()
            && self.win.isVisible()
            && self
                .win
                .occlusionState()
                .contains(NSWindowOcclusionState::Visible)
    }

    pub fn now(&self) -> &'static str {
        self.now.get()
    }

    pub fn page(&self) -> Option<Rc<dyn Page>> {
        self.pages.borrow().get(self.now.get()).cloned()
    }

    pub fn disk(&self) -> Option<Rc<disk::Disk>> {
        self.disk.borrow().clone()
    }

    pub fn show_apps(&self, v: Vec<PathBuf>) {
        let a = self.apps.borrow().clone();
        if let Some(a) = a {
            a.show(v);
        }
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.page().map(|p| p.paths()).unwrap_or_default()
    }

    pub fn returned(&self) {
        if let Some(p) = self.page() {
            p.returned();
        }
    }

    pub fn go(&self, id: &str) {
        if self.now.get() != id {
            self.side.select(id);
        }
    }

    fn make(&self, id: &str) -> Rc<dyn Page> {
        match id {
            "leftovers" => items::leftovers(),
            "trace" => apps::Trace::new(),
            "updates" => mac::Updates::new(),
            "clean" => items::clean(),
            "disk" => {
                let d = disk::Disk::new();
                *self.disk.borrow_mut() = Some(d.clone());
                d
            }
            "large" => items::large(),
            "duplicates" => items::duplicates(),
            "projects" => items::projects(),
            "monitor" => mac::Overview::new(),
            "optimize" => health::Health::new(),
            "processes" => mac::Processes::new(),
            "startup" => mac::Startup::new(),
            "maintenance" => mac::Maintenance::new(),
            "history" => mac::History::new(),
            _ => {
                let a = apps::Apps::new();
                *self.apps.borrow_mut() = Some(a.clone());
                a
            }
        }
    }

    fn open(&self, id: &str) {
        let Some(about) = PAGES.iter().find(|p| p.id == id) else {
            return;
        };
        if self.now.get() == about.id {
            return;
        }
        if let Some(p) = self.page() {
            p.hidden();
            p.view().removeFromSuperview();
        }
        self.now.set(about.id);
        let known = self.pages.borrow().get(about.id).cloned();
        let p = known.unwrap_or_else(|| {
            let p = self.make(about.id);
            self.pages.borrow_mut().insert(about.id, p.clone());
            p
        });
        fill(&p.view(), &self.host, [0.0; 4]);
        self.win.setTitle(&ns(&tr(about.title)));
        if let Some(s) = self.win.ivars().search.get() {
            let f = s.searchField();
            f.setStringValue(&ns(""));
            f.setPlaceholderString(Some(&ns(&tr(if about.find.is_empty() {
                "Search"
            } else {
                about.find
            }))));
            f.setEnabled(!about.find.is_empty());
            s.setHidden(about.find.is_empty());
        }
        self.retool();
        p.search("");
        p.shown();
        crate::usage::self_state::set_window_page(Some(about.id));
        if let Some(a) = app() {
            a.wake_usage();
            a.retune();
        }
    }

    /// Shows the button to look again where that means anything.
    pub fn retool(&self) {
        let (Some(t), Some(p)) = (self.win.toolbar(), self.page()) else {
            return;
        };
        for i in t.items().iter() {
            if i.itemIdentifier().to_string() == "refresh" && i.isHidden() == p.refreshes() {
                i.setHidden(!p.refreshes());
            }
        }
    }

    pub fn refresh(&self) {
        if let Some(p) = self.page() {
            p.refresh();
        }
    }

    pub fn refreshes(&self) -> bool {
        self.page().is_some_and(|p| p.refreshes())
    }

    pub fn stale(&self) {
        let now = self.now.get();
        let all: Vec<_> = self
            .pages
            .borrow()
            .iter()
            .map(|(k, p)| (*k, p.clone()))
            .collect();
        for (_, p) in all.iter().filter(|(k, _)| *k != now || *k == "history") {
            p.stale();
        }
    }

    pub fn find(&self) {
        if let Some(s) = self.win.ivars().search.get() {
            s.beginSearchInteraction();
        }
    }

    pub fn quick_look(&self) {
        if !env().live {
            return;
        }
        let v = self.paths();
        if v.is_empty() {
            return;
        }
        *self.win.ivars().preview.borrow_mut() = v;
        // Loaded only when used: the framework is large.
        if let Some(b) =
            NSBundle::bundleWithPath(&ns("/System/Library/Frameworks/Quartz.framework"))
        {
            // SAFETY: a framework of macOS.
            unsafe { b.load() };
        }
        let Some(c) = objc2::runtime::AnyClass::get(c"QLPreviewPanel") else {
            return;
        };
        // SAFETY: documented QLPreviewPanel methods on the main thread.
        unsafe {
            let p: Option<Retained<NSPanel>> = msg_send![c, sharedPreviewPanel];
            let Some(p) = p else { return };
            if p.isVisible() {
                p.orderOut(None);
            } else {
                p.makeKeyAndOrderFront(None);
                let () = msg_send![&*p, reloadData];
            }
        }
    }

    /// Is a page in the middle of removing or putting back something?
    pub fn busy(&self) -> bool {
        super::flow::busy()
    }

    pub fn closed(&self) -> bool {
        self.gone.get() && !self.busy()
    }

    /// Lets go of everything the window held.
    pub fn release(&self) {
        for p in self.pages.borrow_mut().drain().map(|p| p.1) {
            p.close();
            p.view().removeFromSuperview();
        }
        self.apps.borrow_mut().take();
        self.disk.borrow_mut().take();
        self.win.setDelegate(None);
        if let Some(t) = self.win.toolbar() {
            t.setDelegate(None);
        }
        self.win.setToolbar(None);
        self.win.setContentViewController(None);
        crate::usage::self_state::set_window_page(None);
        if let Some(a) = app() {
            a.wake_usage();
        }
    }

    pub fn save(&self) {
        let f = self.win.frame();
        let s = Saved {
            page: self.now.get().into(),
            frame: (!self.win.styleMask().contains(NSWindowStyleMask::FullScreen)).then_some([
                f.origin.x,
                f.origin.y,
                f.size.width,
                f.size.height,
            ]),
            no_sidebar: self
                .split
                .splitViewItems()
                .firstObject()
                .is_some_and(|i| i.isCollapsed()),
        };
        let _ = std::fs::create_dir_all(&env().data);
        if let Ok(b) = serde_json::to_vec(&s) {
            let _ = std::fs::write(Saved::file(), b);
        }
    }
}
