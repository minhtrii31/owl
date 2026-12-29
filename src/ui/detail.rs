//! Everything about one kind of reading, over the whole width of the Overview page.
use super::board::{Board, Chosen, up};
use super::cards::{self, Kind};
use super::kit::*;
use super::readings;
use crate::monitor::Shared;
use objc2::rc::Retained;
use objc2_app_kit::*;
use std::rc::Rc;

/// One group of readings with its name above it.
struct Part {
    plate: Retained<cards::Plate>,
    name: Retained<NSTextField>,
    title: View,
    foot: Retained<NSLayoutConstraint>,
    board: Rc<Board>,
}

pub struct Detail {
    pub view: View,
    /// The graph the page is about.
    lead: Rc<Board>,
    foot: Retained<NSLayoutConstraint>,
    over: View,
    parts: Vec<Part>,
    grid: Retained<cards::Grid>,
}

impl Detail {
    /// `all`: the kinds that have a page. `turn` goes to another one, or back to all cards.
    pub fn new(
        kind: Kind,
        all: &[Option<Kind>],
        turn: impl Fn(Option<Kind>) + Clone + 'static,
    ) -> Self {
        let disk = Chosen::default();
        let mut ids = readings::sections(kind).iter();
        let lead = Board::section(kind, ids.next().copied().unwrap_or_default(), true, &disk);
        let t = turn.clone();
        let back = icon_button("chevron.backward", "Back", move || {
            // The button goes away with the page.
            let t = t.clone();
            later(0.0, move || t(None));
        });
        back.setKeyEquivalent(&ns("\u{1b}"));
        let head = row(
            &[
                &back,
                &mark(kind.symbol(), 17.0),
                &super::panel::heading(kind, all, turn),
                &spacer(),
                &lead.aside,
                &lead.headline,
            ],
            6.0,
        );
        let (inner, foot) = trimmed(&lead.stage);
        let plate = cards::boxed(&inner);
        let (above, over) = (NSView::new(mtm()), NSView::new(mtm()));
        fill(&head, &above, [14.0, 24.0, 0.0, 20.0]);
        fill(&plate, &over, [12.0, 20.0, 2.0, 20.0]);
        let parts: Vec<Part> = ids
            .map(|id| {
                let board = Board::section(kind, id, false, &disk);
                let name = label("", Style::Head);
                // In line with the rows.
                let title = NSView::new(mtm());
                fill(&name, &title, [0.0, 8.0, 0.0, 8.0]);
                let (inner, foot) = trimmed(&board.stage);
                let col = column(&[&title, &inner], 6.0);
                stretch(&inner, &col, 0.0);
                let plate = cards::hold(&col);
                Part {
                    plate,
                    name,
                    title,
                    board,
                    foot,
                }
            })
            .collect();
        let grid = cards::grid(parts.iter().map(|p| &*p.plate), true);
        let all = column(&[&above, &over, &grid], 0.0);
        for v in [&*above as &NSView, &over, &grid] {
            stretch(v, &all, 0.0);
        }
        Self {
            view: up(&scrolling(&all)),
            lead,
            foot,
            over,
            parts,
            grid,
        }
    }

    pub fn show(&self, d: &Shared) {
        self.lead.show(d);
        trim(&self.foot, &self.lead);
        self.over.setHidden(self.lead.is_empty());
        let mut moved = false;
        for p in &self.parts {
            moved |= p.board.show(d);
            trim(&p.foot, &p.board);
            let name = p.board.name();
            moved |= p.plate.isHidden() != name.is_none();
            p.plate.setHidden(name.is_none());
            p.title.setHidden(p.board.named());
            set(&p.name, name.unwrap_or_default());
        }
        if moved {
            self.grid.setNeedsLayout(true);
        }
    }

    pub fn wants(&self) -> u32 {
        let parts = self.parts.iter().map(|p| p.board.wants());
        parts.fold(self.lead.wants(), |a, b| a | b)
    }
}

/// The rows of a board, and what their lower edge hangs on.
fn trimmed(stage: &NSView) -> (View, Retained<NSLayoutConstraint>) {
    let v = NSView::new(mtm());
    stage.setTranslatesAutoresizingMaskIntoConstraints(false);
    v.addSubview(stage);
    let foot = v
        .bottomAnchor()
        .constraintEqualToAnchor(&stage.bottomAnchor());
    activate(&[
        stage.topAnchor().constraintEqualToAnchor(&v.topAnchor()),
        stage
            .leadingAnchor()
            .constraintEqualToAnchor(&v.leadingAnchor()),
        stage
            .trailingAnchor()
            .constraintEqualToAnchor(&v.trailingAnchor()),
        foot.clone(),
    ]);
    (v, foot)
}

/// The place for the time is empty until someone points at a graph, so it stands in the margin.
fn trim(foot: &NSLayoutConstraint, board: &Board) {
    foot.setConstant(if board.timed() { -10.0 } else { 0.0 });
}
