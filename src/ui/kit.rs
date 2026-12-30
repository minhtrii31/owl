//! Small helpers around AppKit: closures as actions, background work, layout and text.
use crate::i18n::tr;
use crate::ui::app;
use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_quartz_core::*;
use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

pub type View = Retained<NSView>;

pub fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("the interface runs on the main thread")
}

/// A handler that is set after its view was made.
pub type Slot<F> = std::cell::RefCell<Option<std::rc::Rc<F>>>;

pub fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

pub fn size(w: f64, h: f64) -> NSSize {
    NSSize::new(w, h)
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), size(w, h))
}

// ---- actions ----

pub struct Action {
    run: Box<dyn Fn(&AnyObject)>,
    on: Option<Box<dyn Fn() -> bool>>,
}

define_class!(
    /// Turns a closure into the target of a control or menu item.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlTarget"]
    #[ivars = Action]
    pub struct Target;

    impl Target {
        #[unsafe(method(fire:))]
        fn fire(&self, sender: &AnyObject) {
            (self.ivars().run)(sender);
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate(&self, _item: &NSMenuItem) -> bool {
            self.ivars().on.as_ref().is_none_or(|f| f())
        }

        #[unsafe(method(validateToolbarItem:))]
        fn validate_tool(&self, _item: &NSToolbarItem) -> bool {
            self.ivars().on.as_ref().is_none_or(|f| f())
        }
    }
);

impl Target {
    pub fn new(
        run: impl Fn(&AnyObject) + 'static,
        on: Option<Box<dyn Fn() -> bool>>,
    ) -> Retained<Self> {
        let t = Self::alloc(mtm()).set_ivars(Action {
            run: Box::new(run),
            on,
        });
        // SAFETY: plain init of NSObject.
        unsafe { msg_send![super(t), init] }
    }
}

/// Keeps `what` alive as long as `owner`. AppKit does not retain targets, delegates or data sources.
pub fn keep(owner: &AnyObject, what: &AnyObject) {
    // SAFETY: both are live objects; every kept object uses its own address as the key.
    unsafe {
        objc2::ffi::objc_setAssociatedObject(
            std::ptr::from_ref(owner).cast_mut(),
            std::ptr::from_ref(what).cast(),
            std::ptr::from_ref(what).cast_mut(),
            objc2::ffi::OBJC_ASSOCIATION_RETAIN_NONATOMIC,
        );
    }
}

pub fn on(c: &NSControl, f: impl Fn() + 'static) {
    let t = Target::new(move |_| f(), None);
    keep(c, &t);
    // SAFETY: `fire:` takes one object argument and the target lives as long as the control.
    unsafe {
        c.setTarget(Some(&t));
        c.setAction(Some(sel!(fire:)));
    }
}

pub fn menu_item(title: &str, key: &str, f: impl Fn() + 'static) -> Retained<NSMenuItem> {
    item_if(title, key, f, None)
}

pub fn item_if(
    title: &str,
    key: &str,
    f: impl Fn() + 'static,
    on: Option<Box<dyn Fn() -> bool>>,
) -> Retained<NSMenuItem> {
    let t = Target::new(move |_| f(), on);
    // SAFETY: as in `on`.
    unsafe {
        let i = NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm()),
            &ns(&tr(title)),
            Some(sel!(fire:)),
            &ns(key),
        );
        i.setTarget(Some(&t));
        keep(&i, &t);
        i
    }
}

/// An item handled by whoever is first in the responder chain, such as Copy.
pub fn standard_item(title: &str, action: objc2::runtime::Sel, key: &str) -> Retained<NSMenuItem> {
    // SAFETY: a standard AppKit action.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm()),
            &ns(&tr(title)),
            Some(action),
            &ns(key),
        )
    }
}

