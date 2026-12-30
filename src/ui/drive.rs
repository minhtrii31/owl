//! Debug builds only: runs a script against the real controls and saves pictures.
//! `OWL_DRIVE=<script>`, `OWL_SHOTS=<folder>`. One command per line.
use super::kit::*;
use super::outline::Outline;
use super::{app, env};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

type Window = Retained<NSWindow>;

fn windows() -> Vec<Window> {
    let a = NSApplication::sharedApplication(mtm());
    let mut v: Vec<Window> = a
        .windows()
        .iter()
        .filter(|w| w.isVisible() && w.frame().size.height > 60.0)
        .collect();
    // Sheets and panels first, as a user would see them.
    let prefs = app().and_then(|a| a.prefs.borrow().as_ref().map(|p| p.window()));
    v.sort_by_key(|w| {
        (
            w.sheetParent().is_none(),
            prefs.as_ref() != Some(w),
            !w.isKeyWindow(),
        )
    });
    v
}

fn ident(v: &NSView) -> String {
    // SAFETY: a getter every view has.
    let s: Option<Retained<NSString>> = unsafe { msg_send![v, accessibilityIdentifier] };
    s.map(|s| s.to_string()).unwrap_or_default()
}

fn walk(v: &NSView, f: &mut dyn FnMut(&NSView) -> bool) -> bool {
    !v.isHidden() && (f(v) || v.subviews().iter().any(|s| walk(&s, f)))
}

fn roots() -> Vec<View> {
    windows()
        .iter()
        .filter_map(|w| w.contentView())
        .filter_map(|v| {
            // SAFETY: the frame view contains the toolbar too.
            unsafe { v.superview() }.or(Some(v))
        })
        .collect()
}

fn texts() -> String {
    let mut out = String::new();
    for r in roots() {
        walk(&r, &mut |v| {
            if let Some(t) = v.downcast_ref::<NSTextField>() {
                out += &t.stringValue().to_string();
                out.push('\n');
            } else if let Some(b) = v.downcast_ref::<NSButton>() {
                out += &b.title().to_string();
                out.push('\n');
            } else if let Some(b) = v.downcast_ref::<NSComboButton>() {
                out += &b.title().to_string();
                out.push('\n');
            }
            false
        });
    }
    out
}

fn control(name: &str) -> Option<Retained<NSControl>> {
    for r in roots() {
        let mut hit = None;
        walk(&r, &mut |v| {
            let Some(c) = v.downcast_ref::<NSControl>() else {
                return false;
            };
            let id = ident(c);
            let title = c
                .downcast_ref::<NSButton>()
                .map(|b| b.title().to_string())
                .or_else(|| {
                    c.downcast_ref::<NSComboButton>()
                        .map(|b| b.title().to_string())
                })
                .unwrap_or_default();
            if id == name
                || title == name
                || (name.ends_with('*') && title.starts_with(name.trim_end_matches('*')))
            {
                hit = Some(retain(c));
                return true;
            }
            false
        });
        if hit.is_some() {
            return hit;
        }
    }
    None
}

fn list(name: &str) -> Option<Retained<Outline>> {
    let mut hit = None;
    for r in roots() {
        walk(&r, &mut |v| {
            if let Some(o) = v.downcast_ref::<Outline>()
                && (name == "*" && ident(o) != "Sections" || ident(o) == name)
            {
                hit = Some(retain(o));
                return true;
            }
            false
        });
    }
    hit
}

fn row_of(o: &Outline, text: &str) -> Option<isize> {
    (0..o.numberOfRows()).find(|n| {
        let mut found = false;
        if let Some(v) = o.viewAtColumn_row_makeIfNecessary(0, *n, true) {
            walk(&v, &mut |v| {
                found |= v
                    .downcast_ref::<NSTextField>()
                    .is_some_and(|t| t.stringValue().to_string().contains(text));
                false
            });
        }
        found
    })
}

