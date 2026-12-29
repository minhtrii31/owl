//! First run and Full Disk Access: why it helps, how to allow it, and that Owl works without it.
use super::app;
use super::kit::*;
use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadOnly};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::RefCell;
use std::rc::Rc;

const PANE: &str =
    "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles";

fn point(sym: &str, title: &str, text: &str) -> Retained<NSStackView> {
    let i = mark(sym, 20.0);
    width(&i, 32.0);
    let t = label(title, Style::Head);
    let p = para(text, Style::Small, 380.0);
    let w = column(&[&t, &p], 2.0);
    let r = row(&[&i, &w], 10.0);
    r.setAlignment(NSLayoutAttribute::Top);
    r
}

/// What a button does; None closes the sheet.
type Press = Option<Rc<dyn Fn()>>;

pub(super) fn sheet(
    title: &str,
    intro: &str,
    points: &[Retained<NSStackView>],
    state: Option<&NSTextField>,
    choice: Option<&NSButton>,
    buttons: &[(&str, Press)],
) {
    let Some(parent) = app().and_then(|a| a.front_window()) else {
        return;
    };
    let owl = image_view(
        NSImage::initWithData(
            <NSImage as AnyThread>::alloc(),
            &NSData::with_bytes(&crate::icon::app_png(256)),
        )
        .as_deref(),
    );
    width(&owl, 84.0);
    height(&owl, 84.0);
    owl.setAccessibilityElement(false);
    let t = label(title, Style::Title);
    let i = para(intro, Style::Body, 430.0);
    let col = column(&[&owl, &t, &i], 10.0);
    col.setAlignment(NSLayoutAttribute::CenterX);
    i.setAlignment(NSTextAlignment::Center);
    col.setCustomSpacing_afterView(18.0, &i);
    for p in points {
        col.addArrangedSubview(p);
        width(p, 430.0);
        col.setCustomSpacing_afterView(14.0, p);
    }
    if let Some(s) = state {
        col.addArrangedSubview(s);
    }
    if let Some(c) = choice {
        col.addArrangedSubview(c);
    }
    // SAFETY: the designated initializer of NSWindow.
    let win = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm()),
            rect(0.0, 0.0, 500.0, 400.0),
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            true,
        )
    };
    // SAFETY: held until the sheet ends.
    unsafe { win.setReleasedWhenClosed(false) };
    let mut bs = Vec::new();
    for (n, (name, f)) in buttons.iter().enumerate() {
        let (w, p, f) = (
            objc2::rc::Weak::from_retained(&win),
            parent.clone(),
            f.clone(),
        );
        let b = button(name, move || {
            match &f {
                Some(f) => f(),
                None => {
                    if let Some(w) = w.load() {
                        p.endSheet(&w);
                    }
                }
            };
        });
        if n + 1 == buttons.len() {
            b.setKeyEquivalent(&ns("\r"));
        } else if *name == "Cancel" {
            b.setKeyEquivalent(&ns("\u{1b}"));
        }
        bs.push(b);
    }
    let views: Vec<&NSView> = bs.iter().map(|b| &***b as &NSView).collect();
    let r = row(&views, 10.0);
    col.addArrangedSubview(&r);
    let v = NSView::new(mtm());
    fill(&col, &v, [26.0, 32.0, 24.0, 32.0]);
    win.setContentView(Some(&v));
    v.layoutSubtreeIfNeeded();
    win.setContentSize(v.fittingSize());
    win.setPreventsApplicationTerminationWhenModal(false);
    parent.beginSheet_completionHandler(&win, None);
}

/// Closes the sheet that is open.
pub(super) fn close() {
    if let Some(w) = app().and_then(|a| a.front_window())
        && let Some(s) = w.attachedSheet()
    {
        w.endSheet(&s);
    }
}

fn settings() -> Rc<dyn Fn()> {
    Rc::new(|| open_url(PANE))
}

fn show_owl() -> Rc<dyn Fn()> {
    Rc::new(|| {
        if let Some(p) = crate::env::own_app() {
            reveal(&p);
        }
    })
}

