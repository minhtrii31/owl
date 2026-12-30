//! One list for every page: rows with a checkbox, icon, two lines of text and
//! value columns, in as many levels as needed.
use super::kit::*;
use crate::i18n::{is_vi, tr};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell as Flag, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

/// Extra context menu entries for a row.
pub type RowMenu = dyn Fn(&Row) -> Vec<Retained<NSMenuItem>>;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Icon {
    #[default]
    None,
    /// A symbol in the accent colour: a subject, not a single file.
    Symbol(String),
    /// A gray symbol, for the state of a row.
    Plain(String),
    /// A symbol in the warning colour.
    Warn(String),
    File(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Check {
    Off,
    On,
    Mixed,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub key: String,
    pub title: String,
    pub sub: String,
    pub icon: Icon,
    pub check: Option<Check>,
    /// The checkbox cannot be changed.
    pub fixed: bool,
    pub cols: Vec<String>,
    /// Sort values: one for the title column (unused, 0), then one per value column.
    pub order: Vec<f64>,
    pub path: Option<PathBuf>,
    /// A button in the row shows the path in Finder.
    pub reveal: bool,
    /// A button in the row that opens the place where the user goes on: its name and address.
    pub go: Option<(&'static str, &'static str)>,
    /// All of the text below the title is shown, on as many lines as it takes. Pictures, text and
    /// buttons of such rows line up.
    pub wrap: bool,
    /// What the row says when the pointer rests on it, if that is more than it shows.
    pub tip: String,
    pub strong: bool,
    /// The title is in Owl's own words, not a name.
    pub words: bool,
    /// The columns hold text that must stay as it is, such as version numbers.
    pub raw: bool,
    /// A heading in the sidebar.
    pub head: bool,
    /// Expanded when it first appears.
    pub open: bool,
    pub kids: Vec<Row>,
}

impl Row {
    pub fn new(key: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            ..Default::default()
        }
    }
    /// The same row in the language of the interface.
    fn local(mut self) -> Self {
        if self.words {
            self.title = tr(&self.title);
        }
        self.sub = tr(&self.sub);
        self.tip = tr(&self.tip);
        if !self.raw {
            self.cols.iter_mut().for_each(|c| *c = tr(c));
        }
        self.kids = self.kids.into_iter().map(Self::local).collect();
        self
    }
    /// Is the picture in front as high as two lines?
    fn big(&self) -> bool {
        (self.wrap || matches!(self.icon, Icon::File(_) | Icon::Symbol(_))) && !self.sub.is_empty()
    }

    /// The height in a first column of this width.
    fn height(&self, width: f64) -> f64 {
        if self.sub.is_empty() {
            return 30.0;
        }
        if !self.wrap {
            return 46.0;
        }
        // The picture in front, and the place of the button, also where there is none.
        // An outline also sets its cells in by the room for a triangle.
        let w = width - 20.0 - 2.0 - 41.0 - 4.0 - GO - 12.0;
        (wrapped(&self.sub, w.max(80.0)) + 31.0).max(46.0)
    }

    /// What the first column shows of it.
    fn face(&self) -> Self {
        Self {
            key: self.key.clone(),
            title: self.title.clone(),
            sub: self.sub.clone(),
            icon: self.icon.clone(),
            path: self.path.clone(),
            tip: self.tip.clone(),
            cols: vec![],
            order: vec![],
            kids: vec![],
            ..*self
        }
    }

    fn matches(&self, q: &str) -> bool {
        self.title.to_lowercase().contains(q)
            || self.sub.to_lowercase().contains(q)
            || self.cols.iter().any(|c| c.to_lowercase().contains(q))
    }
}

#[derive(Default)]
pub struct Obj {
    row: RefCell<Row>,
    kids: RefCell<Vec<Retained<Item>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlRow"]
    #[ivars = Obj]
    pub struct Item;
);

impl Item {
    fn new() -> Retained<Self> {
        let t = Self::alloc(mtm()).set_ivars(Obj::default());
        // SAFETY: plain init of NSObject.
        unsafe { msg_send![super(t), init] }
    }
}

struct Parts {
    /// The three buttons are made for rows that have them. Making a button takes long.
    check: Lazy,
    big: Flag<bool>,
    image: Retained<NSImageView>,
    /// The colour of the symbol while the row is not selected.
    tint: RefCell<Option<Retained<NSColor>>>,
    title: Retained<NSTextField>,
    sub: Retained<NSTextField>,
    reveal: Lazy,
    go: Lazy,
    wrap: Flag<bool>,
    /// What the cell shows now.
    face: RefCell<Row>,
}

type Lazy = OnceCell<Retained<NSButton>>;

/// The button, if the row shows it.
fn shown(b: &Lazy) -> Option<&Retained<NSButton>> {
    b.get().filter(|b| !b.isHidden())
}

/// The width of the button that leads on. It is the same in every row, so that they line up.
const GO: f64 = 64.0;

/// The height of text that wraps within this width.
fn wrapped(text: &str, width: f64) -> f64 {
    let l = para("", Style::Small, width);
    set_name(&l, text);
    l.intrinsicContentSize().height.ceil()
}

define_class!(
    #[unsafe(super(NSTableCellView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlCell"]
    #[ivars = OnceCell<Parts>]
    struct TitleCell;

    impl TitleCell {
        #[unsafe(method(setBackgroundStyle:))]
        fn set_background_style(&self, s: NSBackgroundStyle) {
            // SAFETY: calling the overridden method.
            let () = unsafe { msg_send![super(self), setBackgroundStyle: s] };
            self.paint();
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            // SAFETY: calling the overridden method.
            let () = unsafe { msg_send![super(self), layout] };
            let Some(p) = self.ivars().get() else { return };
            let b = self.bounds().size;
            let mut x = 2.0;
            if let Some(c) = shown(&p.check) {
                c.setFrame(rect(x, (b.height - 18.0) / 2.0, 18.0, 18.0));
                x += 24.0;
            }
            if !p.image.isHidden() {
                let s = if p.big.get() { 32.0 } else { 20.0 };
                p.image.setFrame(rect(x, ((b.height - s) / 2.0).floor(), s, s));
                x += s + 9.0;
            }
            let mut end = b.width - 4.0;
            if let Some(r) = shown(&p.reveal) {
                end -= 28.0;
                r.setFrame(rect(end, ((b.height - 28.0) / 2.0).floor(), 28.0, 28.0));
                end -= 8.0;
            }
            if p.wrap.get() {
                if let Some(g) = shown(&p.go) {
                    g.setFrame(rect(end - GO, ((b.height - 24.0) / 2.0).floor(), GO, 24.0));
                }
                end -= GO + 12.0;
            }
            let w = (end - x).max(10.0);
            if p.wrap.get() {
                p.title.setFrame(rect(x, b.height - 6.0 - 17.0, w, 17.0));
                p.sub.setFrame(rect(x, 6.0, w, (b.height - 31.0).max(15.0)));
            } else if p.sub.isHidden() {
                p.title.setFrame(rect(x, (b.height - 17.0) / 2.0, w, 17.0));
            } else {
                p.title.setFrame(rect(x, b.height / 2.0, w, 17.0));
                p.sub.setFrame(rect(x, b.height / 2.0 - 16.0, w, 15.0));
            }
        }
    }
);

impl TitleCell {
    fn new() -> Retained<Self> {
        let t = Self::alloc(mtm()).set_ivars(OnceCell::new());
        // SAFETY: plain init of a view.
        let t: Retained<Self> =
            unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 200.0, 36.0)] };
        let p = Parts {
            check: Lazy::new(),
            big: Flag::new(false),
            image: image_view(None),
            tint: RefCell::default(),
            title: label("", Style::Body),
            sub: label("", Style::Small),
            reveal: Lazy::new(),
            go: Lazy::new(),
            wrap: Flag::new(false),
            face: RefCell::default(),
        };
        p.title
            .setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        for v in [&*p.image as &NSView, &p.title, &p.sub] {
            t.addSubview(v);
        }
        // SAFETY: outlets of the cell; the views are its subviews.
        unsafe { t.setTextField(Some(&p.title)) };
        let _ = t.ivars().set(p);
        t
    }

    /// The button, made when a row needs it for the first time and hidden in rows without it.
    fn need(
        &self,
        b: &Lazy,
        wanted: bool,
        make: impl FnOnce() -> Retained<NSButton>,
    ) -> Option<Retained<NSButton>> {
        if !wanted {
            if let Some(b) = b.get() {
                b.setHidden(true);
            }
            return None;
        }
        let b = b.get_or_init(|| {
            let b = make();
            self.addSubview(&b);
            b
        });
        b.setHidden(false);
        Some(b.clone())
    }

    /// Symbols turn white on the selection, like the text beside them.
    fn paint(&self) {
        let Some(p) = self.ivars().get() else { return };
        if self.backgroundStyle() == NSBackgroundStyle::Emphasized {
            p.image
                .setContentTintColor(Some(&NSColor::alternateSelectedControlTextColor()));
        } else {
            p.image.setContentTintColor(p.tint.borrow().as_deref());
        }
    }

    /// The same, unless it is there already.
    fn renew(&self, r: &Row) {
        if self
            .ivars()
            .get()
            .is_some_and(|p| *p.face.borrow() != r.face())
        {
            self.show(r);
        }
    }

    fn show(&self, r: &Row) {
        let Some(p) = self.ivars().get() else { return };
        *p.face.borrow_mut() = r.face();
        let place = r.path.clone().filter(|_| r.reveal);
        let show = self.need(&p.reveal, place.is_some() && !r.wrap, || {
            icon_button("folder", "Show in Finder", || {})
        });
        if let (Some(b), Some(f)) = (show, place.clone()) {
            on(&b, move || reveal(&f));
        }
        let leads = r.go.is_some() || (r.wrap && place.is_some());
        if let Some(b) = self.need(&p.go, leads, || button("", || {})) {
            let lead = |title: &str, name: &str| {
                retitle(&b, title);
                hint(&b, name);
                b.setAccessibilityLabel(Some(&ns(&format!("{}, {}", tr(name), r.title))));
                b.setAccessibilityIdentifier(Some(&ns(name)));
            };
            if let Some((name, url)) = r.go {
                lead("Open", name);
                on(&b, move || open_url(url));
            } else if let Some(f) = place {
                lead("Show", "Show in Finder");
                on(&b, move || reveal(&f));
            }
        }
        p.wrap.set(r.wrap && !r.sub.is_empty());
        p.sub
            .setMaximumNumberOfLines(if p.wrap.get() { 0 } else { 1 });
        p.sub.setLineBreakMode(if p.wrap.get() {
            NSLineBreakMode::ByWordWrapping
        } else {
            NSLineBreakMode::ByTruncatingTail
        });
        let tick = self.need(&p.check, r.check.is_some(), || checkbox("", false, |_| {}));
        if let (Some(b), Some(c)) = (tick, r.check) {
            b.setAllowsMixedState(c == Check::Mixed);
            b.setState(match c {
                Check::Off => NSControlStateValueOff,
                Check::On => NSControlStateValueOn,
                Check::Mixed => NSControlStateValueMixed,
            });
            b.setEnabled(!r.fixed);
            b.setAccessibilityLabel(Some(&ns(&r.title)));
        }
        let (img, tint) = match &r.icon {
            Icon::None => (None, None),
            Icon::Symbol(s) => (
                symbol_sized(s, if r.sub.is_empty() { 15.0 } else { 20.0 }),
                Some(NSColor::controlAccentColor()),
            ),
            Icon::Plain(s) => (
                symbol_sized(s, if r.big() { 20.0 } else { 14.0 }),
                Some(NSColor::secondaryLabelColor()),
            ),
            Icon::Warn(s) => (
                symbol_sized(s, if r.big() { 20.0 } else { 14.0 }),
                Some(NSColor::systemOrangeColor()),
            ),
            Icon::File(f) => (Some(file_icon(f, 32.0)), None),
        };
        p.big.set(r.big());
        p.image.setHidden(img.is_none());
        p.image.setImage(img.as_deref());
        *p.tint.borrow_mut() = tint;
        self.paint();
        set_name(&p.title, &r.title);
        p.title.setFont(Some(&font(if r.strong {
            Style::Head
        } else {
            Style::Body
        })));
        p.title.setTextColor(Some(&*if r.fixed && !r.strong {
            NSColor::secondaryLabelColor()
        } else {
            NSColor::labelColor()
        }));
        p.sub.setHidden(r.sub.is_empty());
        set_name(&p.sub, &r.sub);
        let tip = if !r.tip.is_empty() {
            format!("{}\n{}", r.title, r.tip)
        } else if r.sub.is_empty() {
            r.title.clone()
        } else {
            format!("{}\n{}", r.title, r.sub)
        };
        self.setToolTip(Some(&ns(&tip)));
        self.setNeedsLayout(true);
    }
}

