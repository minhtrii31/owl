//! What every page shares: a body, a bar at the bottom, and the states in
//! which there is no body to show: busy, empty, no permission, finished.
use super::kit::*;
use super::outline::List;
use crate::fsutil::{self, Ctl};
use crate::i18n::tr;
use objc2::rc::Retained;
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

/// What a page shows is read again when the user comes back to it after this time.
pub const FRESH: Duration = Duration::from_secs(10);

pub struct Screen {
    pub view: View,
    body: View,
    head: Option<View>,
    /// Everything below the head.
    rest: Vec<View>,
    /// Leaves the controls above the body in place while a message is shown.
    pub keep_head: Cell<bool>,
    cover: RefCell<Option<View>>,
    busy: RefCell<Option<(Ctl, Retained<NSTimer>)>>,
    /// Files are being changed, so nothing else may take over the page.
    changing: Cell<bool>,
}

/// A message in the middle of the page.
#[derive(Default)]
pub struct Note<'a> {
    pub symbol: &'a str,
    /// Colour of the symbol where it means something: all went well, or something needs attention.
    pub tint: Option<Retained<NSColor>>,
    pub title: &'a str,
    pub text: &'a str,
    /// What still goes on while the message can be read.
    pub working: Option<&'a str>,
    pub buttons: Vec<Retained<NSButton>>,
    /// Details below the text.
    pub list: Option<List>,
}

impl Screen {
    pub fn new(head: Option<&NSView>, body: &NSView, bar: Option<&NSView>) -> Rc<Self> {
        let view = NSView::new(mtm());
        let inner = NSView::new(mtm());
        fill(&inner, &view, [0.0; 4]);
        let side = |v: &NSView| {
            inner.addSubview(v);
            v.setTranslatesAutoresizingMaskIntoConstraints(false);
            activate(&[
                v.leadingAnchor()
                    .constraintEqualToAnchor(&inner.leadingAnchor()),
                v.trailingAnchor()
                    .constraintEqualToAnchor(&inner.trailingAnchor()),
            ]);
        };
        // Without controls of its own a page runs up behind the glass of the toolbar.
        let mut top = inner.topAnchor();
        if let Some(h) = head {
            side(h);
            activate(&[h
                .topAnchor()
                .constraintEqualToAnchor(&inner.safeAreaLayoutGuide().topAnchor())]);
            top = h.bottomAnchor();
        }
        side(body);
        let mut rest = vec![retain(body)];
        activate(&[body.topAnchor().constraintEqualToAnchor(&top)]);
        match bar {
            Some(b) => {
                let l = line();
                side(&l);
                side(b);
                rest.extend([retain::<NSView>(&l), retain(b)]);
                activate(&[
                    l.topAnchor().constraintEqualToAnchor(&body.bottomAnchor()),
                    b.topAnchor().constraintEqualToAnchor(&l.bottomAnchor()),
                    b.bottomAnchor()
                        .constraintEqualToAnchor(&inner.bottomAnchor()),
                    b.heightAnchor().constraintEqualToConstant(48.0),
                ]);
            }
            None => activate(&[body
                .bottomAnchor()
                .constraintEqualToAnchor(&inner.bottomAnchor())]),
        }
        Rc::new(Self {
            view,
            body: inner,
            head: head.map(retain),
            rest,
            keep_head: Cell::new(false),
            cover: RefCell::default(),
            busy: RefCell::default(),
            changing: Cell::new(false),
        })
    }

    /// `keep` leaves the controls above the body in place.
    fn cover(&self, v: Option<View>, keep: bool) {
        self.changing.set(false);
        if let Some((_, t)) = self.busy.borrow_mut().take() {
            t.invalidate();
        }
        let old = self.cover.borrow_mut().take();
        let had = old.is_some();
        if let Some(o) = old {
            o.removeFromSuperview();
        }
        let head = self.head.as_ref().filter(|_| keep);
        let hidden = self.body.isHidden();
        self.body.setHidden(v.is_some() && head.is_none());
        self.rest.iter().for_each(|r| r.setHidden(v.is_some()));
        match v {
            Some(v) => {
                match head {
                    Some(h) => {
                        self.body.addSubview(&v);
                        v.setTranslatesAutoresizingMaskIntoConstraints(false);
                        activate(&[
                            v.topAnchor().constraintEqualToAnchor(&h.bottomAnchor()),
                            v.leadingAnchor()
                                .constraintEqualToAnchor(&self.body.leadingAnchor()),
                            v.trailingAnchor()
                                .constraintEqualToAnchor(&self.body.trailingAnchor()),
                            v.bottomAnchor()
                                .constraintEqualToAnchor(&self.body.bottomAnchor()),
                        ]);
                    }
                    None => fill_safe(&v, &self.view),
                }
                appear(&v);
                *self.cover.borrow_mut() = Some(v);
            }
            None if had => {
                self.rest.iter().for_each(|r| appear(r));
                if let Some(h) = self
                    .head
                    .as_ref()
                    .filter(|_| hidden && !self.keep_head.get())
                {
                    appear(h);
                }
            }
            None => {}
        }
    }

