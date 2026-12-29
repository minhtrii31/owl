//! The interface in the user's language. English text is the key: the code says what it means in
//! English, data and history stay English, and the words change only when they are shown.
//!
//! `vi.txt` holds one pair per line. A key may hold gaps: `{}` anything, kept as it is (a name or
//! path), `{t}` text that is translated itself, `{n}` a number, `{s}` a size or reading, `{c}` a
//! count such as "3 items".
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    Vi,
}

thread_local! {
    static LANG: Cell<Lang> = const { Cell::new(Lang::En) };
    static KNOWN: RefCell<HashMap<String, String>> = RefCell::default();
}

/// Languages the user can pick, with the name each has in its own language.
pub const CHOICES: &[(&str, &str)] = &[
    ("system", "Same as macOS"),
    ("en", "English"),
    ("vi", "Tiếng Việt"),
];

/// Sets the language of this thread. Only the interface does; the command line stays English.
pub fn set(l: Lang) {
    LANG.set(l);
    KNOWN.with_borrow_mut(HashMap::clear);
}

pub fn lang() -> Lang {
    LANG.get()
}

pub fn is_vi() -> bool {
    lang() == Lang::Vi
}

/// The language for a setting, given what macOS prefers.
pub fn pick(setting: &str, preferred: &[String]) -> Lang {
    match setting {
        "en" => Lang::En,
        "vi" => Lang::Vi,
        _ => preferred
            .iter()
            .find_map(|l| {
                let l = l.to_lowercase();
                l.starts_with("vi")
                    .then_some(Lang::Vi)
                    .or(l.starts_with("en").then_some(Lang::En))
            })
            .unwrap_or(Lang::En),
    }
}

/// `text` in the language of the interface. Unknown text, such as a file name, comes back as it is.
pub fn tr(text: &str) -> String {
    if !is_vi() || text.is_empty() {
        return text.to_owned();
    }
    if let Some(t) = KNOWN.with_borrow(|k| k.get(text).cloned()) {
        return t;
    }
    let t = find(text).unwrap_or_else(|| {
        #[cfg(debug_assertions)]
        miss(text);
        text.to_owned()
    });
    KNOWN.with_borrow_mut(|k| {
        // Readings change all the time; what they looked like a while ago is of no use.
        if k.len() > 4000 {
            k.clear();
        }
        k.insert(text.to_owned(), t.clone());
    });
    t
}

/// Lists text without a translation, for the test runs.
#[cfg(debug_assertions)]
fn miss(text: &str) {
    use std::io::Write;
    if text.chars().any(char::is_alphabetic)
        && let Some(p) = std::env::var_os("OWL_MISSING")
        && let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
    {
        let _ = writeln!(f, "{}", text.replace('\n', "\\n"));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Gap {
    Any,
    Text,
    Number,
    Size,
    Count,
}

struct Pattern {
    /// Fixed parts; there is one gap between each two.
    fixed: Vec<String>,
    gaps: Vec<Gap>,
    out: &'static str,
}

struct Table {
    exact: HashMap<String, (&'static str, bool)>,
    /// The most specific first.
    patterns: Vec<Pattern>,
    nouns: HashMap<String, &'static str>,
}

fn cut(key: &str) -> (Vec<String>, Vec<Gap>) {
    let (mut fixed, mut gaps, mut rest) = (vec![], vec![], key);
    while let Some(i) = rest.find('{') {
        let end = rest[i..].find('}').map_or(rest.len() - 1, |e| i + e);
        gaps.push(match &rest[i + 1..end] {
            "t" => Gap::Text,
            "n" => Gap::Number,
            "s" => Gap::Size,
            "c" => Gap::Count,
            _ => Gap::Any,
        });
        fixed.push(rest[..i].to_owned());
        rest = &rest[end + 1..];
    }
    fixed.push(rest.to_owned());
    (fixed, gaps)
}

fn pairs() -> impl Iterator<Item = (String, &'static str)> {
    include_str!("vi.txt")
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('@'))
        .filter_map(|l| l.split_once(" → "))
        .map(|(a, b)| (a.replace("\\n", "\n"), b))
}

fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| {
        let (mut exact, mut patterns) = (HashMap::new(), Vec::new());
        for (key, out) in pairs() {
            if key.contains('{') {
                let (fixed, gaps) = cut(&key);
                patterns.push(Pattern { fixed, gaps, out });
            } else {
                exact.insert(lower(&key), (out, is_upper(&key)));
            }
        }
        // A label such as "Kept: " comes before what is said after it.
        patterns.sort_by_key(|p: &Pattern| {
            let length = p.fixed.iter().map(String::len).sum::<usize>();
            (!p.fixed[0].contains(": "), std::cmp::Reverse(length))
        });
        let nouns = include_str!("vi.txt")
            .lines()
            .filter_map(|l| l.strip_prefix('@')?.split_once(" → "))
            .map(|(a, b)| (a.to_owned(), b))
            .collect();
        Table {
            exact,
            patterns,
            nouns,
        }
    })
}