pub struct Column {
    pub title: &'static str,
    pub width: f64,
    pub right: bool,
}

pub const fn col(title: &'static str, width: f64, right: bool) -> Column {
    Column {
        title,
        width,
        right,
    }
}

type On<T> = RefCell<Option<Rc<dyn Fn(T)>>>;

#[derive(Default)]
pub struct Events {
    pub check: On<(String, bool)>,
    pub select: On<Vec<String>>,
    /// Return or a double click.
    pub open: On<String>,
    /// More entries for the context menu.
    pub menu: Slot<RowMenu>,
}

#[derive(Default)]
pub struct State {
    all: RefCell<Vec<Row>>,
    top: RefCell<Vec<Retained<Item>>>,
    query: RefCell<String>,
    quiet: Flag<bool>,
    sidebar: Flag<bool>,
    /// The values change every few seconds.
    live: Flag<bool>,
    sort: Flag<Option<(usize, bool)>>,
    /// The width the rows were last measured for.
    wide: Flag<f64>,
    events: Events,
    view: OnceCell<objc2::rc::Weak<Outline>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlListSource"]
    #[ivars = State]
    pub struct Source;

    unsafe impl NSObjectProtocol for Source {}

    unsafe impl NSOutlineViewDataSource for Source {
        #[unsafe(method(outlineView:numberOfChildrenOfItem:))]
        fn count(&self, _v: &NSOutlineView, item: Option<&AnyObject>) -> isize {
            match item.and_then(|i| i.downcast_ref::<Item>()) {
                Some(i) => i.ivars().kids.borrow().len() as isize,
                None => self.ivars().top.borrow().len() as isize,
            }
        }