/// macOS 27 hides pictures in menus unless an entry asks for its own, which only makes sense where
/// the same picture stands for the same thing elsewhere in the window.
pub fn with_symbol(i: Retained<NSMenuItem>, name: &str) -> Retained<NSMenuItem> {
    i.setImage(symbol(name).as_deref());
    // SAFETY: new in macOS 27 and not yet in objc2-app-kit; 1 is NSMenuItemImageVisibilityVisible.
    unsafe {
        if msg_send![&*i, respondsToSelector: sel!(setPreferredImageVisibility:)] {
            let () = msg_send![&*i, setPreferredImageVisibility: 1isize];
        }
    }
    i
}

// ---- background work ----

type Done = Box<dyn FnOnce(Box<dyn Any>)>;
thread_local! {
    static WAITING: RefCell<HashMap<u64, Done>> = RefCell::default();
}

pub fn on_main(f: impl FnOnce() + Send + 'static) {
    dispatch2::DispatchQueue::main().exec_async(f);
}

/// Like `on_main`, but it also runs while a dialog is open that was shown from the main queue.
/// Such a dialog holds up everything behind it in that queue until it is closed.
pub fn on_main_always(f: impl FnOnce() + Send + 'static) {
    use objc2_core_foundation::{CFRunLoop, kCFRunLoopCommonModes};
    let Some(l) = CFRunLoop::main() else { return };
    let f = std::cell::Cell::new(Some(f));
    let b = RcBlock::new(move || {
        if let Some(f) = f.take() {
            autoreleasepool(|_| f());
        }
    });
    // SAFETY: the block is called once, on the main thread, and what it holds may be sent there.
    unsafe {
        let modes = kCFRunLoopCommonModes.map(|m| &**m);
        l.perform_block(modes, Some(&b));
    }
    l.wake_up();
}

/// Runs `work` on its own thread and `done` with the result on the main thread. False when it
/// could not even start; then `done` is never called.
pub fn spawn<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) -> bool {
    spawn_named("task", work, done)
}

/// Like `spawn`, but records the task name in Owl's own usage states while it runs.
pub fn spawn_named<T: Send + 'static>(
    name: &'static str,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Relaxed);
    WAITING.with_borrow_mut(|w| {
        w.insert(
            id,
            Box::new(move |v| {
                if let Ok(v) = v.downcast::<T>() {
                    done(*v);
                }
            }),
        )
    });
    let run = move || {
        let _guard = crate::usage::self_state::TaskGuard::enter(name);
        let r =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| autoreleasepool(|_| work())));
        on_main(move || {
            let f = WAITING.with_borrow_mut(|w| w.remove(&id));
            match (r, f) {
                (Ok(v), Some(f)) => f(Box::new(v)),
                (Err(_), _) => fail(
                    "Owl ran into a problem",
                    "The task stopped before it finished. The history shows anything it had already changed. Try again.",
                ),
                _ => {}
            }
        });
    };
    if std::thread::Builder::new()
        .name("task".into())
        .stack_size(8 << 20)
        .spawn(run)
        .is_err()
    {
        WAITING.with_borrow_mut(|w| w.remove(&id));
        fail(
            "Owl could not start the task",
            "The Mac is out of resources. Quit some apps and try again.",
        );
        return false;
    }
    true
}

pub fn later(secs: f64, f: impl Fn() + 'static) -> Retained<NSTimer> {
    timer(secs, false, f)
}

pub fn timer(secs: f64, repeats: bool, f: impl Fn() + 'static) -> Retained<NSTimer> {
    let b = RcBlock::new(move |_: std::ptr::NonNull<NSTimer>| f());
    // SAFETY: created on the main thread, so the block runs there too.
    unsafe {
        let t = NSTimer::timerWithTimeInterval_repeats_block(secs, repeats, &b);
        t.setTolerance(secs * 0.1);
        NSRunLoop::mainRunLoop().addTimer_forMode(&t, NSRunLoopCommonModes);
        t
    }
}

// ---- text and controls ----

