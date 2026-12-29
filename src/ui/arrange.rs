//! The list in which the groups of a panel are shown, hidden and put in order.
use super::board::Board;
use super::cards::Kind;
use super::kit::*;
use super::panel::{faint, then};
use super::sorter::{Line, Sorter};
use super::{app, readings};
use crate::monitor::Shared;
use crate::settings::Layout;
use objc2::rc::Retained;
use objc2_app_kit::*;
use objc2_foundation::*;
use std::rc::Rc;

pub struct Arrange {
    pub view: Retained<NSStackView>,
    /// Its lines hold it only weakly.
    _list: Rc<Sorter>,
}

fn layout(kind: Option<Kind>) -> Layout {
    app()
        .and_then(|a| {
            let s = a.settings.borrow();
            s.panels.get(readings::key(kind)).cloned()
        })
        .unwrap_or_default()
}

fn keep(kind: Option<Kind>, board: &Board, l: Layout) {
    board.arrange(&l);
    let key = readings::key(kind);
    if let Some(a) = app() {
        a.change(move |s| {
            if l == Layout::default() {
                s.panels.remove(key);
            } else {
                s.panels.insert(key.into(), l);
            }
        });
    }
}

fn lines(kind: Option<Kind>, board: &Board, d: &Shared) -> Vec<Line> {
    let hidden = layout(kind).hidden;
    let all = board.all(d);
    let on = |id: &str| !hidden.iter().any(|h| h == id);
    all.iter().map(|b| (b.id, b.name, on(b.id))).collect()
}

impl Arrange {
    pub fn new(kind: Option<Kind>, board: Rc<Board>, d: &Shared) -> Self {
        let b = board.clone();
        let list = Sorter::new(&lines(kind, &board, d), move |now| {
            keep(kind, &b, changed(now, &layout(kind)));
        });
        let about = para(
            "Drag to change the order, or press Option with an arrow key.",
            Style::Small,
            280.0,
        );
        faint(&about);
        let l = Rc::downgrade(&list);
        let back = button("Back to Default", move || {
            keep(kind, &board, Layout::default());
            if let (Some(l), Some(a)) = (l.upgrade(), app())
                && let Ok(d) = a.monitor.data.lock()
            {
                l.fill(&lines(kind, &board, &d));
            }
        });
        let hide = button("Hide from Menu Bar…", || {
            let Some(k) = super::menubar::open_key() else {
                return;
            };
            then(move || {
                if let Some(a) = app() {
                    a.hide_item(&k);
                }
            });
        });
        let foot = row(&[&back, &spacer(), &hide], 8.0);
        let view = column(&[&about, &list.view, &foot], 6.0);
        view.setEdgeInsets(NSEdgeInsets {
            top: 4.0,
            left: 8.0,
            bottom: 4.0,
            right: 8.0,
        });
        stretch(&list.view, &view, 8.0);
        stretch(&foot, &view, 8.0);
        Self { view, _list: list }
    }
}

/// What the lines say now, and behind it what is only absent now, such as an adapter that is not
/// plugged in.
fn changed(now: &[Line], old: &Layout) -> Layout {
    let absent = |o: &&String| !now.iter().any(|n| n.0 == *o);
    let order = now.iter().map(|n| n.0.to_owned());
    let hidden = now.iter().filter(|n| !n.2).map(|n| n.0.to_owned());
    Layout {
        order: order
            .chain(old.order.iter().filter(absent).cloned())
            .collect(),
        hidden: hidden
            .chain(old.hidden.iter().filter(absent).cloned())
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_that_is_absent_keeps_its_wish() {
        let old = Layout {
            order: ["b", "x", "a"].map(str::to_owned).to_vec(),
            hidden: ["x", "a"].map(str::to_owned).to_vec(),
        };
        let now = changed(&[("a", "A", true), ("b", "B", false)], &old);
        assert_eq!(now.order, ["a", "b", "x"]);
        assert_eq!(now.hidden, ["b", "x"]);
    }
}