        #[unsafe(method_id(outlineView:child:ofItem:))]
        fn child(
            &self,
            _v: &NSOutlineView,
            n: isize,
            item: Option<&AnyObject>,
        ) -> Retained<AnyObject> {
            let i = match item.and_then(|i| i.downcast_ref::<Item>()) {
                Some(i) => i.ivars().kids.borrow().get(n as usize).cloned(),
                None => self.ivars().top.borrow().get(n as usize).cloned(),
            };
            Retained::into_super(Retained::into_super(i.unwrap_or_else(Item::new)))
        }

        #[unsafe(method(outlineView:isItemExpandable:))]
        fn expandable(&self, _v: &NSOutlineView, item: &AnyObject) -> bool {
            item.downcast_ref::<Item>()
                .is_some_and(|i| !i.ivars().kids.borrow().is_empty())
        }

        #[unsafe(method(outlineView:sortDescriptorsDidChange:))]
        fn sorted(&self, v: &NSOutlineView, _old: &NSArray<NSSortDescriptor>) {
            let s = v
                .sortDescriptors()
                .firstObject()
                .and_then(|d| Some((d.key()?.to_string().parse::<usize>().ok()?, d.ascending())));
            self.ivars().sort.set(s);
            self.rebuild();
        }
    }

    unsafe impl NSControlTextEditingDelegate for Source {}

    unsafe impl NSOutlineViewDelegate for Source {
        #[unsafe(method_id(outlineView:viewForTableColumn:item:))]
        fn cell(
            &self,
            v: &NSOutlineView,
            c: Option<&NSTableColumn>,
            item: &AnyObject,
        ) -> Option<Retained<NSView>> {
            self.make(v, c, item)
        }

        #[unsafe(method(outlineView:heightOfRowByItem:))]
        fn tall(&self, v: &NSOutlineView, item: &AnyObject) -> f64 {
            let width = v.tableColumns().firstObject().map_or(360.0, |c| c.width());
            item.downcast_ref::<Item>()
                .map_or(30.0, |i| i.ivars().row.borrow().height(width))
        }

        #[unsafe(method(outlineView:isGroupItem:))]
        fn is_head(&self, _v: &NSOutlineView, item: &AnyObject) -> bool {
            item.downcast_ref::<Item>()
                .is_some_and(|i| i.ivars().row.borrow().head)
        }

        #[unsafe(method(outlineView:shouldSelectItem:))]
        fn may_select(&self, _v: &NSOutlineView, item: &AnyObject) -> bool {
            item.downcast_ref::<Item>()
                .is_some_and(|i| !i.ivars().row.borrow().head)
        }

        #[unsafe(method(outlineView:shouldShowOutlineCellForItem:))]
        fn may_fold(&self, _v: &NSOutlineView, _item: &AnyObject) -> bool {
            !self.ivars().sidebar.get()
        }