/// The window as macOS shows it, with glass and shadows. An app may always picture its own windows.
fn from_server(w: u32) -> Option<Vec<u8>> {
    type Make = unsafe extern "C" fn(NSRect, u32, u32, u32) -> *mut objc2_core_graphics::CGImage;
    // SAFETY: the function has had this signature since 10.5; it is looked up because the SDK hides it.
    unsafe {
        let f = libc::dlsym(libc::RTLD_DEFAULT, c"CGWindowListCreateImage".as_ptr());
        if f.is_null() {
            return None;
        }
        let f: Make = std::mem::transmute(f);
        let null = rect(f64::INFINITY, f64::INFINITY, 0.0, 0.0);
        let i = f(null, 1 << 3, w, 1);
        let i = objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new(i)?);
        let b =
            NSBitmapImageRep::initWithCGImage(<NSBitmapImageRep as objc2::AnyThread>::alloc(), &i);
        (b.pixelsWide() > 10).then_some(())?;
        b.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
            .map(|d| d.to_vec())
    }
}

/// The window of Owl in front of all its others. AppKit does not list the one of an open menu.
fn newest() -> Option<u32> {
    type Copy = unsafe extern "C" fn(u32, u32) -> *mut NSArray<NSDictionary<NSString, AnyObject>>;
    // SAFETY: a function of CoreGraphics with this signature, whose result belongs to the caller.
    let all = unsafe {
        let f = libc::dlsym(libc::RTLD_DEFAULT, c"CGWindowListCopyWindowInfo".as_ptr());
        (!f.is_null()).then_some(())?;
        let f: Copy = std::mem::transmute(f);
        Retained::from_raw(f(1, 0))?
    };
    let number = |d: &NSDictionary<NSString, AnyObject>, key: &str| {
        d.objectForKey(&ns(key))
            .and_then(|n| n.downcast::<NSNumber>().ok())
            .map(|n| n.as_i64())
    };
    let me = i64::from(std::process::id());
    all.iter()
        .find(|d| number(d, "kCGWindowOwnerPID") == Some(me))
        .and_then(|d| number(&d, "kCGWindowNumber"))
        .map(|n| n as u32)
}

