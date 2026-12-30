//! The Settings window.
use super::board::up;
use super::figures::STYLES;
use super::kit::*;
use super::outline::{Icon, List, Row};
use super::sorter::{Line, Sorter};
use super::{app, env, flow, regular, update};
use crate::fsutil;
use crate::i18n::{self, tr};
use crate::settings::{ALERTS, MENU_ITEMS};
use crate::{ops, schedule, selfremove, selfupdate};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::rc::Rc;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlPrefsDelegate"]
    #[ivars = ()]
    struct Closer;

    unsafe impl NSObjectProtocol for Closer {}

    unsafe impl NSWindowDelegate for Closer {
        #[unsafe(method(windowWillClose:))]
        fn close(&self, _n: &NSNotification) {
            on_main(|| {
                if let Some(a) = app() {
                    a.prefs_closed();
                }
            });
        }
    }
);

pub struct Prefs {
    win: Retained<NSWindow>,
    /// To open it at one page.
    pub tabs: Retained<NSTabViewController>,
    awake_time: Retained<NSPopUpButton>,
    awake_display: Retained<NSSwitch>,
}

const WIDTH: f64 = 520.0;

fn pane(views: &[&NSView]) -> View {
    let col = column(views, 10.0);
    col.setEdgeInsets(NSEdgeInsets {
        top: 22.0,
        left: 26.0,
        bottom: 24.0,
        right: 26.0,
    });
    let v = NSView::new(mtm());
    fill(&col, &v, [0.0; 4]);
    width(&v, WIDTH);
    v
}

/// A label on the left and a control on the right, as in System Settings.
pub(super) fn field(title: &str, about: &str, c: &NSView) -> Retained<NSStackView> {
    let t = label(title, Style::Body);
    let words = column(&[&t], 2.0);
    if !about.is_empty() {
        words.addArrangedSubview(&para(about, Style::Small, 320.0));
    }
    let sp = spacer();
    let r = row(&[&words, &sp, c], 12.0);
    width(&r, WIDTH - 52.0);
    r
}