        #[unsafe(method_id(outlineView:typeSelectStringForTableColumn:item:))]
        fn type_select(
            &self,
            _v: &NSOutlineView,
            _c: Option<&NSTableColumn>,
            item: &AnyObject,
        ) -> Option<Retained<NSString>> {
            item.downcast_ref::<Item>()
                .map(|i| ns(&i.ivars().row.borrow().title))
        }

        #[unsafe(method(outlineViewSelectionDidChange:))]
        fn selected(&self, _n: &NSNotification) {
            let s = self.ivars();
            if s.quiet.get() {
                return;
            }
            let f = s.events.select.borrow().clone();
            if let Some(f) = f {
                f(self.rows().into_iter().map(|r| r.key).collect());
            }
        }
    }

    unsafe impl NSMenuDelegate for Source {
        #[unsafe(method(menuNeedsUpdate:))]
        fn fill_menu(&self, m: &NSMenu) {
            m.removeAllItems();
            let Some(v) = self.view() else { return };
            let mouse = NSApplication::sharedApplication(mtm())
                .currentEvent()
                .is_some_and(|e| {
                    matches!(
                        e.r#type(),
                        NSEventType::RightMouseDown | NSEventType::LeftMouseDown
                    )
                });
            // Opened from the keyboard, the menu is for the selected row.
            let n = match v.clickedRow() {
                n if n < 0 && !mouse => v.selectedRow(),
                n => n,
            };
            if n < 0 {
                return;
            }
            if !v.selectedRowIndexes().containsIndex(n as usize) {
                v.selectRowIndexes_byExtendingSelection(
                    &NSIndexSet::indexSetWithIndex(n as usize),
                    false,
                );
            }
            let Some(r) = self.rows().into_iter().next() else {
                return;
            };
            let f = self.ivars().events.menu.borrow().clone();
            let extra = f.map(|f| f(&r)).unwrap_or_default();
            let any = !extra.is_empty();
            extra.iter().for_each(|i| m.addItem(i));
            if r.path.is_some() {
                if any {
                    m.addItem(&separator_item());
                }
                super::path_menu(self.rows().into_iter().filter_map(|r| r.path).collect())
                    .iter()
                    .for_each(|i| m.addItem(i));
            }
        }
    }
);

impl Source {
    fn make(
        &self,
        v: &NSOutlineView,
        c: Option<&NSTableColumn>,
        item: &AnyObject,
    ) -> Option<Retained<NSView>> {
        let i = item.downcast_ref::<Item>()?;
        let r = i.ivars().row.borrow();
        if r.head {
            let l = label("", Style::Small);
            set_name(&l, &r.title);
            let t = NSTableCellView::new(mtm());
            fill(&l, &t, [4.0, 2.0, 2.0, 2.0]);
            return Some(Retained::into_super(t));
        }
        let c = c?;
        let id = c.identifier();
        let n: usize = id.to_string().parse().ok()?;
        // SAFETY: reuse by identifier; no owner is needed.
        let old = unsafe { v.makeViewWithIdentifier_owner(&id, None) };
        if n == 0 {
            let t = old
                .and_then(|o| o.downcast::<TitleCell>().ok())
                .unwrap_or_else(|| {
                    let t = TitleCell::new();
                    t.setIdentifier(Some(&id));
                    t
                });
            t.show(&r);
            if let Some(c) = t.ivars().get().and_then(|p| shown(&p.check)) {
                let (me, it) = (objc2::rc::Weak::from_retained(&retain(self)), retain(i));
                let b = objc2::rc::Weak::from_retained(c);
                on(c, move || {
                    if let (Some(me), Some(b)) = (me.load(), b.load()) {
                        let key = it.ivars().row.borrow().key.clone();
                        me.checked(key, b.state() != NSControlStateValueOff);
                    }
                });
            }
            return Some(Retained::into_super(Retained::into_super(t)));
        }
        let t = old
            .and_then(|o| o.downcast::<NSTableCellView>().ok())
            .unwrap_or_else(|| {
                let t = NSTableCellView::new(mtm());
                let l = label("", Style::Body);
                l.setFont(Some(&digits(12.0)));
                l.setTextColor(Some(&NSColor::secondaryLabelColor()));
                l.setAlignment(c.headerCell().alignment());
                t.addSubview(&l);
                l.setTranslatesAutoresizingMaskIntoConstraints(false);
                activate(&[
                    l.leadingAnchor()
                        .constraintEqualToAnchor_constant(&t.leadingAnchor(), 2.0),
                    l.trailingAnchor()
                        .constraintEqualToAnchor_constant(&t.trailingAnchor(), -2.0),
                    l.centerYAnchor()
                        .constraintEqualToAnchor(&t.centerYAnchor()),
                ]);
                // SAFETY: the label is a subview of the cell.
                unsafe { t.setTextField(Some(&l)) };
                t.setIdentifier(Some(&id));
                t
            });
        value(&t, &r, n);
        Some(Retained::into_super(t))
    }

    /// Writes new values into the cells that are there.
    fn renew(&self, v: &Outline) {
        let r = v.rowsInRect(v.preparedContentRect());
        for n in r.location..r.location + r.length {
            let Some(i) = self.at(n) else { continue };
            let row = i.ivars().row.borrow();
            for c in 0..v.numberOfColumns() {
                let cell = v.viewAtColumn_row_makeIfNecessary(c, n as isize, false);
                match cell.map(|x| x.downcast::<TitleCell>()) {
                    Some(Ok(t)) => t.renew(&row),
                    Some(Err(x)) => {
                        if let Ok(t) = x.downcast::<NSTableCellView>() {
                            value(&t, &row, c as usize);
                        }
                    }
                    None => {}
                }
            }
        }
    }