/// A picture of a window, made by the window server from Owl's own windows.
fn shot(name: &str) -> Result<(), String> {
    let dir = PathBuf::from(std::env::var_os("OWL_SHOTS").ok_or("OWL_SHOTS is not set")?);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let all = windows();
    let w = all
        .iter()
        .find(|w| w.sheetParent().is_some())
        .or_else(|| {
            all.iter()
                .find(|w| w.level() > 100 && w.frame().size.height > 60.0)
        })
        .or(all.first())
        .ok_or("no window")?;
    let v = w.contentView().ok_or("no content")?;
    // SAFETY: the frame view contains the toolbar too.
    let v = unsafe { v.superview() }.unwrap_or(v);
    if let Some(d) = from_server(w.windowNumber() as u32) {
        return std::fs::write(dir.join(format!("{name}.png")), d).map_err(|e| e.to_string());
    }
    v.displayIfNeeded();
    let r = v.bounds();
    let b = v
        .bitmapImageRepForCachingDisplayInRect(r)
        .ok_or("no bitmap")?;
    v.cacheDisplayInRect_toBitmapImageRep(r, &b);
    // SAFETY: no properties are passed.
    let d = unsafe {
        b.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
    .ok_or("no picture")?;
    std::fs::write(dir.join(format!("{name}.png")), d.to_vec()).map_err(|e| e.to_string())
}

fn act(line: &str) -> Result<(), String> {
    let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
    let rest = rest.trim();
    let a = app().ok_or("no app")?;
    let two = |what: &str| {
        rest.split_once(" | ")
            .ok_or(format!("{what} needs two values"))
    };
    match cmd {
        "page" => a.go(rest),
        // As if the regular moment had come.
        "regular" => super::regular::look(),
        "press" => {
            let c = control(rest).ok_or(format!("no control {rest}\n{}", texts()))?;
            if !c.isEnabled() {
                return Err(format!("{rest} is disabled"));
            }
            // SAFETY: no sender is needed. A combo button has no click of its own, so its action is sent.
            unsafe {
                if c.downcast_ref::<NSComboButton>().is_some() {
                    c.sendAction_to(c.action(), c.target().as_deref());
                } else {
                    c.performClick(None);
                }
            }
        }
        "disabled" => {
            let c = control(rest).ok_or(format!("no control {rest}"))?;
            if c.isEnabled() {
                return Err(format!("{rest} is enabled"));
            }
        }
        // menu <combo button> | <entry>
        "menu" => {
            let (c, e) = two("menu")?;
            let c = control(c).ok_or(format!("no control {c}"))?;
            let m = c
                .downcast_ref::<NSComboButton>()
                .map(|b| b.menu())
                .ok_or("not a combo button")?;
            let i = m.indexOfItemWithTitle(&ns(e));
            if i < 0 {
                return Err(format!("no entry {e}"));
            }
            m.performActionForItemAtIndex(i);
        }
        "choose" => {
            let (c, e) = two("choose")?;
            let c = control(c).ok_or(format!("no control {c}"))?;
            if let (None, Some(m)) = (c.downcast_ref::<NSPopUpButton>(), c.menu()) {
                let at = m.indexOfItemWithTitle(&ns(&crate::i18n::tr(e)));
                if at < 0 {
                    return Err(format!("no entry {e}"));
                }
                m.performActionForItemAtIndex(at);
                return Ok(());
            }
            let p = c.downcast_ref::<NSPopUpButton>().ok_or("not a pop-up")?;
            let e = &*crate::i18n::tr(e);
            if p.indexOfItemWithTitle(&ns(e)) < 0 {
                return Err(format!("no entry {e}"));
            }
            // In a pull-down menu each entry has an action of its own.
            if p.pullsDown() {
                let at = p.indexOfItemWithTitle(&ns(e));
                p.menu().ok_or("no menu")?.performActionForItemAtIndex(at);
                return Ok(());
            }
            p.selectItemWithTitle(&ns(e));
            // SAFETY: sends the control's own action.
            unsafe { c.sendAction_to(c.action(), c.target().as_deref()) };
        }
        "segment" => {
            let c = {
                let mut hit: Option<Retained<NSControl>> = None;
                for r in roots() {
                    walk(&r, &mut |v| {
                        v.downcast_ref::<NSSegmentedControl>().is_some_and(|s| {
                            hit = Some(retain::<NSControl>(s));
                            true
                        })
                    });
                }
                hit
            };
            let c = c.ok_or("no segments")?;
            let s = c
                .downcast_ref::<NSSegmentedControl>()
                .ok_or("no segments")?;
            s.setSelectedSegment(rest.parse().map_err(|_| "a number")?);
            // SAFETY: sends the control's own action.
            unsafe { c.sendAction_to(c.action(), c.target().as_deref()) };
        }
        // select <list> | <text>
        "select" | "also" | "open" | "tick" | "context" | "expand" => {
            let (l, t) = two(cmd)?;
            let o = list(l).ok_or(format!("no list {l}"))?;
            let n = row_of(&o, t).ok_or(format!("no row {t} in {l}\n{}", texts()))?;
            match cmd {
                "tick" => {
                    let v = o
                        .viewAtColumn_row_makeIfNecessary(0, n, true)
                        .ok_or("no cell")?;
                    let mut ok = false;
                    walk(&v, &mut |v| {
                        if let Some(b) = v.downcast_ref::<NSButton>() {
                            ok = b.isEnabled();
                            // SAFETY: no sender is needed.
                            unsafe { b.performClick(None) };
                            return true;
                        }
                        false
                    });
                    if !ok {
                        return Err(format!("{t} cannot be ticked"));
                    }
                }
                // SAFETY: the item belongs to this outline.
                "expand" => unsafe { o.expandItem(o.itemAtRow(n).as_deref()) },
                _ => {
                    o.window().ok_or("no window")?.makeFirstResponder(Some(&*o));
                    o.selectRowIndexes_byExtendingSelection(
                        &NSIndexSet::indexSetWithIndex(n as usize),
                        cmd == "also",
                    );
                    if cmd == "open" {
                        key(&o, "\r", 36)?;
                    }
                }
            }
        }
        // entry <list> | <entry of the context menu for the selected row>
        "entry" => {
            let (l, e) = two("entry")?;
            let o = list(l).ok_or(format!("no list {l}"))?;
            let m = o.menu().ok_or("no menu")?;
            if let Some(d) = m.delegate() {
                d.menuNeedsUpdate(&m);
            }
            let i = m.indexOfItemWithTitle(&ns(e));
            if i < 0 {
                return Err(format!("no entry {e}"));
            }
            m.performActionForItemAtIndex(i);
        }
        "key" => {
            let w = windows().into_iter().next().ok_or("no window")?;
            let (s, code) = match rest {
                "space" => (" ", 49),
                "return" => ("\r", 36),
                "escape" => ("\u{1b}", 53),
                "right" => ("\u{f703}", 124),
                "down" => ("\u{f701}", 125),
                "up" => ("\u{f700}", 126),
                "left" => ("\u{f702}", 123),
                _ => return Err("unknown key".into()),
            };
            match w.firstResponder().and_then(|r| r.downcast::<NSView>().ok()) {
                Some(r) => key(&r, s, code)?,
                None => w.sendEvent(&*press(&w, s, code)?),
            }
        }
        // focused <control>: the keyboard is there
        "focused" => {
            let w = windows().into_iter().next().ok_or("no window")?;
            let now = w
                .firstResponder()
                .and_then(|r| r.downcast::<NSControl>().ok())
                .map(|c| ident(&c))
                .unwrap_or_default();
            if now != rest {
                return Err(format!("the keyboard is at \"{now}\""));
            }
        }
        // move <control> | up: the group itself, with Option held
        "move" => {
            let (n, way) = two("move")?;
            let c = control(n).ok_or(format!("no control {n}"))?;
            let t = c
                .downcast::<super::panel::Tap>()
                .map_err(|_| "cannot be moved")?;
            if !t.shift(if way == "up" { -1 } else { 1 }) {
                return Err("cannot be moved".into());
            }
        }
        // drag <group> | <n>: its handle is dragged to the n-th line, counted from 0
        "drag" => {
            let (n, to) = two("drag")?;
            let to: f64 = to.parse().map_err(|_| "needs a number")?;
            let c = control(&format!("group {n}")).ok_or(format!("no group {n}"))?;
            // SAFETY: the line of an entry is an ordinary view.
            let line = unsafe { c.superview() }.ok_or("no line")?;
            // SAFETY: and so is the list around it.
            let list = unsafe { line.superview() }.ok_or("no list")?;
            let grip = line.subviews().lastObject().ok_or("no handle")?;
            let w = c.window().ok_or("no window")?;
            let b = list.bounds().size;
            let y = (to + 0.5) * c.frame().size.height;
            let y = if list.isFlipped() { y } else { b.height - y };
            let at = list.convertPoint_toView(NSPoint::new(b.width - 10.0, y), None);
            for t in [NSEventType::LeftMouseDragged, NSEventType::LeftMouseUp] {
                let e = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                    t, at, NSEventModifierFlags::empty(), 0.0, w.windowNumber(), None, 0, 1, 1.0,
                )
                .ok_or("no event")?;
                if t == NSEventType::LeftMouseUp {
                    grip.mouseUp(&e);
                } else {
                    grip.mouseDragged(&e);
                }
            }
        }
        // awake <minutes>|stop|display|menu: Keep Awake without its menu, which would hold up this script
        "awake" => match rest {
            "stop" => a.toggle_awake(),
            "display" => a.toggle_awake_display(),
            "menu" => {
                for i in &super::panel::options().itemArray() {
                    println!("MENU {} {}", i.state(), i.title());
                }
            }
            m => a.keep_awake(m.parse().map_err(|_| "needs a number")?),
        },
        // popup <control> | <picture>: its menu opens, is pictured and closes again
        "popup" => {
            let (n, to) = two("popup")?;
            let c = control(n).ok_or(format!("no control {n}"))?;
            let (m, to) = (c.menu().ok_or("no menu")?, to.to_owned());
            // SAFETY: no sender is needed.
            later(0.0, move || unsafe { c.performClick(None) });
            later(0.8, move || {
                let dir = std::env::var("OWL_SHOTS").unwrap_or_default();
                match newest().and_then(from_server) {
                    Some(d) => drop(std::fs::write(format!("{dir}/{to}.png"), d)),
                    None => println!("DRIVE FAIL  no picture of the menu"),
                }
                m.cancelTracking();
            });
        }
        // newer <version>: as if it was found
        "newer" => super::update::pretend(rest),
        // tap <control>: a click below the control, on whatever is there
        "tap" => {
            let c = control(rest).ok_or(format!("no control {rest}"))?;
            let w = c.window().ok_or("no window")?;
            let b = c.convertPoint_toView(NSPoint::new(0.0, 0.0), None);
            let at = NSPoint::new(b.x - 60.0, b.y - 60.0);
            let hit = w
                .contentView()
                // SAFETY: the view around the content has the coordinates of the window.
                .and_then(|v| unsafe { v.superview() })
                .and_then(|v| v.hitTest(at))
                .ok_or("nothing there")?;
            for t in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
                let e = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                    t, at, NSEventModifierFlags::empty(), 0.0, w.windowNumber(), None, 0, 1, 1.0,
                )
                .ok_or("no event")?;
                if t == NSEventType::LeftMouseUp {
                    hit.mouseUp(&e);
                } else {
                    hit.mouseDown(&e);
                }
            }
        }
        // over|off <control>: the pointer comes and goes
        "over" | "off" => {
            let c = control(rest).ok_or(format!("no control {rest}"))?;
            let w = c.window().ok_or("no window")?;
            let e = press(&w, "", 0)?;
            // SAFETY: both take an event, which is not looked at.
            unsafe {
                if cmd == "over" {
                    let () = msg_send![&*c, mouseEntered: &*e];
                } else {
                    let () = msg_send![&*c, mouseExited: &*e];
                }
            }
        }
        // scroll <points>: every page that scrolls, this far from its top
        "scroll" => {
            let y: f64 = rest.parse().map_err(|_| "needs a number")?;
            for r in roots() {
                walk(&r, &mut |v| {
                    if let Some(s) = v.downcast_ref::<NSScrollView>()
                        && s.documentView().is_some_and(|d| d.isFlipped())
                    {
                        let c = s.contentView();
                        let top = c.contentInsets().top;
                        let to = NSRect::new(NSPoint::new(0.0, y - top), c.bounds().size);
                        // No further than a user can scroll.
                        c.scrollToPoint(c.constrainBoundsRect(to).origin);
                        s.reflectScrolledClipView(&c);
                    }
                    false
                });
            }
        }
        "focus" => {
            let mut hit = None;
            for r in roots() {
                walk(&r, &mut |v| {
                    if ident(v) == rest {
                        hit = Some(retain(v));
                        return true;
                    }
                    false
                });
            }
            let v = hit.ok_or(format!("no view {rest}"))?;
            v.window().ok_or("no window")?.makeFirstResponder(Some(&v));
        }
        "type" => {
            let (c, t) = two("type")?;
            let c = control(c).ok_or(format!("no control {c}"))?;
            c.setStringValue(&ns(t));
            // SAFETY: sends the control's own action.
            unsafe { c.sendAction_to(c.action(), c.target().as_deref()) };
        }
        // slide <slider> | <value>, as if it was dragged there
        "slide" => {
            let (c, to) = two("slide")?;
            let c = control(c).ok_or(format!("no control {c}"))?;
            c.setDoubleValue(to.parse().map_err(|_| "a number")?);
            // SAFETY: sends the control's own action.
            unsafe { c.sendAction_to(c.action(), c.target().as_deref()) };
        }
        // hang <seconds>: the main thread does nothing for so long
        // As work that ends when no window is open any more: asked from the main queue.
        "question" => on_main(|| fail("Owl was not updated", "The disk is full.")),
        "break" => {
            spawn(|| panic!("nothing in /tmp/none"), |()| {});
        }
        "hang" => std::thread::sleep(std::time::Duration::from_secs(
            rest.parse().map_err(|_| "a number")?,
        )),
        // Is a window of this class on screen?
        "window" => {
            let on = NSApplication::sharedApplication(mtm())
                .windows()
                .iter()
                .any(|w| w.isVisible() && w.class().name().to_string_lossy() == rest);
            if !on {
                let all: Vec<_> = NSApplication::sharedApplication(mtm())
                    .windows()
                    .iter()
                    .map(|w| format!("{} {}", w.class().name().to_string_lossy(), w.isVisible()))
                    .collect();
                return Err(format!("no window of class {rest}: {}", all.join(", ")));
            }
        }
        "drop" => a.open_apps(vec![PathBuf::from(
            rest.replace("$ROOT", &env().root.to_string_lossy()),
        )]),
        "scan" => a
            .main
            .borrow()
            .as_ref()
            .and_then(|m| m.disk())
            .ok_or("no disk page")?
            .scan(PathBuf::from(
                rest.replace("$ROOT", &env().root.to_string_lossy()),
            )),
        "settings" => {
            a.preferences();
            let p = a.prefs.borrow().clone().ok_or("no settings")?;
            p.tabs
                .setSelectedTabViewItemIndex(rest.parse().unwrap_or(0));
        }
        "look" => a.change(|s| s.appearance = rest.into()),
        "resize" => {
            let (w, h) = rest.split_once('x').ok_or("needs WxH")?;
            let m = a.main.borrow().clone().ok_or("no window")?;
            m.window().setContentSize(size(
                w.parse().unwrap_or(1120.0),
                h.parse().unwrap_or(720.0),
            ));
        }
        "panel" => {
            a.bar
                .borrow()
                .try_open(rest)
                .ok_or(format!("no menu bar item {rest}"))?;
        }
        // point <0 to 1>: the pointer is at this moment of the charts
        "point" => {
            let part = rest.parse().map_err(|_| "needs a number")?;
            if !super::menubar::try_point(part) {
                return Err("no chart there".into());
            }
        }
        "hide" => {
            // The question holds up whoever asks it, which must not be this script.
            let key = rest.to_owned();
            later(0.0, move || {
                if let Some(a) = app() {
                    a.hide_item(&key);
                }
            });
        }
        // trouble: the open panel as it is when memory runs short, until the next reading
        "trouble" => {
            if let Ok(mut d) = a.monitor.data.lock() {
                d.now.memory.pressure = crate::sys::host::Pressure::Critical;
                a.bar.borrow().tick(&d);
            }
        }
        // bar <name>: a picture of what stands in the menu bar
        "bar" => {
            for (k, i) in a.bar.borrow().buttons() {
                let b = i.button(mtm()).ok_or("no button")?;
                let img = b.image().ok_or("no picture")?;
                let dir = std::env::var("OWL_SHOTS").unwrap_or_default();
                if let Some(d) = img.TIFFRepresentation() {
                    std::fs::write(format!("{dir}/{rest}-{k}.tiff"), d.to_vec())
                        .map_err(|e| e.to_string())?;
                }
                eprintln!(
                    "BAR {k} {:?} in {:?}",
                    img.size().width,
                    b.frame().size.width
                );
            }
        }
        // figure <key>: a click on that figure of the first item
        "figure" => a.bar.borrow().try_figure(rest).ok_or("no item")?,
        // vanish: the items are there, but macOS does not show them
        "vanish" => {
            for (_, i) in a.bar.borrow().buttons() {
                i.setVisible(false);
            }
        }
        "seen" => println!("SEEN {}", a.bar.borrow().seen()),
        "unpanel" => a.bar.borrow().try_close(),
        "click" => {
            let i = a
                .bar
                .borrow()
                .buttons()
                .into_iter()
                .find(|b| b.0 == rest)
                .ok_or("no item")?
                .1;
            // The menu bar lives in another process and asks AppKit for a session; this makes the same request.
            // SAFETY: a method of NSStatusItem without arguments, used in debug builds only.
            unsafe { msg_send![&*i, _requestExpandedInterfaceSession] }
        }
        "session" => {
            let i = a
                .bar
                .borrow()
                .buttons()
                .into_iter()
                .next()
                .ok_or("no item")?
                .1;
            // SAFETY: a public getter of macOS 27.
            let s: Option<Retained<objc2::runtime::AnyObject>> =
                unsafe { msg_send![&*i, expandedInterfaceSession] };
            println!(
                "DRIVE FAIL? session active: {}, panel open: {}",
                s.is_some(),
                a.bar.borrow().open()
            );
        }
        "close" => {
            let m = a.main.borrow().clone().ok_or("no window")?;
            m.window().performClose(None);
        }
        "show" => {
            a.show();
        }
        // Above all other windows, so that readings go on and nothing covers it.
        "front" => {
            let w = a.show().window();
            w.setLevel(3);
            w.orderFrontRegardless();
            #[allow(deprecated)]
            NSApplication::sharedApplication(mtm()).activateIgnoringOtherApps(true);
        }
        // Fails while another app is in use, since a picture would then show an inactive window.
        "active" => {
            if !NSApplication::sharedApplication(mtm()).isActive() {
                return Err("another app is in use".into());
            }
        }
        "dump" => println!("{}", texts()),
        "shot" => shot(rest)?,
        "see" => {
            let t = texts();
            if !t.contains(rest) {
                return Err(format!("\"{rest}\" is not on screen:\n{t}"));
            }
        }
        "gone" => {
            if texts().contains(rest) {
                return Err(format!("\"{rest}\" is still on screen"));
            }
        }
        "exists" | "missing" => {
            let p = PathBuf::from(rest.replace("$ROOT", &env().root.to_string_lossy()));
            if crate::fsutil::exists(&p) != (cmd == "exists") {
                return Err(format!(
                    "{} should {}",
                    p.display(),
                    if cmd == "exists" { "exist" } else { "be gone" }
                ));
            }
        }
        "quit" => NSApplication::sharedApplication(mtm()).terminate(None),
        _ => return Err("unknown command".into()),
    }
    Ok(())
}