fn is_upper(s: &str) -> bool {
    s.chars().next().is_some_and(char::is_uppercase)
}

/// With a small first letter: the same reason starts a sentence here and continues one there.
fn lower(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_lowercase().chain(c).collect())
        .unwrap_or_default()
}

/// Text without gaps: one sentence, or several that are all known.
fn exact(s: &str) -> Option<String> {
    if let Some((out, up)) = table().exact.get(&lower(s)) {
        let out = out.replace("\\n", "\n");
        return Some(if is_upper(s) && !up {
            crate::fsutil::sentence(&out)
        } else {
            out
        });
    }
    s.match_indices(". ")
        .find_map(|(i, _)| Some(format!("{} {}", exact(&s[..=i])?, exact(&s[i + 2..])?)))
}

fn find(s: &str) -> Option<String> {
    if let Some(v) = exact(s) {
        return Some(v);
    }
    if let Some(v) = reading(s).or_else(|| count(s)) {
        return Some(v);
    }
    // Several facts in one line, then several lines.
    for sep in ["  ·  ", "\n\n", "\n"] {
        if s.contains(sep) {
            return Some(s.split(sep).map(tr).collect::<Vec<_>>().join(sep));
        }
    }
    for p in &table().patterns {
        if let Some(v) = fit(p, s) {
            return Some(v);
        }
    }
    // Several sentences, when every one of them is known.
    s.match_indices(". ")
        .find_map(|(i, _)| Some(format!("{} {}", find(&s[..=i])?, find(&s[i + 2..])?)))
        .or_else(|| s.strip_suffix('.').and_then(find).map(|t| t + "."))
}

/// The language of the interface for work on other threads, which show text of their own:
/// the administrator dialog and notifications.
static SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn share(l: Lang) {
    SHOWN.store(l == Lang::Vi, std::sync::atomic::Ordering::Relaxed);
}

/// `text` for the user, from any thread.
pub fn shown(text: &str) -> String {
    let before = lang();
    if SHOWN.load(std::sync::atomic::Ordering::Relaxed) {
        LANG.set(Lang::Vi);
    }
    let t = tr(text);
    LANG.set(before);
    t
}

/// `text` in English with a mark in place of every name, path and other text that Owl did not write
/// itself. None: Owl does not know it.
pub fn shape(s: &str) -> Option<String> {
    if exact(s).is_some() || reading(s).is_some() || count(s).is_some() {
        return Some(s.to_owned());
    }
    for sep in ["\n\n", "\n"] {
        if s.contains(sep) {
            let all: Vec<_> = s
                .split(sep)
                .map(|t| shape(t).unwrap_or_else(|| "…".into()))
                .collect();
            return Some(all.join(sep));
        }
    }
    let known = table().patterns.iter().find_map(|p| {
        let (got, _) = gaps(p, s)?;
        let mut out = p.fixed[0].clone();
        for ((g, v), next) in p.gaps.iter().zip(got).zip(&p.fixed[1..]) {
            out += &match g {
                Gap::Any => "…".to_owned(),
                Gap::Text => shape(v).unwrap_or_else(|| "…".into()),
                Gap::Number => number(v).map(|_| v.to_owned())?,
                Gap::Size => reading(v).map(|_| v.to_owned())?,
                Gap::Count => count(v).map(|_| v.to_owned())?,
            };
            out += next;
        }
        Some(out)
    });
    known
        .or_else(|| {
            s.match_indices(". ")
                .find_map(|(i, _)| Some(format!("{} {}", shape(&s[..=i])?, shape(&s[i + 2..])?)))
        })
        .or_else(|| s.strip_suffix('.').and_then(shape).map(|t| t + "."))
}