pub(super) fn switch(
    name: &str,
    on_now: bool,
    f: impl Fn(bool, &NSSwitch) + 'static,
) -> Retained<NSSwitch> {
    let s = NSSwitch::new(mtm());
    s.setState(if on_now {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    s.setAccessibilityLabel(Some(&ns(&tr(name))));
    s.setAccessibilityIdentifier(Some(&ns(name)));
    let me = objc2::rc::Weak::from_retained(&s);
    on(&s, move || {
        if let Some(s) = me.load() {
            f(s.state() == NSControlStateValueOn, &s);
        }
    });
    s
}

fn change(f: impl FnOnce(&mut crate::settings::Settings)) {
    if let Some(a) = app() {
        a.change(f);
    }
}

fn general() -> View {
    let s = app()
        .map(|a| a.settings.borrow().clone())
        .unwrap_or_default();
    let login = switch(
        "Open Owl at login",
        crate::sys::loginitem_self::enabled(&env()),
        |on, sw| {
            if let Err(e) = crate::sys::loginitem_self::set(&env(), on) {
                sw.setState(if on {
                    NSControlStateValueOff
                } else {
                    NSControlStateValueOn
                });
                tell(
                    "The login item was not changed",
                    &format!(
                        "{e}. You can also add Owl in System Settings > General > Login Items."
                    ),
                );
            }
        },
    );
    const LOOKS: &[&str] = &["system", "light", "dark"];
    let look = popup(
        &["Same as macOS", "Light", "Dark"],
        LOOKS.iter().position(|l| *l == s.appearance).unwrap_or(0),
        "Appearance",
        |i| change(|s| s.appearance = LOOKS[i.min(2)].into()),
    );
    let langs: Vec<&str> = i18n::CHOICES.iter().map(|c| c.1).collect();
    let language = popup(
        &langs,
        i18n::CHOICES
            .iter()
            .position(|c| c.0 == s.language)
            .unwrap_or(0),
        "Language",
        |i| {
            let to = i18n::CHOICES[i.min(i18n::CHOICES.len() - 1)].0;
            if let Some(a) = app() {
                a.change(|s| s.language = to.into());
                on_main(|| {
                    if let Some(a) = app() {
                        a.respeak();
                    }
                });
            }
        },
    );
    let trace = switch("Follow new files", s.trace, |on, _| {
        if let Some(a) = app() {
            a.follow(on);
        }
    });
    let every: Vec<&str> = schedule::EVERY.iter().map(|e| e.1).collect();
    let now = schedule::EVERY.iter().position(|e| e.0 == s.clean_every);
    let clean = popup(&every, now.unwrap_or(0), "Clean regularly", |i| {
        let to = schedule::EVERY[i.min(schedule::EVERY.len() - 1)].0;
        change(|s| s.clean_every = to.into());
        // Starts to count, so that the line below can say when.
        schedule::due(&env(), fsutil::now());
        regular::refresh();
        if to != "never" && env().live {
            crate::sys::notify::request(|_| {});
        }
    });
    let cleaned = regular::line();
    let fda = env().full_disk_access();
    let access = button(
        if fda {
            "Privacy Settings…"
        } else {
            "Allow…"
        },
        super::welcome::show,
    );
    pane(&[
        &field(
            "Open Owl at login",
            "Only the menu bar items appear, not the window.",
            &login,
        ),
        &line(),
        &field("Appearance", "", &look),
        &line(),
        &field("Language", "", &language),
        &line(),
        &field(
            "Follow new files",
            "Install Trace notes which app creates which file, for a more complete uninstall later.",
            &trace,
        ),
        &line(),
        &field(
            "Clean regularly",
            "While Owl is open. Moves only what Clean selects by itself to the Trash, and tells you.",
            &clean,
        ),
        &cleaned,
        &line(),
        &field(
            "Full Disk Access",
            if fda {
                "Allowed. Owl can check everything."
            } else {
                "Not allowed. Owl works, but cannot look into other apps' containers, Mail or the Trash."
            },
            &access,
        ),
    ])
}

/// How the readings stand in the menu bar.
const HOW: &[&str] = &[
    "Together: click a figure for its panel, or beside it for everything",
    "Separate: each reading opens its own panel",
];

/// Every figure, those that are shown first and in their order.
fn figures(chosen: &[String]) -> Vec<Line> {
    let all = || MENU_ITEMS.iter().filter(|m| m.0 != "owl");
    let shown = chosen.iter().filter_map(|c| all().find(|m| m.0 == c));
    let rest = all().filter(|m| !chosen.iter().any(|c| c == m.0));
    shown
        .map(|m| (m.0, m.1, true))
        .chain(rest.map(|m| (m.0, m.1, false)))
        .collect()
}

fn chosen() -> Vec<String> {
    app()
        .map(|a| a.settings.borrow().menu_items.clone())
        .unwrap_or_default()
}

fn bar() -> View {
    let s = app()
        .map(|a| a.settings.borrow().clone())
        .unwrap_or_default();
    let on = !s.menu_items.is_empty();
    let list = Sorter::new(&figures(&s.menu_items), |now| {
        let mut to: Vec<String> = now.iter().filter(|l| l.2).map(|l| l.0.into()).collect();
        // A list that is only put in order does not bring Owl back to the menu bar.
        if !to.is_empty() || !chosen().is_empty() {
            to.push("owl".into());
        }
        change(move |s| s.menu_items = to);
    });
    let l = list.clone();
    let how = radios(HOW, usize::from(s.menu_split), move |i| {
        change(move |s| {
            s.menu_split = i == 1;
            // Without readings there would be nothing to stand on its own.
            if i == 1 && s.menu_items.len() < 2 {
                s.menu_items = ["owl", "cpu", "memory"].map(str::to_owned).to_vec();
            }
        });
        l.fill(&figures(&chosen()));
    });
    let looks: Vec<&str> = STYLES.iter().map(|t| t.1).collect();
    let look = popup(
        &looks,
        STYLES.iter().position(|t| t.0 == s.menu_style).unwrap_or(0),
        "Look",
        |i| change(|s| s.menu_style = STYLES[i.min(STYLES.len() - 1)].0.into()),
    );
    let colors = popup(
        &["Mono", "Colors"],
        usize::from(s.menu_colors),
        "Color",
        |i| change(|s| s.menu_colors = i == 1),
    );
    let beside = switch("Temperature beside CPU and GPU", s.menu_beside, |on, _| {
        change(move |s| s.menu_beside = on)
    });
    const EVERY: &[u32] = &[2, 3, 5, 10, 30];
    let every = popup(
        &[
            "2 seconds",
            "3 seconds",
            "5 seconds",
            "10 seconds",
            "30 seconds",
        ],
        EVERY
            .iter()
            .position(|e| *e == s.background_interval)
            .unwrap_or(1),
        "Update every",
        |i| change(|s| s.background_interval = EVERY[i.min(4)]),
    );
    let (h, l) = (how.clone(), list.clone());
    let owl = checkbox("Show Owl in the menu bar", on, move |on| {
        h.iter().for_each(|h| h.setEnabled(on));
        change(move |s| s.menu_items = if on { vec!["owl".into()] } else { vec![] });
        l.fill(&figures(&chosen()));
    });
    how.iter().for_each(|h| h.setEnabled(on));
    let scroll = scrolling(&list.view);
    scroll.setBorderType(NSBorderType::BezelBorder);
    height(&scroll, 198.0);
    width(&scroll, WIDTH - 52.0);
    let note = para(
        "Tick what you want to see, and drag it into your order. Without any reading, Owl shows its symbol.",
        Style::Small,
        WIDTH - 52.0,
    );
    let mut all: Vec<Retained<NSView>> = vec![];
    if on && app().is_some_and(|a| !a.bar.borrow().seen()) {
        let r = unseen(WIDTH - 52.0);
        width(&r, WIDTH - 52.0);
        all.push(up(&r));
    }
    all.push(up(&owl));
    all.extend(how.iter().map(|b| up(b)));
    all.push(up(&scroll));
    all.push(up(&note));
    all.push(up(&field("Look", "", &look)));
    all.push(up(&field(
        "Color",
        "With colors, a figure turns orange when the battery is low or memory is short.",
        &colors,
    )));
    all.push(up(&field("Temperature beside CPU and GPU", "", &beside)));
    all.push(up(&field("Update every", "", &every)));
    let all: Vec<&NSView> = all.iter().map(|v| &**v).collect();
    pane(&all)
}

/// macOS does not show Owl's item, and where that is changed.
pub(super) fn unseen(wide: f64) -> Retained<NSStackView> {
    let icon = mark("menubar.rectangle", 15.0);
    let title = label("Owl is not visible in the menu bar", Style::Body);
    let why = para(
        "There is no room for it, or it is switched off in System Settings.",
        Style::Small,
        wide - 230.0,
    );
    let words = column(&[&title, &why], 1.0);
    let go = button("Menu Bar Settings…", || {
        open_url("x-apple.systempreferences:com.apple.ControlCenter-Settings.extension");
    });
    row(&[&icon, &words, &spacer(), &go], 10.0)
}

/// What the button in the panels does with one press.
fn awake_pane() -> (View, Retained<NSPopUpButton>, Retained<NSSwitch>) {
    use crate::awake::{LIMITS, TIMES};
    let s = app()
        .map(|a| a.settings.borrow().clone())
        .unwrap_or_default();
    let choice = |of: &'static [(u32, &'static str)], now: u32, name: &str, f: fn(u32)| {
        let names: Vec<&str> = of.iter().map(|t| t.1).collect();
        let at = of.iter().position(|t| t.0 == now).unwrap_or(0);
        popup(&names, at, name, move |i| f(of[i.min(of.len() - 1)].0))
    };
    let time = choice(TIMES, s.awake_minutes, "Keep awake for", |m| {
        change(move |s| s.awake_minutes = m);
    });
    let low = choice(
        LIMITS,
        s.awake_battery,
        "Stop when the battery is low",
        |m| change(move |s| s.awake_battery = m),
    );
    let display = switch("Keep the display on too", s.awake_display, |on, _| {
        if let Some(a) = app() {
            a.awake_with_display(on);
        }
    });
    let intro = para(
        "The button at the bottom of every panel in the menu bar keeps this Mac awake, and the arrow beside it chooses for how long. Closing the lid still puts the Mac to sleep.",
        Style::Small,
        WIDTH - 52.0,
    );
    let (a, b) = (line(), line());
    let how_long = field(
        "Keep awake for",
        "The last choice counts for the next time.",
        &time,
    );
    let screen = field(
        "Keep the display on too",
        "Otherwise only the display sleeps.",
        &display,
    );
    let mut all: Vec<&NSView> = vec![&intro, &how_long, &a, &screen];
    let low = field(
        "Stop when the battery is low",
        "Owl tells you when this happens.",
        &low,
    );
    // Without a battery there is nothing to choose.
    if crate::sys::battery::read().is_some() {
        all.extend([&*b as &NSView, &low]);
    }
    (pane(&all), time, display)
}