#[derive(Clone, Copy, PartialEq)]
pub enum Style {
    /// The name of what a page shows.
    Title,
    Head,
    Body,
    Small,
}

pub fn font(s: Style) -> Retained<NSFont> {
    let o = NSDictionary::new();
    // SAFETY: AppKit text style constants.
    unsafe {
        match s {
            Style::Title => NSFont::systemFontOfSize_weight(17.0, NSFontWeightSemibold),
            Style::Head => NSFont::preferredFontForTextStyle_options(NSFontTextStyleHeadline, &o),
            Style::Body => NSFont::preferredFontForTextStyle_options(NSFontTextStyleBody, &o),
            Style::Small => {
                NSFont::preferredFontForTextStyle_options(NSFontTextStyleSubheadline, &o)
            }
        }
    }
}

/// Large readings, with figures of equal width so that they do not jump.
pub fn display(points: f64) -> Retained<NSFont> {
    // SAFETY: an AppKit constant.
    unsafe { NSFont::monospacedDigitSystemFontOfSize_weight(points, NSFontWeightSemibold) }
}

/// A reading that stands out: a little stronger than the words, without shouting.
pub fn figure(points: f64) -> Retained<NSFont> {
    // SAFETY: an AppKit constant.
    unsafe { NSFont::monospacedDigitSystemFontOfSize_weight(points, NSFontWeightMedium) }
}

pub fn digits(size: f64) -> Retained<NSFont> {
    // SAFETY: an AppKit constant.
    unsafe { NSFont::monospacedDigitSystemFontOfSize_weight(size, NSFontWeightRegular) }
}

pub fn label(s: &str, style: Style) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&ns(&tr(s)), mtm());
    l.setFont(Some(&font(style)));
    l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    if style == Style::Small {
        l.setTextColor(Some(&NSColor::secondaryLabelColor()));
    }
    l
}

/// Text that wraps within the width it is given.
pub fn para(s: &str, style: Style, width: f64) -> Retained<NSTextField> {
    let l = NSTextField::wrappingLabelWithString(&ns(&tr(s)), mtm());
    l.setFont(Some(&font(style)));
    l.setSelectable(false);
    l.setPreferredMaxLayoutWidth(width);
    if style != Style::Body {
        l.setTextColor(Some(&NSColor::secondaryLabelColor()));
    }
    l
}

/// Shows Owl's own words in the user's language.
pub fn set(l: &NSTextField, s: &str) {
    set_name(l, &tr(s));
}

/// Shows a name exactly as it is.
pub fn set_name(l: &NSTextField, s: &str) {
    if l.stringValue().to_string() != s {
        l.setStringValue(&ns(s));
    }
}

pub fn symbol(name: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), None)
}

pub fn symbol_sized(name: &str, points: f64) -> Option<Retained<NSImage>> {
    // SAFETY: an AppKit constant.
    let c = unsafe {
        NSImageSymbolConfiguration::configurationWithPointSize_weight(points, NSFontWeightRegular)
    };
    symbol(name)?.imageWithSymbolConfiguration(&c)
}

/// A line symbol in the accent colour the user chose in macOS, as in the sidebar.
pub fn mark(name: &str, points: f64) -> Retained<NSImageView> {
    let v = image_view(symbol_sized(name, points).as_deref());
    v.setContentTintColor(Some(&NSColor::controlAccentColor()));
    v
}

pub fn file_icon(p: &Path, points: f64) -> Retained<NSImage> {
    let i = NSWorkspace::sharedWorkspace().iconForFile(&ns(&p.to_string_lossy()));
    i.setSize(size(points, points));
    i
}

pub fn image_view(i: Option<&NSImage>) -> Retained<NSImageView> {
    let v = NSImageView::new(mtm());
    v.setImage(i);
    v
}