    /// Shows the body.
    pub fn ready(&self) {
        self.cover(None, false);
    }

    pub fn is_ready(&self) -> bool {
        self.cover.borrow().is_none()
    }

    pub fn is_busy(&self) -> bool {
        self.busy.borrow().is_some()
    }

    /// Is something on this page being removed, put back or replaced?
    pub fn is_changing(&self) -> bool {
        self.changing.get()
    }

    pub fn cancel(&self) {
        if let Some((c, _)) = &*self.busy.borrow() {
            c.stop();
        }
    }

    pub fn note(&self, n: Note) {
        // A page that is not in the window has nothing to say.
        if self.view.window().is_some() {
            announce(n.title);
        }
        let icon = match &n.tint {
            Some(c) => {
                let i = image_view(symbol_sized(n.symbol, 36.0).as_deref());
                i.setContentTintColor(Some(c));
                i
            }
            None => mark(n.symbol, 36.0),
        };
        let t = para(n.title, Style::Title, 420.0);
        t.setTextColor(Some(&NSColor::labelColor()));
        t.setAlignment(NSTextAlignment::Center);
        let col = column(&[&icon, &t], 6.0);
        col.setAlignment(NSLayoutAttribute::CenterX);
        col.setCustomSpacing_afterView(14.0, &icon);
        if !n.text.is_empty() {
            let p = para(n.text, Style::Body, 420.0);
            p.setTextColor(Some(&NSColor::secondaryLabelColor()));
            p.setAlignment(NSTextAlignment::Center);
            col.addArrangedSubview(&p);
        }
        let v = NSView::new(mtm());
        center(&col, &v);
        // The page is as wide as the window; a list in it uses that width.
        col.setHuggingPriority_forOrientation(100.0, NSLayoutConstraintOrientation::Horizontal);
        let after = |gap: f64| {
            let all = col.arrangedSubviews();
            col.setCustomSpacing_afterView(gap, &all.objectAtIndex(all.count() - 1));
        };
        if let Some(l) = &n.list {
            let wide = (self.body.bounds().size.width - 48.0).clamp(240.0, 620.0);
            after(16.0);
            col.addArrangedSubview(&l.scroll);
            // Keeps the list, and with it the source of its rows, alive.
            activate(&[
                l.scroll
                    .widthAnchor()
                    .constraintEqualToAnchor_constant(&v.widthAnchor(), -48.0)
                    .with(240.0),
                l.scroll
                    .widthAnchor()
                    .constraintLessThanOrEqualToConstant(620.0),
                l.scroll
                    .heightAnchor()
                    .constraintEqualToConstant((l.height(wide) + 12.0).clamp(60.0, 380.0))
                    .with(750.0),
            ]);
        }
        if let Some(w) = n.working {
            after(14.0);
            col.addArrangedSubview(&row(&[&spinner(), &label(w, Style::Small)], 8.0));
        }
        if !n.buttons.is_empty() {
            after(18.0);
            let b: Vec<&NSView> = n.buttons.iter().map(|b| &***b as &NSView).collect();
            col.addArrangedSubview(&row(&b, 10.0));
        }
        self.cover(Some(v), self.keep_head.get());
    }

    /// Shows a page of its own in place of the body.
    pub fn page(&self, v: View) {
        self.cover(Some(v), false);
    }

    /// Shows progress with a Cancel button until the next call of `ready` or `note`.
    pub fn work(&self, title: &str, ctl: &Ctl) {
        self.progress(title, Some(ctl), false);
    }

    /// The same for a look that is mostly over at once: the progress only appears when it is not,
    /// and the controls above the body stay.
    pub fn look(&self, title: &str, ctl: Option<&Ctl>) {
        self.progress(title, ctl, true);
    }