fn alerts() -> View {
    let s = app()
        .map(|a| a.settings.borrow().clone())
        .unwrap_or_default();
    let intro = para(
        "Owl can notify you while it is open. All alerts are off until you switch them on.",
        Style::Small,
        WIDTH - 52.0,
    );
    let mut rows: Vec<Retained<NSStackView>> = Vec::new();
    for (k, title, unit, _) in ALERTS {
        let Some(a) = s.alerts.get(*k) else { continue };
        let key = (*k).to_owned();
        let sw = switch(title, a.on, move |on, _| {
            let k = key.clone();
            change(move |s| {
                if let Some(a) = s.alerts.get_mut(&k) {
                    a.on = on;
                }
            });
            if on && env().live {
                // macOS asks the user once, and only because an alert was just switched on.
                crate::sys::notify::request(|ok| {
                    if !ok {
                        on_main(|| {
                            tell(
                                "Notifications are off for Owl",
                                "Allow them in System Settings > Notifications to see alerts.",
                            )
                        });
                    }
                });
            }
        });
        if unit.is_empty() {
            rows.push(field(title, "", &sw));
            continue;
        }
        let f = NSTextField::textFieldWithString(&ns(&format!("{:.0}", a.limit)), mtm());
        f.setAlignment(NSTextAlignment::Right);
        f.setAccessibilityLabel(Some(&ns(&format!("{}, {unit}", tr(title)))));
        f.setAccessibilityIdentifier(Some(&ns(&format!("limit {k}"))));
        width(&f, 52.0);
        let (me, key, was) = (objc2::rc::Weak::from_retained(&f), (*k).to_owned(), a.limit);
        on(&f, move || {
            let Some(f) = me.load() else { return };
            match f
                .stringValue()
                .to_string()
                .trim()
                .replace(',', ".")
                .parse::<f64>()
            {
                Ok(n) if n > 0.0 && n < 100_000.0 => {
                    let k = key.clone();
                    change(move |s| {
                        if let Some(a) = s.alerts.get_mut(&k) {
                            a.limit = n;
                        }
                    });
                }
                _ => f.setStringValue(&ns(&format!("{was:.0}"))),
            }
        });
        let u = label(unit, Style::Body);
        width(&u, 24.0);
        let c = row(&[&f, &u, &sw], 6.0);
        rows.push(field(title, "", &c));
    }
    let mut all: Vec<&NSView> = vec![&intro];
    all.extend(rows.iter().map(|r| &***r as &NSView));
    pane(&all)
}