pub fn button(title: &str, f: impl Fn() + 'static) -> Retained<NSButton> {
    // SAFETY: target and action are set by `on`.
    let b = unsafe { NSButton::buttonWithTitle_target_action(&ns(&tr(title)), None, None, mtm()) };
    b.setBorderShape(NSControlBorderShape::Capsule);
    b.setAccessibilityIdentifier(Some(&ns(title)));
    on(&b, f);
    b
}

/// The one button on a page that does the main thing. Return presses it.
pub fn main_button(title: &str, f: impl Fn() + 'static) -> Retained<NSButton> {
    let b = button(title, f);
    b.setKeyEquivalent(&ns("\r"));
    b
}

/// Gives a button other words, while scripts still find it by its first name.
pub fn retitle(b: &NSButton, title: &str) {
    b.setTitle(&ns(&tr(title)));
}

/// Marks the main action of a page with the accent colour the user chose in macOS.
pub fn prime(b: &NSButton) {
    b.setBezelColor(Some(&NSColor::controlAccentColor()));
}

pub fn icon_button(sym: &str, name: &str, f: impl Fn() + 'static) -> Retained<NSButton> {
    let b = button("", f);
    b.setImage(symbol(sym).as_deref());
    b.setImagePosition(NSCellImagePosition::ImageOnly);
    b.setBorderShape(NSControlBorderShape::Circle);
    hint(&b, name);
    b.setAccessibilityLabel(Some(&ns(&tr(name))));
    b.setAccessibilityIdentifier(Some(&ns(name)));
    b
}

/// A sign or a word that opens a menu below it.
pub fn menu_button(b: &NSButton, m: &NSMenu) {
    // SAFETY: a menu of this thread, and an AppKit constant.
    unsafe { b.setMenu(Some(m)) };
    // SAFETY: an AppKit constant.
    b.setAccessibilityRole(Some(unsafe { NSAccessibilityPopUpButtonRole }));
    let me = objc2::rc::Weak::from_retained(&retain(b));
    on(b, move || {
        let Some(b) = me.load() else { return };
        if let Some(m) = b.menu() {
            let at = NSPoint::new(0.0, b.bounds().size.height + 5.0);
            m.popUpMenuPositioningItem_atLocation_inView(None, at, Some(&b));
        }
    });
}

pub fn hint(v: &NSView, text: &str) {
    v.setToolTip(Some(&ns(&tr(text))));
}