    /// Turns the rows below `parent` from the old into the new order, and leaves alone those that
    /// stay where they are.
    fn shift(v: &Outline, parent: Option<&Item>, old: &[Retained<Item>], new: &[Retained<Item>]) {
        let at = |l: &[Retained<Item>]| l.iter().map(Retained::as_ptr).collect::<Vec<_>>();
        let parent = parent.map(|p| p as &AnyObject);
        let none = NSTableViewAnimationOptions::EffectNone;
        let (gone, steps) = steps(&at(old), &at(new));
        if !gone.is_empty() {
            let set = NSMutableIndexSet::new();
            gone.into_iter().for_each(|n| set.addIndex(n));
            // SAFETY: the parent belongs to this outline.
            unsafe { v.removeItemsAtIndexes_inParent_withAnimation(&set, parent, none) };
        }
        for s in steps {
            // SAFETY: as above.
            unsafe {
                match s {
                    Step::Move(a, b) => v.moveItemAtIndex_inParent_toIndex_inParent(
                        a as isize, parent, b as isize, parent,
                    ),
                    Step::Insert(n) => v.insertItemsAtIndexes_inParent_withAnimation(
                        &NSIndexSet::indexSetWithIndex(n),
                        parent,
                        none,
                    ),
                }
            }
        }
    }

    fn view(&self) -> Option<Retained<Outline>> {
        self.ivars().view.get().and_then(objc2::rc::Weak::load)
    }

    fn checked(&self, key: String, on: bool) {
        let f = self.ivars().events.check.borrow().clone();
        if let Some(f) = f {
            f((key, on));
        }
    }

    fn at(&self, n: usize) -> Option<Retained<Item>> {
        self.view()?.itemAtRow(n as isize)?.downcast::<Item>().ok()
    }

    /// The selected rows.
    fn rows(&self) -> Vec<Row> {
        let Some(v) = self.view() else { return vec![] };
        let set = v.selectedRowIndexes();
        (0..v.numberOfRows() as usize)
            .filter(|n| set.containsIndex(*n))
            .filter_map(|n| self.at(n))
            .map(|i| i.ivars().row.borrow().clone())
            .collect()
    }

    fn arrange(&self, rows: &[Row]) -> Vec<Row> {
        let q = self.ivars().query.borrow();
        let mut v: Vec<Row> = rows
            .iter()
            .filter_map(|r| {
                if q.is_empty() || r.matches(&q) {
                    return Some(Row {
                        kids: if q.is_empty() {
                            self.arrange(&r.kids)
                        } else {
                            r.kids.clone()
                        },
                        ..r.clone()
                    });
                }
                let kids = self.arrange(&r.kids);
                (!kids.is_empty()).then(|| Row {
                    kids,
                    open: true,
                    ..r.clone()
                })
            })
            .collect();
        if let Some((c, up)) = self.ivars().sort.get() {
            v.sort_by(|a, b| {
                let o = match (a.order.get(c), b.order.get(c)) {
                    (Some(x), Some(y)) if c > 0 => x.total_cmp(y),
                    _ if c > 0 => a.cols.get(c - 1).cmp(&b.cols.get(c - 1)),
                    _ => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
                };
                if up { o } else { o.reverse() }
            });
        }
        v
    }

    fn rebuild(&self) {
        let Some(v) = self.view() else { return };
        let s = self.ivars();
        let rows = self.arrange(&s.all.borrow());
        let mut same = true;
        let mut old = HashMap::new();
        fn index(l: &[Retained<Item>], m: &mut HashMap<String, Retained<Item>>) {
            for i in l {
                m.insert(i.ivars().row.borrow().key.clone(), i.clone());
                index(&i.ivars().kids.borrow(), m);
            }
        }
        index(&s.top.borrow(), &mut old);
        let mut fresh = Vec::new();
        fn build(
            rows: Vec<Row>,
            before: &[Retained<Item>],
            old: &HashMap<String, Retained<Item>>,
            same: &mut bool,
            fresh: &mut Vec<Retained<Item>>,
        ) -> Vec<Retained<Item>> {
            *same &= rows.len() == before.len();
            rows.into_iter()
                .enumerate()
                .map(|(n, mut r)| {
                    let kids = std::mem::take(&mut r.kids);
                    let it = old.get(&r.key).cloned();
                    *same &= it.is_some()
                        && before
                            .get(n)
                            .is_some_and(|b| b.ivars().row.borrow().key == r.key);
                    let it = it.unwrap_or_else(|| {
                        let i = Item::new();
                        if r.open {
                            fresh.push(i.clone());
                        }
                        i
                    });
                    // Taller rows need a full reload.
                    *same &= it.ivars().row.borrow().sub.is_empty() == r.sub.is_empty();
                    *it.ivars().row.borrow_mut() = r;
                    let prev = it.ivars().kids.borrow().clone();
                    let new = build(kids, &prev, old, same, fresh);
                    *it.ivars().kids.borrow_mut() = new;
                    it
                })
                .collect()
        }
        let before = s.top.borrow().clone();
        // Unfolded rows with what was in them, and rows that could not be unfolded.
        let live = s.live.get() && !before.is_empty();
        let (mut open, mut flat) = (vec![], vec![]);
        for i in before.iter().filter(|_| live) {
            let kids = i.ivars().kids.borrow();
            if kids.is_empty() {
                flat.push(i.clone());
            // SAFETY: the item belongs to this outline.
            } else if unsafe { v.isItemExpanded(Some(i)) } {
                open.push((i.clone(), kids.clone()));
            }
        }
        let folds = |i: &Retained<Item>| !i.ivars().kids.borrow().is_empty();
        let could: Vec<_> = before
            .iter()
            .filter(|i| live && folds(i))
            .cloned()
            .collect();
        let new = build(rows, &before, &old, &mut same, &mut fresh);
        let picked: Vec<String> = self.rows().into_iter().map(|r| r.key).collect();
        *s.top.borrow_mut() = new.clone();
        s.quiet.set(true);
        // Two rows with one key would be one row at two places.
        let mut once = std::collections::HashSet::new();
        let live = live && new.iter().all(|i| once.insert(Retained::as_ptr(i)));
        if live && fresh.is_empty() {
            if !same {
                // Rows that slide over each other every few seconds cannot be read.
                NSAnimationContext::beginGrouping();
                NSAnimationContext::currentContext().setDuration(0.0);
                v.beginUpdates();
                for (i, kids) in &open {
                    Self::shift(&v, Some(i), kids, &i.ivars().kids.borrow());
                }
                Self::shift(&v, None, &before, &new);
                v.endUpdates();
                NSAnimationContext::endGrouping();
                // Only now does the triangle in front come or go.
                let turned = flat.iter().filter(|i| folds(i));
                for i in turned.chain(could.iter().filter(|i| !folds(i))) {
                    // SAFETY: the item belongs to this outline, or is ignored.
                    unsafe { v.reloadItem_reloadChildren(Some(i), true) };
                }
            }
            self.renew(&v);
        } else if same {
            // Only values changed: update what is on screen, keep focus and scrolling untouched.
            let r = v.rowsInRect(v.visibleRect());
            let all = NSIndexSet::indexSetWithIndexesInRange(r);
            v.reloadDataForRowIndexes_columnIndexes(
                &all,
                &NSIndexSet::indexSetWithIndexesInRange(NSRange::new(
                    0,
                    v.numberOfColumns() as usize,
                )),
            );
        } else {
            v.reloadData();
            for i in fresh {
                // SAFETY: the item belongs to this outline.
                unsafe { v.expandItem(Some(&i)) };
            }
            let set = NSMutableIndexSet::new();
            for n in 0..v.numberOfRows() as usize {
                if self
                    .at(n)
                    .is_some_and(|i| picked.contains(&i.ivars().row.borrow().key))
                {
                    set.addIndex(n);
                }
            }
            v.selectRowIndexes_byExtendingSelection(&set, false);
        }
        s.quiet.set(false);
        let now: Vec<String> = self.rows().into_iter().map(|r| r.key).collect();
        if now != picked {
            let f = s.events.select.borrow().clone();
            if let Some(f) = f {
                f(now);
            }
        }
    }
}