/// What stands in the gaps of a pattern, and whether the text begins with a capital that the
/// pattern does not have.
fn gaps<'a>(p: &Pattern, s: &'a str) -> Option<(Vec<&'a str>, bool)> {
    let first = &p.fixed[0];
    let (mut rest, up) = match s.strip_prefix(first.as_str()) {
        Some(r) => (r, false),
        None => {
            let n = first.len();
            (s.get(..n).is_some_and(|h| lower(h) == lower(first)) && n > 0)
                .then(|| (&s[n..], is_upper(s)))?
        }
    };
    let last = p.gaps.len() - 1;
    let mut got = Vec::with_capacity(p.gaps.len());
    for n in 0..p.gaps.len() {
        let next = &p.fixed[n + 1];
        let (value, after) = if n == last {
            (rest.strip_suffix(next.as_str())?, "")
        } else {
            let at = rest.find(next.as_str())?;
            (&rest[..at], &rest[at + next.len()..])
        };
        if value.is_empty() {
            return None;
        }
        got.push(value);
        rest = after;
    }
    Some((got, up))
}

fn fit(p: &Pattern, s: &str) -> Option<String> {
    let (values, up) = gaps(p, s)?;
    let mut got = Vec::with_capacity(values.len());
    for (g, value) in p.gaps.iter().zip(values) {
        got.push(match g {
            Gap::Any => value.to_owned(),
            Gap::Text => tr(value),
            Gap::Number => number(value)?,
            Gap::Size => reading(value)?,
            Gap::Count => count(value)?,
        });
    }
    let out = fill(p.out, &got);
    Some(if up {
        crate::fsutil::sentence(&out)
    } else {
        out
    })
}

/// Puts values into `{}` in turn, or into `{0}`, `{1}` by number.
fn fill(out: &str, got: &[String]) -> String {
    let (mut s, mut rest, mut turn) = (String::new(), out, 0);
    while let Some(i) = rest.find('{') {
        let end = rest[i..].find('}').map_or(rest.len() - 1, |e| i + e);
        let n = rest[i + 1..end].parse().unwrap_or_else(|_| {
            turn += 1;
            turn - 1
        });
        s += &rest[..i];
        s += got.get(n).map_or("", String::as_str);
        rest = &rest[end + 1..];
    }
    (s + rest).replace("\\n", "\n")
}

fn number(s: &str) -> Option<String> {
    let ok = s.starts_with(|c: char| c.is_ascii_digit() || "-+↓↑".contains(c))
        && s.chars()
            .all(|c| c.is_ascii_digit() || ".,-+↓↑ ".contains(c))
        // Two points in one word make a version or an address, not a number.
        && s.split(' ').all(|w| w.matches('.').count() < 2);
    ok.then(|| {
        s.chars()
            .map(|c| match c {
                '.' => ',',
                ',' => '.',
                c => c,
            })
            .collect()
    })
}

/// "2.3 GB", "41%", "12.5 W", "300 KB/s".
fn reading(s: &str) -> Option<String> {
    const UNITS: &[&str] = &[
        " bytes", " KB", " MB", " GB", " TB", "%", " mWh", " mW", " Wh", " W", " mJ", " J", " °C",
        " rpm", "°",
    ];
    if let Some(n) = number(s) {
        return Some(n);
    }
    let (body, per) = s.strip_suffix("/s").map_or((s, ""), |b| (b, "/s"));
    let u = UNITS.iter().find(|u| body.ends_with(**u))?;
    let n = number(&body[..body.len() - u.len()])?;
    let u = match *u {
        " bytes" => " byte",
        u => u,
    };
    Some(format!("{n}{u}{per}"))
}