pub fn checkbox(title: &str, on_now: bool, f: impl Fn(bool) + 'static) -> Retained<NSButton> {
    // SAFETY: target and action are set below.
    let b =
        unsafe { NSButton::checkboxWithTitle_target_action(&ns(&tr(title)), None, None, mtm()) };
    b.setState(if on_now {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    b.setAccessibilityIdentifier(Some(&ns(title)));
    let me = objc2::rc::Weak::from_retained(&b);
    on(&b, move || {
        if let Some(b) = me.load() {
            f(b.state() == NSControlStateValueOn);
        }
    });
    b
}

/// One of a few choices that exclude each other; `f` gets the index.
pub fn radios(
    titles: &[&str],
    chosen: usize,
    f: impl Fn(usize) + 'static,
) -> Vec<Retained<NSButton>> {
    // Weak, or every button would keep all others.
    let all: Rc<RefCell<Vec<objc2::rc::Weak<NSButton>>>> = Rc::default();
    let f = Rc::new(f);
    let mut v = vec![];
    for (n, t) in titles.iter().enumerate() {
        // SAFETY: target and action are set below.
        let b =
            unsafe { NSButton::radioButtonWithTitle_target_action(&ns(&tr(t)), None, None, mtm()) };
        b.setState(isize::from(n == chosen));
        b.setAccessibilityIdentifier(Some(&ns(t)));
        all.borrow_mut().push(objc2::rc::Weak::from_retained(&b));
        let (every, f) = (all.clone(), f.clone());
        on(&b, move || {
            for (i, b) in every.borrow().iter().enumerate() {
                if let Some(b) = b.load() {
                    b.setState(isize::from(i == n));
                }
            }
            f(n);
        });
        v.push(b);
    }
    v
}

/// A pop-up menu; `f` gets the index of the choice.
pub fn popup(
    titles: &[&str],
    chosen: usize,
    name: &str,
    f: impl Fn(usize) + 'static,
) -> Retained<NSPopUpButton> {
    let b = NSPopUpButton::new(mtm());
    for t in titles {
        b.addItemWithTitle(&ns(&tr(t)));
    }
    b.selectItemAtIndex(chosen as isize);
    b.setAccessibilityLabel(Some(&ns(&tr(name))));
    b.setAccessibilityIdentifier(Some(&ns(name)));
    let me = objc2::rc::Weak::from_retained(&b);
    on(&b, move || {
        if let Some(b) = me.load() {
            f(b.indexOfSelectedItem().max(0) as usize);
        }
    });
    b
}

/// A slider that reports every move while it is dragged.
pub fn slider(from: f64, to: f64, name: &str, f: impl Fn(f64) + 'static) -> Retained<NSSlider> {
    let s = NSSlider::new(mtm());
    s.setMinValue(from);
    s.setMaxValue(to);
    s.setContinuous(true);
    s.setAccessibilityLabel(Some(&ns(&tr(name))));
    s.setAccessibilityIdentifier(Some(&ns(name)));
    let me = objc2::rc::Weak::from_retained(&s);
    on(&s, move || {
        if let Some(s) = me.load() {
            f(s.doubleValue());
        }
    });
    s
}

pub fn menu(items: &[Retained<NSMenuItem>]) -> Retained<NSMenu> {
    let m = NSMenu::new(mtm());
    items.iter().for_each(|i| m.addItem(i));
    m
}

pub fn separator_item() -> Retained<NSMenuItem> {
    NSMenuItem::separatorItem(mtm())
}

// ---- motion ----

/// The user asked macOS for less motion. Changes then happen at once or fade.
pub fn still() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

/// Lets changes made in `f` happen over a moment. They stay interruptible.
pub fn animate(secs: f64, f: impl Fn() + 'static) {
    let b = RcBlock::new(move |c: std::ptr::NonNull<NSAnimationContext>| {
        // SAFETY: AppKit passes the running context.
        let c = unsafe { c.as_ref() };
        c.setDuration(if still() { 0.0 } else { secs });
        c.setTimingFunction(Some(&ease()));
        c.setAllowsImplicitAnimation(true);
        f();
    });
    NSAnimationContext::runAnimationGroup(&b);
}

/// Starts fast and comes to rest gently.
pub fn ease() -> Retained<CAMediaTimingFunction> {
    CAMediaTimingFunction::functionWithControlPoints(0.25, 0.1, 0.25, 1.0)
}

/// New content fades in, so that the eye sees that the page changed.
pub fn appear(v: &NSView) {
    v.setWantsLayer(true);
    let Some(l) = v.layer() else { return };
    let a = CABasicAnimation::animationWithKeyPath(Some(&ns("opacity")));
    // SAFETY: numbers are valid values for this key.
    unsafe {
        a.setFromValue(Some(&NSNumber::new_f64(0.0)));
        a.setToValue(Some(&NSNumber::new_f64(1.0)));
    }
    a.setDuration(0.2);
    l.addAnimation_forKey(&a, Some(&ns("appear")));
}

/// A small sign that something goes on.
pub fn spinner() -> Retained<NSProgressIndicator> {
    let s = NSProgressIndicator::new(mtm());
    s.setStyle(NSProgressIndicatorStyle::Spinning);
    s.setControlSize(NSControlSize::Small);
    s.setDisplayedWhenStopped(false);
    // SAFETY: no sender is needed.
    unsafe { s.startAnimation(None) };
    s
}

// ---- layout ----

fn stack(
    views: &[&NSView],
    gap: f64,
    dir: NSUserInterfaceLayoutOrientation,
) -> Retained<NSStackView> {
    let s = NSStackView::new(mtm());
    s.setOrientation(dir);
    s.setSpacing(gap);
    s.setTranslatesAutoresizingMaskIntoConstraints(false);
    for v in views {
        s.addArrangedSubview(v);
    }
    s
}

pub fn row(views: &[&NSView], gap: f64) -> Retained<NSStackView> {
    let s = stack(views, gap, NSUserInterfaceLayoutOrientation::Horizontal);
    s.setAlignment(NSLayoutAttribute::CenterY);
    s
}

pub fn column(views: &[&NSView], gap: f64) -> Retained<NSStackView> {
    let s = stack(views, gap, NSUserInterfaceLayoutOrientation::Vertical);
    s.setAlignment(NSLayoutAttribute::Leading);
    s
}

/// Takes up whatever space is left.
pub fn spacer() -> View {
    let v = NSView::new(mtm());
    for d in [
        NSLayoutConstraintOrientation::Horizontal,
        NSLayoutConstraintOrientation::Vertical,
    ] {
        v.setContentHuggingPriority_forOrientation(1.0, d);
        v.setContentCompressionResistancePriority_forOrientation(1.0, d);
    }
    v
}

pub fn line() -> Retained<NSBox> {
    let b = NSBox::new(mtm());
    b.setBoxType(NSBoxType::Separator);
    b
}

/// Adds `child` to `parent` with fixed margins: top, left, bottom, right.
pub fn fill(child: &NSView, parent: &NSView, m: [f64; 4]) {
    parent.addSubview(child);
    child.setTranslatesAutoresizingMaskIntoConstraints(false);
    activate(&[
        child
            .topAnchor()
            .constraintEqualToAnchor_constant(&parent.topAnchor(), m[0]),
        child
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&parent.leadingAnchor(), m[1]),
        child
            .bottomAnchor()
            .constraintEqualToAnchor_constant(&parent.bottomAnchor(), -m[2]),
        child
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&parent.trailingAnchor(), -m[3]),
    ]);
}

