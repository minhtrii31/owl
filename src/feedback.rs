//! A report about a problem: a form on GitHub, filled in with what Owl knows. The user reads all of
//! it first and sends it on their own.
use crate::env::Env;
use crate::reports::{self, Kind};
use crate::sys::host;
use crate::{fsutil, log};
use std::fmt::Write;

/// The names of the fields are those of `.github/ISSUE_TEMPLATE/bug_report.yml`.
const FORM: &str = "https://github.com/minhtrii31/owl/issues/new?template=bug_report.yml";
pub const IDEA: &str = "https://github.com/minhtrii31/owl/issues/new?template=feature_request.yml";
/// GitHub refuses addresses that are much longer.
const LONGEST: usize = 6000;
const LINES: usize = 40;
/// Crashes older than this say little about the version in use.
const DAYS: i64 = 14;

pub struct Problem {
    pub owl: String,
    pub mac: String,
    pub macos: String,
    /// The newest line is the last one.
    pub log: Vec<String>,
}

impl Problem {
    pub fn now(env: &Env) -> Self {
        let h = |k| host::text(k).unwrap_or_default();
        let mut log: Vec<String> = reports::recent(env, DAYS)
            .0
            .iter()
            .filter(|e| matches!(e.kind, Kind::Crash | Kind::Hang))
            .filter(|e| e.name.eq_ignore_ascii_case("owl"))
            .take(5)
            .map(|e| {
                let what = match e.kind {
                    Kind::Crash => "crashed",
                    _ => "did not respond",
                };
                format!("{}  {what}, says macOS", fsutil::date(e.at))
            })
            .collect();
        log.extend(log::last(&env.data, LINES));
        // Both begin with the date.
        log.sort_by(|a, b| a.get(..16).cmp(&b.get(..16)));
        Self {
            owl: env!("CARGO_PKG_VERSION").into(),
            mac: format!("{}, {}", h("hw.model"), h("machdep.cpu.brand_string")),
            macos: format!("{} ({})", h("kern.osproductversion"), h("kern.osversion")),
            log,
        }
    }

    pub fn text(&self) -> String {
        format!(
            "Owl {}\n{}, macOS {}\n\n{}\n",
            self.owl,
            self.mac,
            self.macos,
            self.log.join("\n")
        )
    }

    /// The form with everything filled in. The oldest lines go first if it gets too long.
    pub fn address(&self) -> String {
        let mut url = format!(
            "{FORM}&owl={}&macos={}&log=",
            encoded(&self.owl),
            encoded(&format!("{}, macOS {}", self.mac, self.macos))
        );
        let mut room = LONGEST.saturating_sub(url.len());
        let mut lines = Vec::new();
        for l in self.log.iter().rev() {
            let l = encoded(&format!("{l}\n"));
            let Some(left) = room.checked_sub(l.len()) else {
                break;
            };
            room = left;
            lines.push(l);
        }
        lines.iter().rev().for_each(|l| url += l);
        url
    }
}

fn encoded(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b.into());
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_has_the_fields_of_the_form_and_is_not_too_long() {
        let mut p = Problem {
            owl: "1.2.3".into(),
            mac: "Mac1,1".into(),
            macos: "27.0".into(),
            log: vec!["a & b=…".into(), "last".into()],
        };
        assert!(p.address().ends_with(
            "&owl=1.2.3&macos=Mac1%2C1%2C%20macOS%2027.0&log=a%20%26%20b%3D%E2%80%A6%0Alast%0A"
        ));
        assert_eq!(p.text(), "Owl 1.2.3\nMac1,1, macOS 27.0\n\na & b=…\nlast\n");
        p.log = (0..LINES)
            .map(|n| format!("{n} {}", "…".repeat(60)))
            .collect();
        let a = p.address();
        assert!(a.len() <= LONGEST && a.contains("%0A39%20") && !a.contains("log=0%20"));

        let form = include_str!("../.github/ISSUE_TEMPLATE/bug_report.yml");
        for id in ["owl", "macos", "log"] {
            assert!(form.contains(&format!("    id: {id}\n")), "{id}");
        }
        assert!(IDEA.ends_with("feature_request.yml"));
    }
}