/// Shows a value in a cell of its column.
fn value(t: &NSTableCellView, r: &Row, n: usize) {
    // SAFETY: the outlet is set when the cell is made.
    if let Some(l) = unsafe { t.textField() } {
        let s = r.cols.get(n.wrapping_sub(1)).map_or("", String::as_str);
        if l.stringValue().to_string() != s || l.toolTip().is_none() {
            l.setStringValue(&ns(s));
            l.setToolTip(Some(&ns(s)));
        }
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    /// From a place to the place it has afterwards.
    Move(usize, usize),
    Insert(usize),
}

/// How one order becomes another: what to take out first, and then what to do one after the other.
/// As many rows as possible stay where they are.
fn steps<T: Copy + Eq + std::hash::Hash>(old: &[T], new: &[T]) -> (Vec<usize>, Vec<Step>) {
    let target: HashMap<T, usize> = new.iter().enumerate().map(|(n, k)| (*k, n)).collect();
    let gone = (0..old.len())
        .filter(|n| !target.contains_key(&old[*n]))
        .collect();
    let mut now: Vec<T> = old
        .iter()
        .copied()
        .filter(|k| target.contains_key(k))
        .collect();
    // The longest run of rows that are in the right order already.
    let places: Vec<usize> = now.iter().map(|k| target[k]).collect();
    let (mut ends, mut before): (Vec<usize>, Vec<Option<usize>>) = (vec![], vec![]);
    for (n, p) in places.iter().enumerate() {
        let len = ends.partition_point(|e| places[*e] < *p);
        before.push(len.checked_sub(1).map(|l| ends[l]));
        match ends.get_mut(len) {
            Some(e) => *e = n,
            None => ends.push(n),
        }
    }
    let mut stays = std::collections::HashSet::new();
    let mut n = ends.last().copied();
    while let Some(x) = n {
        stays.insert(now[x]);
        n = before[x];
    }
    let here: std::collections::HashSet<T> = now.iter().copied().collect();
    let mut steps = vec![];
    // Where the row before this one is.
    let mut last: Option<T> = None;
    for k in new {
        let place = |now: &[T], k: T| now.iter().position(|x| *x == k);
        if !stays.contains(k) {
            let from = here.contains(k).then(|| place(&now, *k)).flatten();
            if let Some(f) = from {
                now.remove(f);
            }
            let to = last.and_then(|l| place(&now, l)).map_or(0, |n| n + 1);
            now.insert(to, *k);
            match from {
                Some(f) if f != to => steps.push(Step::Move(f, to)),
                Some(_) => {}
                None => steps.push(Step::Insert(to)),
            }
        }
        last = Some(*k);
    }
    debug_assert!(now.iter().eq(new.iter()));
    (gone, steps)
}

define_class!(
    #[unsafe(super(NSOutlineView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlOutline"]
    #[ivars = OnceCell<Retained<Source>>]
    pub struct Outline;

    impl Outline {
        /// The first column takes exactly the width that is left, also after another column was resized.
        #[unsafe(method(layout))]
        fn layout(&self) {
            if let Some(clip) = self.enclosingScrollView().map(|s| s.contentView().bounds().size.width)
                && let Some(c) = self.tableColumns().firstObject()
            {
                let w = (c.width() + clip - self.frame().size.width).max(c.minWidth());
                if clip > 0.0 && (w - c.width()).abs() > 0.5 {
                    c.setWidth(w);
                }
                if let Some(s) = self.ivars().get()
                    && s.ivars().wide.replace(c.width()) != c.width()
                {
                    s.wrap_again(self);
                }
            }
            // SAFETY: calling the overridden method.
            unsafe { msg_send![super(self), layout] }
        }

        /// Keeps the triangle in the middle of rows with two lines.
        #[unsafe(method(frameOfOutlineCellAtRow:))]
        fn triangle(&self, row: isize) -> NSRect {
            // SAFETY: calling the overridden method.
            let mut r: NSRect = unsafe { msg_send![super(self), frameOfOutlineCellAtRow: row] };
            if r.size.height > 0.0 {
                let all = self.rectOfRow(row);
                r.origin.y = all.origin.y + ((all.size.height - r.size.height) / 2.0).floor();
            }
            r
        }

        #[unsafe(method(keyDown:))]
        fn key(&self, e: &NSEvent) {
            let k = e.charactersIgnoringModifiers().map(|s| s.to_string()).unwrap_or_default();
            let plain = !e.modifierFlags().intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Option | NSEventModifierFlags::Control);
            let Some(s) = self.ivars().get() else { return };
            match k.as_str() {
                " " if plain => {
                    let rows = s.rows();
                    if rows.iter().any(|r| r.check.is_some()) {
                        let on = rows.iter().any(|r| r.check != Some(Check::On) && !r.fixed);
                        for r in rows.into_iter().filter(|r| r.check.is_some() && !r.fixed) {
                            s.checked(r.key, on);
                        }
                    } else {
                        super::quick_look();
                    }
                }
                "\r" if plain => s.open(),
                // SAFETY: calling the overridden method.
                _ => unsafe { msg_send![super(self), keyDown: e] },
            }
        }

        /// Copies the paths, or the titles, of the selected rows.
        #[unsafe(method(copy:))]
        fn copy(&self, _s: Option<&AnyObject>) {
            let rows = self.ivars().get().map(|s| s.rows()).unwrap_or_default();
            let t: Vec<String> = rows.into_iter().map(|r| r.path.map_or(r.title, |p| p.display().to_string())).collect();
            if !t.is_empty() {
                copy_text(&t.join("\n"));
            }
        }
    }
);