/// Like `fill`, but below the toolbar.
pub fn fill_safe(child: &NSView, parent: &NSView) {
    parent.addSubview(child);
    child.setTranslatesAutoresizingMaskIntoConstraints(false);
    let g = parent.safeAreaLayoutGuide();
    activate(&[
        child.topAnchor().constraintEqualToAnchor(&g.topAnchor()),
        child
            .leadingAnchor()
            .constraintEqualToAnchor(&g.leadingAnchor()),
        child
            .bottomAnchor()
            .constraintEqualToAnchor(&parent.bottomAnchor()),
        child
            .trailingAnchor()
            .constraintEqualToAnchor(&g.trailingAnchor()),
    ]);
}

pub fn activate(c: &[Retained<NSLayoutConstraint>]) {
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(c));
}

pub fn width(v: &NSView, w: f64) {
    activate(&[v.widthAnchor().constraintEqualToConstant(w)]);
}

pub fn height(v: &NSView, h: f64) {
    activate(&[v.heightAnchor().constraintEqualToConstant(h)]);
}

/// Same width as the parent stack, minus a margin on both sides.
pub fn stretch(v: &NSView, parent: &NSView, margin: f64) {
    activate(&[v
        .widthAnchor()
        .constraintEqualToAnchor_constant(&parent.widthAnchor(), -2.0 * margin)]);
}