fn exclusions() -> View {
    let intro = para(
        "Owl never removes these files and folders, or anything inside them.",
        Style::Small,
        WIDTH - 52.0,
    );
    let l = List::new("Kept files and folders", "", &[], true);
    l.scroll.setBorderType(NSBorderType::LineBorder);
    height(&l.scroll, 200.0);
    width(&l.scroll, WIDTH - 52.0);
    let fill_in = |l: &List| {
        let e = env();
        let v = app()
            .map(|a| a.settings.borrow().exclusions.clone())
            .unwrap_or_default();
        let mut rows: Vec<Row> = v
            .iter()
            .map(|p| Row {
                icon: Icon::File(p.clone()),
                path: Some(p.clone()),
                ..Row::new(p.to_string_lossy(), e.pretty(p))
            })
            .collect();
        if rows.is_empty() {
            rows.push(Row {
                fixed: true,
                icon: Icon::Plain("lock.open".into()),
                sub: "Add what Owl must never touch, or use Always Keep This in any list".into(),
                words: true,
                ..Row::new("", "Nothing is excluded")
            });
        }
        l.set(rows);
    };
    fill_in(&l);
    let a = l.clone();
    let add = button("Add…", move || {
        let a = a.clone();
        choose(
            "Keep",
            "Choose files or folders Owl must never remove.",
            true,
            true,
            move |v| {
                if let Some(app) = app() {
                    app.add_exclusions(&v);
                }
                flow::changed();
                fill_in(&a);
            },
        );
    });
    let b = l.clone();
    let del = button("Remove from List", move || {
        let v = b.paths();
        change(|s| s.exclusions.retain(|p| !v.contains(p)));
        flow::changed();
        fill_in(&b);
    });
    let r = row(&[&add, &del], 8.0);
    pane(&[&intro, &l.scroll, &r])
}

