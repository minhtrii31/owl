//! What went wrong lately, for a report about a problem. It holds what Owl said in its own words;
//! names and paths are left out before a line is written.
use crate::settings::storage;
use crate::{fsutil, i18n};
use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const FILE: &CStr = c"owl.log";
/// When it is longer, the older half goes.
const MOST: usize = 64 * 1024;
const LONGEST: usize = 300;

static PLACE: OnceLock<PathBuf> = OnceLock::new();
static ONE: Mutex<()> = Mutex::new(());

/// From now on lines are kept in `data`. Without it nothing is written.
pub fn start(data: &Path) {
    if PLACE.set(data.to_owned()).is_err() {
        return;
    }
    note(&format!("Owl {} started", env!("CARGO_PKG_VERSION")));
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        let at = p.location().map_or_else(String::new, |l| {
            // Only the part that is the same on every Mac.
            let f = l.file().rsplit("/src/").next().unwrap_or_default();
            format!(" at {f}:{}", l.line())
        });
        let why = p.payload_as_str().unwrap_or_default();
        note(&format!("stopped{at}: {}", bare(why)));
        before(p);
    }));
}

/// Writes a line. It must not hold a name or a path.
pub fn note(line: &str) {
    if let Some(d) = PLACE.get() {
        // A report without this line is better than another error.
        let _ = write(d, line);
    }
}

/// Something Owl said to the user.
pub fn said(title: &str, text: &str) {
    note(format!("{}: {}", own(title), own(text)).trim_end_matches(": "));
}

/// How a removal ended.
pub fn ended(r: &crate::ops::Report) {
    note(&format!(
        "removal: {} done, {} failed, {} kept",
        r.done,
        r.failed.len(),
        r.kept.len()
    ));
    for f in r.failed.iter().take(5) {
        note(&format!("failed: {}", own(&f.why)));
    }
}

/// The last lines, the newest at the end.
pub fn last(data: &Path, count: usize) -> Vec<String> {
    let b = storage::directory(data, false)
        .and_then(|d| storage::read_in(&d, FILE))
        .unwrap_or_default();
    let t = String::from_utf8_lossy(&b);
    let l: Vec<&str> = t.lines().collect();
    l[l.len().saturating_sub(count)..]
        .iter()
        .map(|l| (*l).to_owned())
        .collect()
}

fn write(data: &Path, line: &str) -> std::io::Result<()> {
    let line: String = line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(LONGEST)
        .collect();
    let line = format!("{}  {line}\n", fsutil::date(fsutil::now()));
    let _one = ONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let d = storage::directory(data, true)?;
    if storage::size_in(&d, FILE) as usize > MOST {
        let old = storage::read_in(&d, FILE)?;
        let half = &old[old.len() / 2..];
        // From the start of a line.
        let from = half.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
        storage::replace_in(&d, FILE, &half[from..])?;
    }
    storage::append_in(&d, FILE, line.as_bytes())
}

/// Text in Owl's words, with a mark for everything that is not. What macOS says is not known, but
/// the number of its error is.
fn own(text: &str) -> String {
    i18n::shape(text).unwrap_or_else(|| {
        let number = text
            .split_once("(os error ")
            .and_then(|(_, t)| t.split_once(')'))
            .filter(|(n, _)| n.bytes().all(|b| b.is_ascii_digit()));
        match number {
            Some((n, _)) => format!("… (os error {n})"),
            None if text.is_empty() => String::new(),
            None => "…".to_owned(),
        }
    })
}

/// What a program says when it stops, up to the first thing that could be a path or a text.
fn bare(why: &str) -> String {
    let end = why.find(['/', '"', '\'', '`', '~', '\n']);
    end.map_or_else(|| why.to_owned(), |i| format!("{}…", &why[..i]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_paths_are_left_out() {
        for (text, want) in [
            ("Owl was not updated", "Owl was not updated"),
            ("Pixel Forge did not quit", "… did not quit"),
            (
                "/Users/sam/Secret: No such file (os error 2)",
                "… (os error 2)",
            ),
            ("Something about Pixel Forge", "…"),
            ("", ""),
        ] {
            assert_eq!(own(text), want);
        }
        assert_eq!(bare("called `Result::unwrap()` on /Users/sam"), "called …");
        assert_eq!(bare("index out of bounds"), "index out of bounds");
    }

    #[test]
    fn it_stays_small_and_keeps_the_newest() {
        let f = crate::tests::fx::Fx::new();
        let d = f.env.data.clone();
        for n in 0..1500 {
            write(&d, &format!("line {n}\n{}", "x".repeat(60))).unwrap();
        }
        let size = std::fs::metadata(d.join("owl.log")).unwrap().len() as usize;
        assert!(size <= MOST + 2 * LONGEST, "{size}");
        let l = last(&d, 40);
        assert_eq!(l.len(), 40);
        assert!(l[39].contains("line 1499 x") && l[0].contains("line 1460 x"));
        assert!(last(&d.join("none"), 40).is_empty());
    }
}