pub fn yields(v: &NSView) {
    v.setContentCompressionResistancePriority_forOrientation(
        300.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
}

define_class!(
    /// A view with its origin at the top left, for documents that scroll.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlFlipped"]
    pub struct Flipped;

    impl Flipped {
        #[unsafe(method(isFlipped))]
        fn flipped(&self) -> bool {
            true
        }
    }
);

/// Scrolls `doc` vertically; its width follows the window.
pub fn scrolling(doc: &NSView) -> Retained<NSScrollView> {
    let s = NSScrollView::new(mtm());
    s.setHasVerticalScroller(true);
    s.setDrawsBackground(false);
    s.setAutomaticallyAdjustsContentInsets(true);
    // SAFETY: plain creation.
    let flip: Retained<Flipped> = unsafe { msg_send![Flipped::class_(), new] };
    fill(doc, &flip, [0.0; 4]);
    s.setDocumentView(Some(&flip));
    flip.setTranslatesAutoresizingMaskIntoConstraints(false);
    let c = s.contentView();
    activate(&[
        flip.topAnchor().constraintEqualToAnchor(&c.topAnchor()),
        flip.leadingAnchor()
            .constraintEqualToAnchor(&c.leadingAnchor()),
        flip.widthAnchor().constraintEqualToAnchor(&c.widthAnchor()),
    ]);
    s
}

impl Flipped {
    fn class_() -> &'static objc2::runtime::AnyClass {
        <Self as objc2::ClassType>::class()
    }
}

// ---- questions ----

/// The button behind an answer. A sheet that ended without one was not agreed to: that is Cancel.
fn pressed(r: NSModalResponse, count: usize) -> usize {
    usize::try_from(r - NSAlertFirstButtonReturn)
        .ok()
        .filter(|n| *n < count)
        .unwrap_or(count.saturating_sub(1))
}

/// Asks in a sheet. `done` gets the index of the button pressed; the last one is Cancel.
pub fn ask(
    title: &str,
    text: &str,
    buttons: &[&str],
    destructive: bool,
    done: impl Fn(usize) + 'static,
) {
    let a = NSAlert::new(mtm());
    a.setMessageText(&ns(&tr(title)));
    a.setInformativeText(&ns(&tr(text)));
    if destructive {
        a.setAlertStyle(NSAlertStyle::Critical);
    }
    for (i, name) in buttons.iter().enumerate() {
        let b = a.addButtonWithTitle(&ns(&tr(name)));
        b.setAccessibilityIdentifier(Some(&ns(name)));
        if i == 0 && destructive {
            b.setHasDestructiveAction(true);
            // Return must not trigger something that cannot be undone.
            b.setKeyEquivalent(&ns(""));
        }
        if i > 0 && i + 1 == buttons.len() {
            b.setKeyEquivalent(&ns("\u{1b}"));
        }
        // What only closes the question answers to Return, too.
        if buttons.len() == 2 && buttons[1] == "OK" {
            b.setKeyEquivalent(&ns(if i == 0 { "" } else { "\r" }));
        }
    }
    let count = buttons.len();
    let answer = move |r: NSModalResponse| done(pressed(r, count));
    // An open question must not keep Owl, or a logout, waiting.
    a.window().setPreventsApplicationTerminationWhenModal(false);
    match app().and_then(|a| a.front_window()) {
        Some(w) => a.beginSheetModalForWindow_completionHandler(&w, Some(&RcBlock::new(answer))),
        None => answer(a.runModal()),
    }
}

pub fn tell(title: &str, text: &str) {
    crate::log::said(title, text);
    ask(title, text, &["OK"], false, |_| {});
}

/// Like `tell`, for something that should not happen: it can be reported right away.
pub fn fail(title: &str, text: &str) {
    crate::log::said(title, text);
    ask(title, text, &["Report a Problem…", "OK"], false, |i| {
        if i == 0 {
            // The question has to go first.
            later(0.3, super::report::problem);
        }
    });
}