    /// The same for something short that cannot be stopped.
    pub fn wait(&self, title: &str) {
        self.progress(title, None, false);
    }

    /// The same for work that changes files. Without `ctl` it cannot be stopped.
    pub fn change(&self, title: &str, ctl: Option<&Ctl>) {
        self.progress(title, ctl, false);
        self.changing.set(true);
    }

    fn progress(&self, title: &str, ctl: Option<&Ctl>, late: bool) {
        let fixed = ctl.is_none();
        let ctl = &ctl.cloned().unwrap_or_default();
        let name = title.to_owned();
        let t = label(title, Style::Title);
        let bar = NSProgressIndicator::new(mtm());
        bar.setStyle(NSProgressIndicatorStyle::Bar);
        bar.setIndeterminate(true);
        width(&bar, 280.0);
        // SAFETY: no sender is needed.
        unsafe { bar.startAnimation(None) };
        let d = label(" ", Style::Small);
        d.setFont(Some(&digits(11.0)));
        d.setAlignment(NSTextAlignment::Center);
        d.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        width(&d, 460.0);
        let c = ctl.clone();
        let b = button("Cancel", move || c.stop());
        b.setKeyEquivalent(&ns("\u{1b}"));
        b.setHidden(fixed);
        let col = column(&[&t, &bar, &d, &b], 10.0);
        col.setAlignment(NSLayoutAttribute::CenterX);
        col.setCustomSpacing_afterView(18.0, &d);
        let v = NSView::new(mtm());
        center(&col, &v);
        self.cover(Some(v), late);
        col.setHidden(late);
        let c = ctl.clone();
        let since = Instant::now();
        let tm = timer(0.2, true, move || {
            if col.isHidden() && since.elapsed().as_secs_f64() > 0.35 {
                col.setHidden(false);
                appear(&col);
                announce(&name);
            }
            let n = c.seen.load(Relaxed);
            let mut s = c.note.lock().map(|n| tr(&n)).unwrap_or_default();
            if n > 0 {
                let files = tr(&format!("{} looked at", fsutil::count(n as usize, "file")));
                s = if s.is_empty() {
                    files
                } else {
                    format!("{s}  ·  {files}")
                };
            }
            if c.stopped() {
                s = tr("Stopping");
                b.setEnabled(false);
            }
            set_name(&d, &s);
        });
        *self.busy.borrow_mut() = Some((ctl.clone(), tm));
        if !late {
            announce(title);
        }
    }
}

trait With {
    fn with(self, p: f32) -> Self;
}

impl With for Retained<NSLayoutConstraint> {
    fn with(self, p: f32) -> Self {
        self.setPriority(p);
        self
    }
}

fn center(v: &NSView, parent: &NSView) {
    parent.addSubview(v);
    v.setTranslatesAutoresizingMaskIntoConstraints(false);
    activate(&[
        v.centerXAnchor()
            .constraintEqualToAnchor(&parent.centerXAnchor()),
        v.centerYAnchor()
            .constraintEqualToAnchor_constant(&parent.centerYAnchor(), -16.0)
            .with(900.0),
        v.topAnchor()
            .constraintGreaterThanOrEqualToAnchor_constant(&parent.topAnchor(), 12.0),
        v.leadingAnchor()
            .constraintGreaterThanOrEqualToAnchor_constant(&parent.leadingAnchor(), 12.0),
    ]);
}

/// The bar at the bottom: a sentence on the left, controls on the right.
pub fn bar(text: &NSTextField, controls: &[&NSView]) -> Retained<NSStackView> {
    yields(text);
    text.setFont(Some(&digits(12.0)));
    text.setTextColor(Some(&NSColor::secondaryLabelColor()));
    let s = spacer();
    let mut v: Vec<&NSView> = vec![text, &s];
    v.extend(controls);
    let r = row(&v, 8.0);
    r.setEdgeInsets(NSEdgeInsets {
        top: 0.0,
        left: 20.0,
        bottom: 0.0,
        right: 20.0,
    });
    r
}

/// Controls above the body.
pub fn head(controls: &[&NSView]) -> Retained<NSStackView> {
    let r = row(controls, 8.0);
    r.setEdgeInsets(NSEdgeInsets {
        top: 6.0,
        left: 20.0,
        bottom: 10.0,
        right: 20.0,
    });
    r
}