fn key(v: &NSView, s: &str, code: u16) -> Result<(), String> {
    let w = v.window().ok_or("no window")?;
    v.keyDown(&*press(&w, s, code)?);
    Ok(())
}

fn press(w: &NSWindow, s: &str, code: u16) -> Result<Retained<NSEvent>, String> {
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::new(0.0, 0.0), NSEventModifierFlags::empty(), 0.0, w.windowNumber(), None, &ns(s), &ns(s), false, code,
    )
    .ok_or("no event".into())
}

pub fn start() {
    let Some(f) = std::env::var_os("OWL_DRIVE") else {
        return;
    };
    let text = std::fs::read_to_string(&f).unwrap_or_default();
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect();
    let q = Rc::new(RefCell::new(lines.into_iter()));
    step(q, 0, 0);
}

/// Runs the next line. `see`, `gone`, `press` and lists are tried again for a while, since pages work in the background.
fn step(q: Rc<RefCell<std::vec::IntoIter<String>>>, tries: u32, bad: u32) {
    let Some(l) = q.borrow().as_slice().first().cloned() else {
        println!("DRIVE done, {bad} failed");
        return;
    };
    let next = move |secs: f64, tries: u32, bad: u32| {
        let q = q.clone();
        if tries == 0 {
            q.borrow_mut().next();
        }
        later(secs, move || step(q.clone(), tries, bad));
    };
    if let Some(s) = l.strip_prefix("wait ") {
        return next(s.parse().unwrap_or(1.0), 0, bad);
    }
    // AppKit reports mistakes as exceptions and would otherwise swallow them in a timer.
    let r = objc2::exception::catch(std::panic::AssertUnwindSafe(|| act(&l)));
    match r.unwrap_or_else(|e| Err(format!("exception: {e:?}"))) {
        Ok(()) => {
            println!("DRIVE ok    {l}");
            next(0.35, 0, bad);
        }
        Err(e) if tries < 16 && !e.starts_with("exception") => next(0.25, tries + 1, bad),
        Err(e) => {
            println!("DRIVE FAIL  {l}: {e}");
            next(0.2, 0, bad + 1);
        }
    }
}