/// Lets the user pick files or folders.
pub fn choose(
    prompt: &str,
    message: &str,
    files: bool,
    many: bool,
    done: impl Fn(Vec<std::path::PathBuf>) + 'static,
) {
    let p = NSOpenPanel::openPanel(mtm());
    p.setCanChooseFiles(files);
    p.setCanChooseDirectories(true);
    p.setAllowsMultipleSelection(many);
    p.setPrompt(Some(&ns(&tr(prompt))));
    p.setMessage(Some(&ns(&tr(message))));
    let q = p.clone();
    let end = RcBlock::new(move |r: NSModalResponse| {
        if r == NSModalResponseOK {
            done(
                q.URLs()
                    .iter()
                    .filter_map(|u| u.path())
                    .map(|s| s.to_string().into())
                    .collect(),
            );
        }
    });
    p.setPreventsApplicationTerminationWhenModal(false);
    match app().and_then(|a| a.front_window()) {
        Some(w) => p.beginSheetModalForWindow_completionHandler(&w, &end),
        None => p.beginWithCompletionHandler(&end),
    }
}

/// Tells VoiceOver something that is only visible otherwise.
pub fn announce(s: &str) {
    let s = &tr(s);
    let Some(w) = app().and_then(|a| a.front_window()) else {
        return;
    };
    // SAFETY: AppKit constants with the value types they are documented to take.
    unsafe {
        let info = NSDictionary::<NSAccessibilityNotificationUserInfoKey, AnyObject>::from_retained_objects(
            &[NSAccessibilityAnnouncementKey, NSAccessibilityPriorityKey],
            &[Retained::into_super(Retained::into_super(ns(s))), Retained::into_super(Retained::into_super(Retained::into_super(NSNumber::new_isize(NSAccessibilityPriorityLevel::High.0))))],
        );
        NSAccessibilityPostNotificationWithUserInfo(
            &w,
            NSAccessibilityAnnouncementRequestedNotification,
            Some(&info),
        );
    }
}

pub fn retain<T: Message>(t: &T) -> Retained<T> {
    t.retain()
}

pub fn reveal(p: &Path) {
    if !super::env().live {
        return;
    }
    let u = NSURL::fileURLWithPath(&ns(&p.to_string_lossy()));
    NSWorkspace::sharedWorkspace()
        .activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[u]));
}

pub fn open_url(s: &str) {
    if super::env().live
        && let Some(u) = NSURL::URLWithString(&ns(s))
    {
        NSWorkspace::sharedWorkspace().openURL(&u);
    }
}

/// The user's region in the language of the interface.
fn locale() -> Retained<NSLocale> {
    let now = NSLocale::currentLocale();
    let want = if crate::i18n::is_vi() { "vi" } else { "en" };
    if now.languageCode().to_string() == want {
        now
    } else {
        NSLocale::localeWithLocaleIdentifier(&ns(if want == "vi" { "vi_VN" } else { "en_US" }))
    }
}

/// A moment in the user's own format: "Today at 12:39".
pub fn when(t: i64) -> String {
    let f = NSDateFormatter::new();
    f.setLocale(Some(&locale()));
    f.setDateStyle(NSDateFormatterStyle::MediumStyle);
    f.setTimeStyle(NSDateFormatterStyle::ShortStyle);
    f.setDoesRelativeDateFormatting(true);
    f.stringFromDate(&NSDate::dateWithTimeIntervalSince1970(t as f64))
        .to_string()
}

pub fn copy_text(s: &str) {
    let p = NSPasteboard::generalPasteboard();
    p.clearContents();
    // SAFETY: an AppKit constant.
    p.setString_forType(&ns(s), unsafe { NSPasteboardTypeString });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_that_ends_without_an_answer_is_cancelled() {
        let first = NSAlertFirstButtonReturn;
        assert_eq!((pressed(first, 2), pressed(first + 1, 2)), (0, 1));
        assert_eq!(pressed(first + 1, 3), 1);
        // What AppKit reports when something else ends the sheet or the modal session.
        for r in [
            0,
            1,
            NSModalResponseStop,
            NSModalResponseAbort,
            NSModalResponseContinue,
            first + 5,
        ] {
            assert_eq!((pressed(r, 2), pressed(r, 3)), (1, 2), "{r}");
        }
        assert_eq!(pressed(0, 1), 0);
    }
}