fn usage_pane() -> View {
    let s = app()
        .map(|a| a.settings.borrow().clone())
        .unwrap_or_default();
    let track = switch("Record App Usage", s.usage_tracking, |on, _| {
        change(|s| s.usage_tracking = on);
    });
    const DAYS: &[u32] = &[7, 14, 30, 90];
    let keep = popup(
        &["7 days", "14 days", "30 days", "90 days"],
        DAYS.iter().position(|d| *d == s.usage_days).unwrap_or(2),
        "Keep For",
        |i| change(|s| s.usage_days = DAYS[i.min(3)]),
    );
    let space = label(&super::usage::space_used(), Style::Body);
    let space_weak = objc2::rc::Weak::from_retained(&space);
    let delete = button("Delete Recorded Data…", move || {
        let sw = space_weak.clone();
        ask(
            "Delete everything Owl recorded about app usage?",
            "This cannot be undone. Your apps and settings stay as they are.",
            &["Delete Data", "Cancel"],
            true,
            move |i| {
                if i == 0 {
                    if let Err(e) = crate::usage::store::delete_all(&env()) {
                        tell("Could not delete usage data", &e);
                    }
                    if let Some(l) = sw.load() {
                        set_name(&l, &super::usage::space_used());
                    }
                }
            },
        );
    });
    pane(&[
        &field(
            "Record App Usage",
            "Shows how much each app uses, and when. It is recorded on this Mac and never leaves it.",
            &track,
        ),
        &line(),
        &field(
            "Keep For",
            "The figures of each day. They never take more than 20 MB.",
            &keep,
        ),
        &line(),
        &field("Space Used", "", &space),
        &line(),
        &row(&[&spacer(), &delete], 8.0),
    ])
}