/// "3 items" and "1 item" as "3 mục" and "1 mục": Vietnamese has no plural.
fn count(s: &str) -> Option<String> {
    let (n, noun) = s.split_once(' ')?;
    let n = number(n)?;
    let nouns = &table().nouns;
    let noun = noun.to_lowercase();
    let hit = nouns.get(&noun).or_else(|| {
        let one = [
            noun.strip_suffix("ies").map(|s| format!("{s}y")),
            noun.strip_suffix("es").map(str::to_owned),
            noun.strip_suffix('s').map(str::to_owned),
        ];
        one.into_iter().flatten().find_map(|o| nouns.get(&o))
    })?;
    Some(format!("{n} {hit}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vi(s: &str) -> String {
        set(Lang::Vi);
        let t = tr(s);
        set(Lang::En);
        t
    }

    #[test]
    fn every_pair_is_sound() {
        let mut seen = std::collections::HashSet::new();
        for l in include_str!("vi.txt").lines() {
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let (a, b) = l
                .split_once(" → ")
                .unwrap_or_else(|| panic!("no arrow: {l}"));
            assert!(!b.trim().is_empty() && b.trim() == b, "{l}");
            assert!(seen.insert(lower(a)) || a == "Look again", "twice: {a}");
            let gaps = |s: &str| s.matches('{').count();
            assert_eq!(gaps(a), gaps(b), "{l}");
        }
    }

    #[test]
    fn counts_sizes_and_names() {
        assert_eq!(vi("1 item"), "1 mục");
        assert_eq!(vi("12 Items"), "12 mục");
        assert_eq!(vi("2.3 GB"), "2,3 GB");
        assert_eq!(vi("3 items, 2.3 GB"), "3 mục, 2,3 GB");
        assert_eq!(
            vi("Photos Library.photoslibrary"),
            "Photos Library.photoslibrary"
        );
        assert_eq!(vi("1.2.3"), "1.2.3");
        assert_eq!(vi("192.168.2.22"), "192.168.2.22");
        assert_eq!(vi("8.17  7.27  6.14"), "8,17  7,27  6,14");
    }

    /// The string literals of a source file, without its tests, comments and raw strings.
    fn literals(src: &str) -> Vec<String> {
        let src = src.split("#[cfg(test)]\nmod ").next().unwrap_or(src);
        let c: Vec<char> = src.chars().collect();
        let (mut out, mut i) = (Vec::new(), 0);
        while i < c.len() {
            match c[i] {
                '/' if c.get(i + 1) == Some(&'/') => {
                    while i < c.len() && c[i] != '\n' {
                        i += 1;
                    }
                }
                '\'' if c.get(i + 2) == Some(&'\'') => i += 3,
                '\'' if c.get(i + 1) == Some(&'\\') => {
                    i += 3;
                    while c.get(i).is_some_and(|c| *c != '\'') {
                        i += 1;
                    }
                    i += 1;
                }
                '"' => {
                    let mut s = String::new();
                    i += 1;
                    while i < c.len() && c[i] != '"' {
                        if c[i] == '\\' {
                            i += 1;
                            match c[i] {
                                'n' => s.push('\n'),
                                '\n' => {
                                    while c[i + 1].is_whitespace() {
                                        i += 1;
                                    }
                                }
                                o => s.push(o),
                            }
                        } else {
                            s.push(c[i]);
                        }
                        i += 1;
                    }
                    i += 1;
                    out.push(s);
                }
                _ => i += 1,
            }
        }
        out
    }

    /// The fixed parts of a text with gaps, for comparing a format string with a pattern.
    fn frame(s: &str) -> String {
        cut(s)
            .0
            .join("{}")
            .trim()
            .trim_end_matches('.')
            .to_lowercase()
    }

    #[test]
    fn everything_the_window_says_has_a_translation() {
        // Sentences are capitalised and hold a space or are one plain word; ids, paths and
        // class names do not look like that.
        let prose = |s: &str| {
            let t = s.trim();
            t.starts_with(|c: char| c.is_ascii_uppercase())
                && t.chars().filter(|c| c.is_ascii_lowercase()).count() > 1
                && !t.contains('/')
                && (t.contains(' ')
                    || t.chars()
                        .skip(1)
                        .all(|c| c.is_ascii_lowercase() || c == '…'))
        };
        let known: std::collections::HashSet<String> = pairs().map(|(a, _)| frame(&a)).collect();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui");
        let mut gone = Vec::new();
        set(Lang::Vi);
        for f in std::fs::read_dir(dir).unwrap().flatten() {
            if f.file_name() == "drive.rs" {
                continue;
            }
            for l in literals(&std::fs::read_to_string(f.path()).unwrap()) {
                for part in l.split("\n\n").filter(|p| prose(p)) {
                    if find(part).is_none() && !known.contains(&frame(part)) {
                        gone.push(format!("{}: {part}", f.file_name().display()));
                    }
                }
            }
        }
        set(Lang::En);
        assert!(gone.is_empty(), "no translation for:\n{}", gone.join("\n"));
    }

    #[test]
    fn every_reason_an_uninstall_gives_has_a_translation() {
        let known: std::collections::HashSet<String> = pairs().map(|(a, _)| frame(&a)).collect();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        // Paths, and parts of a sentence that are never shown alone.
        let part = |l: &str| {
            l.starts_with("Library/")
                || l.starts_with("{}: {")
                // Has a line for each of its forms.
                || l.contains("{first}{more}")
                || l.contains("{missing}")
                || l.contains("safe storage")
                // For a program, or a part of a shell profile.
                || l.starts_with("SELECT ")
                || l.starts_with("Data/")
                || l.starts_with("export PATH")
                || l.starts_with('[')
                // Put together before they are shown.
                || l.starts_with("type of file or link")
                || l.starts_with("types of files or links")
                || l == "port {p}"
                || l.trim() != l
                || [
                    "Application Support",
                    "System Integrity",
                    "is running",
                    "keeps files",
                    "could not inspect",
                    "you stopped",
                    "Leave it",
                    "Keychain Access",
                    "System Settings > Notifications",
                    "Login Items & Extensions",
                    "System Settings > Privacy & Security",
                ]
                .contains(&l)
        };
        let mut gone = Vec::new();
        set(Lang::Vi);
        for f in ["uninstall.rs", "find.rs", "trace.rs", "regs.rs"] {
            let text = std::fs::read_to_string(dir.join(f)).unwrap();
            let text = text.split("#[cfg(test)]").next().unwrap();
            for l in literals(text) {
                if l.contains(' ') && !part(&l) && find(&l).is_none() && !known.contains(&frame(&l))
                {
                    gone.push(format!("{f}: {l}"));
                }
            }
        }
        set(Lang::En);
        assert!(gone.is_empty(), "no translation for:\n{}", gone.join("\n"));
    }

    #[test]
    fn a_reason_is_translated_after_a_label_too() {
        set(Lang::Vi);
        let reasons = [
            "Bar uses it too",
            "Bar may use it too",
            "Bar keeps files there too",
            "Bar has the same name",
            "Bar uses the same identifier",
            "Bar is running",
            "Bar is still installed",
            "it runs a program inside Bar",
            "Owl could not inspect everything inside",
        ];
        let labels = [
            ("Kept: ", "Giữ lại: "),
            ("Stays: ", "Giữ lại: "),
            ("Could not be removed: ", "Không xóa được: "),
        ];
        for r in reasons {
            let alone = find(r).unwrap_or_else(|| panic!("no translation for: {r}"));
            for (en, vi) in labels {
                let both = find(&format!("{en}{r}")).unwrap().to_lowercase();
                assert_eq!(both, format!("{vi}{alone}").to_lowercase());
            }
        }
        set(Lang::En);
    }

    #[test]
    fn what_is_said_about_the_use_of_apps_has_a_translation() {
        set(Lang::Vi);
        for (en, vi) in crate::usage::analysis::sentences() {
            let t = find(&en).unwrap_or_else(|| panic!("no translation for: {en}"));
            assert!(
                !t.contains(" of ") && !t.contains(" while ") && !t.contains("khi Ở"),
                "{t}"
            );
            if let Some(vi) = vi {
                assert_eq!(t, vi);
            }
        }
        set(Lang::En);
    }

    #[test]
    fn the_tables_of_the_engine_have_translations() {
        use crate::{clean, maintenance, places, settings, startup};
        let mut all: Vec<&str> = Vec::new();
        for t in maintenance::TASKS {
            all.extend([t.title, t.when, t.effect, t.button]);
        }
        for p in places::HOME.iter().chain(places::SYSTEM) {
            all.push(p.what);
        }
        for a in settings::ALERTS {
            all.push(a.1);
        }
        for m in settings::MENU_ITEMS {
            all.push(m.1);
        }
        for d in clean::DEV_CACHES {
            all.push(d.2);
        }
        let _ = startup::Kind::title;
        set(Lang::Vi);
        let gone: Vec<&str> = all.into_iter().filter(|s| find(s).is_none()).collect();
        // The window adds a sentence, and a general pattern must not take the first one apart.
        let root = " Needs an administrator.";
        for t in maintenance::TASKS {
            let (a, b) = (tr(t.effect), tr(root.trim()));
            assert_eq!(tr(&format!("{}{root}", t.effect)), format!("{a} {b}"));
        }
        set(Lang::En);
        assert!(gone.is_empty(), "no translation for:\n{}", gone.join("\n"));
    }

    #[test]
    fn whole_sentences_keep_names_and_order() {
        assert_eq!(
            vi(
                "3 items, 2.3 GB. Files go to the Trash, those that need an administrator to a protected folder. You can undo this in History.\n\nSafari will be asked to quit. Save your work there first."
            ),
            "3 mục, 2,3 GB. Tệp được chuyển vào Thùng rác, riêng tệp cần quyền quản trị viên được chuyển vào một thư mục được bảo vệ. Bạn có thể hoàn tác trong Lịch sử.\n\nOwl sẽ yêu cầu Safari thoát. Hãy lưu công việc của bạn trước."
        );
        assert_eq!(vi("Remove 19 Items, 15.5 MB"), "Xóa 19 mục, 15,5 MB");
        assert_eq!(vi("Stays: it belongs to macOS"), "Giữ lại: thuộc về macOS");
        assert_eq!(vi("It belongs to macOS"), "Thuộc về macOS");
        assert_eq!(vi("2 hours 5 minutes"), "2 giờ 5 phút");
        assert_eq!(
            vi(
                "You have Owl 1.0.6. The new version is 3.4 MB and comes from raw.githubusercontent.com. Owl checks its signature, replaces this copy and opens again."
            ),
            "Bạn đang dùng Owl 1.0.6. Phiên bản mới có dung lượng 3,4 MB, tải từ raw.githubusercontent.com. Owl kiểm tra chữ ký, thay bản này rồi tự mở lại."
        );
        assert!(
            vi("Once a week, Owl would ask raw.githubusercontent.com for its latest version. Nothing about you or your Mac is sent. You can choose another time, or let Owl install new versions by itself, in Settings > Owl.")
                .starts_with("Mỗi tuần một lần, Owl sẽ hỏi raw.githubusercontent.com về")
        );
        assert_eq!(vi("Update to Owl 1.1.0"), "Cập nhật lên Owl 1.1.0");
        assert_eq!(
            vi("Owl was updated to 1.1.0"),
            "Owl đã được cập nhật lên 1.1.0"
        );
        assert_eq!(vi("Uninstall Pixel Forge?"), "Gỡ cài đặt Pixel Forge?");
    }

    #[test]
    fn follows_the_order_of_languages_on_the_mac() {
        let l = |v: &[&str]| {
            pick(
                "system",
                &v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
            )
        };
        assert_eq!(l(&["vi-VN", "en-US"]), Lang::Vi);
        assert_eq!(l(&["en-VN", "vi-VN"]), Lang::En);
        assert_eq!(l(&["fr-FR", "vi-VN"]), Lang::Vi);
        assert_eq!(l(&["fr-FR"]), Lang::En);
        assert_eq!(pick("en", &["vi".into()]), Lang::En);
    }
}