impl Source {
    /// Text that wraps needs another height in another width.
    fn wrap_again(&self, v: &Outline) {
        let rows = NSMutableIndexSet::new();
        for n in 0..v.numberOfRows() as usize {
            if self.at(n).is_some_and(|i| i.ivars().row.borrow().wrap) {
                rows.addIndex(n);
            }
        }
        if rows.count() > 0 {
            v.noteHeightOfRowsWithIndexesChanged(&rows);
        }
    }

    fn open(&self) {
        let f = self.ivars().events.open.borrow().clone();
        if let (Some(f), Some(r)) = (f, self.rows().into_iter().next()) {
            f(r.key);
        }
    }
}

#[derive(Clone)]
pub struct List {
    pub scroll: Retained<NSScrollView>,
    pub view: Retained<Outline>,
    src: Retained<Source>,
}

impl List {
    /// `name` is read by VoiceOver. The first column takes the remaining width.
    pub fn new(name: &str, title: &str, cols: &[Column], many: bool) -> Self {
        let src = Source::alloc(mtm()).set_ivars(State::default());
        // SAFETY: plain init of NSObject.
        let src: Retained<Source> = unsafe { msg_send![super(src), init] };
        let view = Outline::alloc(mtm()).set_ivars(OnceCell::new());
        // SAFETY: plain init of a view.
        let view: Retained<Outline> =
            unsafe { msg_send![super(view), initWithFrame: rect(0.0, 0.0, 400.0, 300.0)] };
        let _ = view.ivars().set(src.clone());
        let _ = src.ivars().view.set(objc2::rc::Weak::from_retained(&view));
        let first = col("", 0.0, false);
        for (n, c) in std::iter::once(&first).chain(cols).enumerate() {
            let t =
                NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm()), &ns(&n.to_string()));
            t.setTitle(&ns(&tr(if n == 0 { title } else { c.title })));
            if n == 0 {
                t.setMinWidth(120.0);
                t.setWidth(360.0);
                t.setResizingMask(
                    NSTableColumnResizingOptions::AutoresizingMask
                        | NSTableColumnResizingOptions::UserResizingMask,
                );
            } else {
                t.setWidth(c.width);
                t.setMinWidth(c.width.min(60.0));
                t.setResizingMask(NSTableColumnResizingOptions::UserResizingMask);
            }
            if c.right {
                t.headerCell().setAlignment(NSTextAlignment::Right);
            }
            t.setSortDescriptorPrototype(Some(&NSSortDescriptor::sortDescriptorWithKey_ascending(
                Some(&ns(&n.to_string())),
                !c.right,
            )));
            view.addTableColumn(&t);
            if n == 0 {
                // SAFETY: the column was just added.
                unsafe { view.setOutlineTableColumn(Some(&t)) };
            }
        }
        view.setColumnAutoresizingStyle(
            NSTableViewColumnAutoresizingStyle::FirstColumnOnlyAutoresizingStyle,
        );
        view.setStyle(NSTableViewStyle::Inset);
        view.setAllowsMultipleSelection(many);
        view.setAutosaveExpandedItems(false);
        view.setIndentationPerLevel(18.0);
        view.setAccessibilityLabel(Some(&ns(&tr(name))));
        view.setAccessibilityIdentifier(Some(&ns(name)));
        if title.is_empty() {
            view.setHeaderView(None);
        }
        // SAFETY: the source lives as long as the view, which holds it.
        unsafe {
            view.setDataSource(Some(ProtocolObject::from_ref(&*src)));
            view.setDelegate(Some(ProtocolObject::from_ref(&*src)));
            let m = NSMenu::new(mtm());
            m.setDelegate(Some(ProtocolObject::from_ref(&*src)));
            view.setMenu(Some(&m));
            let me = objc2::rc::Weak::from_retained(&src);
            let t = Target::new(
                move |_| {
                    if let Some(s) = me.load()
                        && s.view().is_some_and(|v| v.clickedRow() >= 0)
                    {
                        s.open();
                    }
                },
                None,
            );
            keep(&view, &t);
            view.setTarget(Some(&t));
            view.setDoubleAction(Some(objc2::sel!(fire:)));
        }
        let scroll = NSScrollView::new(mtm());
        scroll.setHasVerticalScroller(true);
        scroll.setHasHorizontalScroller(false);
        scroll.setDocumentView(Some(&view));
        scroll.setDrawsBackground(false);
        view.setBackgroundColor(&NSColor::clearColor());
        Self { scroll, view, src }
    }

    /// The same list as a source list, for the sidebar.
    pub fn sidebar(name: &str) -> Self {
        let l = Self::new(name, "", &[], false);
        l.src.ivars().sidebar.set(true);
        l.view.setStyle(NSTableViewStyle::SourceList);
        l.view.setFloatsGroupRows(false);
        l.view.setIndentationPerLevel(0.0);
        // SAFETY: removes the menu.
        unsafe { l.view.setMenu(None) };
        l
    }

    pub fn set(&self, rows: Vec<Row>) {
        let s = self.src.ivars();
        let rows = if is_vi() {
            rows.into_iter().map(Row::local).collect()
        } else {
            rows
        };
        if *s.all.borrow() == rows {
            return;
        }
        *s.all.borrow_mut() = rows;
        self.src.rebuild();
    }

    /// For values that change every few seconds: only rows that change place are touched.
    pub fn live(&self) {
        self.src.ivars().live.set(true);
    }

    pub fn filter(&self, q: &str) {
        let q = q.trim().to_lowercase();
        if *self.src.ivars().query.borrow() != q {
            *self.src.ivars().query.borrow_mut() = q;
            self.src.rebuild();
        }
    }

    /// Sorted by a column until the user clicks another one.
    pub fn sort(&self, column: usize, up: bool) {
        let d =
            NSSortDescriptor::sortDescriptorWithKey_ascending(Some(&ns(&column.to_string())), up);
        self.view
            .setSortDescriptors(&NSArray::from_retained_slice(&[d]));
    }

    pub fn selected(&self) -> Vec<Row> {
        self.src.rows()
    }

    pub fn shown(&self) -> usize {
        self.view.numberOfRows() as usize
    }

    /// How high all rows are together in a list of this width.
    pub fn height(&self, width: f64) -> f64 {
        let s = self.src.ivars();
        // What the inset style takes on both sides, and the gap between rows.
        let one = |i: &Retained<Item>| i.ivars().row.borrow().height(width - 32.0) + 2.0;
        s.top.borrow().iter().map(one).sum()
    }

    pub fn select(&self, key: &str) -> bool {
        for n in 0..self.shown() {
            if self
                .src
                .at(n)
                .is_some_and(|i| i.ivars().row.borrow().key == key)
            {
                self.view.selectRowIndexes_byExtendingSelection(
                    &NSIndexSet::indexSetWithIndex(n),
                    false,
                );
                self.view.scrollRowToVisible(n as isize);
                return true;
            }
        }
        false
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.selected().into_iter().filter_map(|r| r.path).collect()
    }

    pub fn on_check(&self, f: impl Fn(String, bool) + 'static) {
        *self.src.ivars().events.check.borrow_mut() = Some(Rc::new(move |(k, o)| f(k, o)));
    }
    pub fn on_select(&self, f: impl Fn(Vec<String>) + 'static) {
        *self.src.ivars().events.select.borrow_mut() = Some(Rc::new(f));
    }
    pub fn on_open(&self, f: impl Fn(String) + 'static) {
        *self.src.ivars().events.open.borrow_mut() = Some(Rc::new(f));
    }
    /// One click is enough, also on what is selected already.
    pub fn on_press(&self, f: impl Fn(String) + 'static) {
        self.on_open(f);
        // SAFETY: the target of the double click answers to it.
        unsafe { self.view.setAction(Some(objc2::sel!(fire:))) };
    }
    pub fn on_menu(&self, f: impl Fn(&Row) -> Vec<Retained<NSMenuItem>> + 'static) {
        *self.src.ivars().events.menu.borrow_mut() = Some(Rc::new(f));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Does what the steps say.
    fn walk(old: &[u32], new: &[u32]) -> (Vec<u32>, usize) {
        let (gone, steps) = steps(old, new);
        let mut v: Vec<u32> = (0..old.len())
            .filter(|n| !gone.contains(n))
            .map(|n| old[n])
            .collect();
        let count = steps.len();
        for s in steps {
            match s {
                Step::Move(a, b) => {
                    let k = v.remove(a);
                    v.insert(b, k);
                }
                Step::Insert(n) => v.insert(n, *new.iter().find(|k| !v.contains(k)).unwrap()),
            }
        }
        (v, count)
    }

    #[test]
    fn one_order_becomes_another() {
        let all: Vec<u32> = (0..60).collect();
        // One row from the top to the end is one step, not sixty.
        let mut down = all.clone();
        let first = down.remove(0);
        down.push(first);
        assert_eq!(walk(&all, &down), (down.clone(), 1));
        assert_eq!(walk(&all, &all), (all.clone(), 0));
        assert_eq!(walk(&[], &all), (all.clone(), 60));
        assert_eq!(walk(&all, &[]), (vec![], 0));
        let mut x = 7u32;
        let mut order = all;
        for _ in 0..200 {
            let mut next = order.clone();
            for _ in 0..9 {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let (a, b) = (x as usize >> 8, x as usize >> 16);
                match x >> 5 & 3 {
                    0 if next.len() > 5 => {
                        next.remove(a % next.len());
                    }
                    1 => next.insert(a % next.len(), x | 1 << 31),
                    _ => {
                        let k = next.remove(a % next.len());
                        next.insert(b % (next.len() + 1), k);
                    }
                }
            }
            next.dedup();
            let mut seen = std::collections::HashSet::new();
            next.retain(|k| seen.insert(*k));
            assert_eq!(walk(&order, &next).0, next);
            order = next;
        }
    }
}