fn owl() -> View {
    let text = para(
        "Removes Owl, its settings, its history, its login item, its protected copies and its privacy permissions, then tells you the result.",
        Style::Small,
        300.0,
    );
    let go = button("Uninstall Owl…", remove_owl);
    let words = column(&[&label("Uninstall Owl", Style::Body), &text], 2.0);
    let sp = spacer();
    let r = row(&[&words, &sp, &go], 12.0);
    width(&r, WIDTH - 52.0);
    let s = app()
        .map(|a| a.settings.borrow().clone())
        .unwrap_or_default();
    let v = label(&format!("Owl {}", selfupdate::VERSION), Style::Head);
    let (status, next, check) = update::lines();
    let state = column(&[&v, &status, &next], 2.0);
    let sp = spacer();
    let top = row(&[&state, &sp, &check], 12.0);
    width(&top, WIDTH - 52.0);
    // The hours of the day, after "at any time".
    let hours: Vec<String> = std::iter::once("Any Time".to_owned())
        .chain((0..24).map(|h| format!("{h:02}:00")))
        .collect();
    let hours: Vec<&str> = hours.iter().map(String::as_str).collect();
    let hour = popup(
        &hours,
        s.update_hour.map_or(0, |h| h.min(23) as usize + 1),
        "Time of day",
        |i| {
            change(|s| s.update_hour = i.checked_sub(1).map(|h| h as u32));
            update::refresh();
        },
    );
    let by_itself = switch(
        "Install new versions automatically",
        s.update_install,
        |on, _| {
            change(|s| s.update_install = on);
            update::refresh();
        },
    );
    let now = selfupdate::EVERY
        .iter()
        .position(|e| e.0 == s.update_check)
        .unwrap_or(0);
    let (h, b) = (hour.clone(), by_itself.clone());
    let names: Vec<&str> = selfupdate::EVERY.iter().map(|e| e.1).collect();
    let every = popup(&names, now, "Look for new versions", move |i| {
        h.setEnabled(i > 0);
        b.setEnabled(i > 0);
        change(|s| s.update_check = selfupdate::EVERY[i.min(3)].0.into());
        update::refresh();
    });
    // One edge for both menus.
    width(&every, 150.0);
    width(&hour, 150.0);
    let usable = selfupdate::usable(&env());
    check.setEnabled(usable);
    every.setEnabled(usable);
    hour.setEnabled(usable && now > 0);
    by_itself.setEnabled(usable && now > 0);
    let every = field(
        "Look for new versions",
        "Owl asks for its latest version. Nothing about you or your Mac is sent.",
        &every,
    );
    let hour = field(
        "Time of day",
        "If the Mac is off or asleep then, Owl looks as soon as it can.",
        &hour,
    );
    let by_itself = field(
        "Install new versions automatically",
        "Owl does this while none of its windows is open, or when you quit it.",
        &by_itself,
    );
    let report = button("Report a Problem…", super::report::problem);
    let report = field(
        "Something is wrong?",
        "Opens a form on GitHub. You see what is in it first, and send it yourself.",
        &report,
    );
    pane(&[
        &top,
        &line(),
        &every,
        &hour,
        &by_itself,
        &line(),
        &report,
        &line(),
        &r,
    ])
}

fn remove_owl() {
    let e = env();
    let p = selfremove::plan(&e);
    let mut text = format!(
        "This removes:\n{}",
        p.paths
            .iter()
            .map(|p| format!("• {}", e.pretty(p)))
            .collect::<Vec<_>>()
            .join("\n")
    );
    if p.vault || ops::has_vault(&e) {
        text += "\n• the protected copies of system files (needs an administrator)";
    }
    if p.undoable > 0 {
        text += &format!(
            "\n\n{} can still be undone. That will no longer be possible. Files already in the Trash stay there.",
            fsutil::count(p.undoable, "operation")
        );
    }
    ask(
        "Uninstall Owl?",
        &text,
        &["Uninstall Owl", "Cancel"],
        true,
        |i| {
            if i != 0 {
                return;
            }
            let e = env();
            if let Some(a) = app() {
                a.leave();
            }
            flow::change(
                move || selfremove::run(&e),
                |r| {
                    let (title, text) = match r {
                        Ok(r) if r.left.is_empty() && !r.unchecked.is_empty() => (
                            "Owl is gone".to_owned(),
                            format!(
                                "Owl could not check these places, so something may be left there:\n{}",
                                r.unchecked
                                    .iter()
                                    .map(|l| format!("• {}", l.what))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            ),
                        ),
                        Ok(r) if r.left.is_empty() => (
                            "Owl is gone".to_owned(),
                            "Nothing of it is left on this Mac. It closes now.".to_owned(),
                        ),
                        Ok(r) => (
                            format!("{} left", fsutil::count(r.left.len(), "item")),
                            r.left
                                .iter()
                                .map(|l| format!("{}\n{}. {}.", l.what, l.why, l.action))
                                .collect::<Vec<_>>()
                                .join("\n\n"),
                        ),
                        Err(w) => {
                            if let Some(a) = app() {
                                a.stay();
                            }
                            fail("Owl was not removed", &w);
                            return;
                        }
                    };
                    if let Some(a) = app() {
                        a.gone();
                    }
                    // Leaves without saving anything, so nothing is written again.
                    ask(&title, &text, &["Close"], false, |_| std::process::exit(0));
                },
            );
        },
    );
}