/// Follows the permission while the sheet is open.
fn watcher() -> Retained<NSTextField> {
    let l = label("", Style::Small);
    let me = objc2::rc::Weak::from_retained(&l);
    let t: Rc<RefCell<Option<Retained<NSTimer>>>> = Rc::default();
    let t2 = t.clone();
    let look = move || {
        let Some(l) = me.load() else {
            if let Some(t) = t2.borrow_mut().take() {
                t.invalidate();
            }
            return;
        };
        let ok = crate::env::Env::current().full_disk_access();
        set(
            &l,
            if ok {
                "Full Disk Access is allowed."
            } else {
                "Full Disk Access is not allowed yet. macOS applies it the next time Owl opens."
            },
        );
    };
    look();
    *t.borrow_mut() = Some(timer(2.0, true, look));
    l
}

pub fn first() {
    if let Some(a) = app() {
        a.change(|s| s.welcomed = true);
    }
    let points = [
        point(
            "xmark.app",
            "Uninstall completely",
            "Owl finds everything an app left on your Mac, removes it, and then checks that nothing remains.",
        ),
        point(
            "arrow.uturn.backward",
            "Undo",
            "What you remove goes to the Trash. History puts it back exactly as it was.",
        ),
        point(
            "externaldrive.badge.checkmark",
            "Full Disk Access, if you like",
            "macOS hides other apps' data, Mail and the Trash from Owl until you allow it. Owl works without it and tells you what it could not check.",
        ),
    ];
    let s = watcher();
    // The menu bar belongs to the user, so it is asked right away and not found out later.
    let on = app().is_some_and(|a| !a.settings.borrow().menu_items.is_empty());
    let bar = checkbox("Show Owl in the menu bar", on, |on| {
        if let Some(a) = app() {
            a.change(|s| {
                s.menu_items = if on { vec!["owl".into()] } else { vec![] };
            });
        }
    });
    hint(
        &bar,
        "With it Owl stays open when you close its window. Without it Owl quits then.",
    );
    sheet(
        "Welcome to Owl",
        "Owl removes apps and files you no longer need, and shows what your Mac is doing.",
        &points,
        Some(&s),
        Some(&bar),
        &[
            ("Show Owl in Finder", Some(show_owl())),
            ("Open Privacy Settings…", Some(settings())),
            ("Continue", None),
        ],
    );
}

pub fn show() {
    if let Some(a) = app() {
        a.show();
    }
    let points = [
        point(
            "1.circle",
            "Open Privacy Settings",
            "Go to Full Disk Access in the list.",
        ),
        point(
            "2.circle",
            "Switch Owl on",
            "If Owl is not listed, choose + or drag Owl from the Finder into the list.",
        ),
        point(
            "3.circle",
            "Open Owl again",
            "macOS applies the change the next time Owl starts.",
        ),
    ];
    let s = watcher();
    sheet(
        "Allow Full Disk Access",
        "macOS hides other apps' containers, Mail, Safari and the Trash from Owl. With access it can search and check these places too. Without it everything else works, and Owl names each place it could not check.",
        &points,
        Some(&s),
        None,
        &[
            ("Show Owl in Finder", Some(show_owl())),
            ("Open Privacy Settings…", Some(settings())),
            ("Done", None),
        ],
    );
}

pub fn safety() {
    if let Some(a) = app() {
        a.show();
    }
    let points = [
        point(
            "checkmark.shield",
            "Only known places",
            "Owl removes files only from a fixed list of places. macOS, other users, passwords, cloud folders and photo libraries are off limits.",
        ),
        point(
            "person.2",
            "Shared files stay",
            "What another installed app also uses is kept, and Owl says which app that is.",
        ),
        point(
            "arrow.uturn.backward",
            "You can go back",
            "Files go to the Trash, system files to a protected folder. Only Erase deletes at once, and it always asks.",
        ),
        point(
            "hand.raised",
            "When unsure, Owl keeps it",
            "Weak evidence is shown but never selected for you.",
        ),
    ];
    sheet(
        "How Owl keeps your files safe",
        "Every removal passes the same checks, and is written down before it happens.",
        &points,
        None,
        None,
        &[("Done", None)],
    );
}
