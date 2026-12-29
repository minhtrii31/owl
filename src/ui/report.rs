//! Report a Problem: everything that goes into the form, shown before anything leaves the Mac.
use super::kit::*;
use super::{app, cards, env, welcome};
use crate::feedback::{self, Problem};
use objc2::rc::Retained;
use objc2_app_kit::*;
use objc2_foundation::*;
use std::rc::Rc;

const WIDTH: f64 = 430.0;

fn fact(name: &str, value: &str) -> Retained<NSStackView> {
    let n = label(name, Style::Body);
    let v = label("", Style::Body);
    set_name(&v, value);
    v.setTextColor(Some(&NSColor::secondaryLabelColor()));
    let r = row(&[&n, &spacer(), &v], 10.0);
    width(&r, WIDTH - 32.0);
    r
}

/// The log as it is, to be read and selected.
fn lines(text: &str) -> Retained<NSScrollView> {
    let s = NSTextView::scrollableTextView(mtm());
    s.setDrawsBackground(false);
    s.setBorderType(NSBorderType::NoBorder);
    if let Some(t) = s
        .documentView()
        .and_then(|v| v.downcast::<NSTextView>().ok())
    {
        t.setEditable(false);
        t.setDrawsBackground(false);
        // SAFETY: an AppKit constant.
        let f = unsafe { NSFont::monospacedSystemFontOfSize_weight(10.5, NSFontWeightRegular) };
        t.setFont(Some(&f));
        t.setString(&ns(text));
        // In line with the rows above it.
        t.setTextContainerInset(NSSize::new(-5.0, 0.0));
        t.setTextColor(Some(&NSColor::secondaryLabelColor()));
        t.setAccessibilityLabel(Some(&ns(&crate::i18n::tr("Last messages"))));
        // The newest line is at the end.
        t.scrollRangeToVisible(NSRange::new(text.encode_utf16().count(), 0));
    }
    // As tall as it needs to be, up to a dozen lines. A long one goes on in the next.
    let rows: usize = text.lines().map(|l| l.chars().count() / 58 + 1).sum();
    height(&s, (rows as f64 * 14.0 + 4.0).clamp(32.0, 172.0));
    width(&s, WIDTH - 32.0);
    s
}

pub fn problem() {
    let e = env();
    spawn(move || Problem::now(&e), show);
}

fn show(p: Problem) {
    if let Some(a) = app().filter(|a| a.front_window().is_none()) {
        a.show();
    }
    let log = if p.log.is_empty() {
        "–".to_owned()
    } else {
        p.log.join("\n")
    };
    let facts = cards::lined(&[
        fact("Owl", &p.owl),
        fact("This Mac", &p.mac),
        fact("macOS", &p.macos),
    ]);
    let head = label("Last messages", Style::Head);
    let all = column(&[&facts, &line_of(WIDTH - 32.0), &head, &lines(&log)], 12.0);
    let card = column(&[&cards::boxed(&all)], 0.0);
    let p = Rc::new(p);
    let (copied, opened) = (p.clone(), p);
    welcome::sheet(
        "Report a Problem",
        "This opens a public form on GitHub with what you see here filled in. Say what happened there, and send it yourself. Owl sends nothing.",
        &[card],
        None,
        None,
        &[
            ("Cancel", None),
            ("Copy", Some(Rc::new(move || copy_text(&copied.text())))),
            (
                "Open the Form",
                Some(Rc::new(move || {
                    open_url(&opened.address());
                    welcome::close();
                })),
            ),
        ],
    );
}

pub fn idea() {
    open_url(feedback::IDEA);
}

fn line_of(w: f64) -> Retained<NSBox> {
    let l = line();
    width(&l, w);
    l
}