impl Prefs {
    pub fn new() -> Rc<Self> {
        let tabs = NSTabViewController::new(mtm());
        tabs.setTabStyle(NSTabViewControllerTabStyle::Toolbar);
        let add = |title: &str, sym: &str, v: View| {
            let c = NSViewController::new(mtm());
            c.setTitle(Some(&ns(&tr(title))));
            v.layoutSubtreeIfNeeded();
            c.setPreferredContentSize(v.fittingSize());
            c.setView(&v);
            let i = NSTabViewItem::tabViewItemWithViewController(&c);
            i.setLabel(&ns(&tr(title)));
            i.setImage(symbol(sym).as_deref());
            tabs.addTabViewItem(&i);
        };
        add("General", "gearshape", general());
        add("Menu Bar", "menubar.rectangle", bar());
        add("Alerts", "bell", alerts());
        let (awake, awake_time, awake_display) = awake_pane();
        add("Keep Awake", "cup.and.saucer", awake);
        add("Exclusions", "lock", exclusions());
        add("Usage", "chart.bar", usage_pane());
        add("Owl", "info.circle", owl());
        let win = NSWindow::windowWithContentViewController(&tabs);
        win.setStyleMask(NSWindowStyleMask::Titled | NSWindowStyleMask::Closable);
        win.setToolbarStyle(NSWindowToolbarStyle::Preference);
        win.setRestorable(false);
        // SAFETY: held by Rust until it closes.
        unsafe { win.setReleasedWhenClosed(false) };
        let d = Closer::alloc(mtm()).set_ivars(());
        // SAFETY: plain init of NSObject.
        let d: Retained<Closer> = unsafe { msg_send![super(d), init] };
        win.setDelegate(Some(ProtocolObject::from_ref(&*d)));
        keep(&win, &d);
        win.center();
        Rc::new(Self {
            win,
            tabs,
            awake_time,
            awake_display,
        })
    }

    /// Shows what was chosen elsewhere.
    pub fn show_awake(&self, s: &crate::settings::Settings) {
        if let Some(i) = crate::awake::TIMES
            .iter()
            .position(|t| t.0 == s.awake_minutes)
        {
            self.awake_time.selectItemAtIndex(i as isize);
        }
        self.awake_display.setState(isize::from(s.awake_display));
    }

    pub fn select(&self, pane: &str) {
        let name = tr(pane);
        let items = self.tabs.tabViewItems();
        if let Some(i) = items.iter().position(|i| i.label().to_string() == name) {
            self.tabs.setSelectedTabViewItemIndex(i as isize);
        }
    }

    pub fn window(&self) -> Retained<NSWindow> {
        self.win.clone()
    }

    /// Closes without telling the app, which opens it again in another language.
    pub fn leave(&self) {
        self.win.setDelegate(None);
        self.win.close();
    }

    pub fn front(&self) {
        self.win.makeKeyAndOrderFront(None);
    }
}
