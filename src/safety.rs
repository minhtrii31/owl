//! The safety gate. EVERY removal passes `Guard::check`, in the app and again
//! as root in the helper. Only known places are allowed; everything else is refused.
use crate::env::Env;
use crate::fsutil::{is_real_dir, name};
use crate::places::{self, Place};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Scope {
    /// Caches, logs and other files that are recreated.
    Clean,
    /// An app and what belongs to it.
    Uninstall,
    /// Build output of a project.
    Purge,
    /// Something the user picked by hand in Disk.
    Manual,
    /// Emptying the Trash.
    Trash,
    /// Owl's own files, while it removes itself.
    Own,
}

/// Never touched, not even their contents. Relative to home, lower case.
const PROTECTED_TREES: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".docker",
    ".azure",
    ".password-store",
    ".claude",
    ".terraform.d",
    ".config/gh",
    ".config/gcloud",
    ".config/op",
    ".config/git",
    ".config/1password",
    ".config/sops",
    ".config/age",
    ".config/rclone",
    ".config/hub",
    ".local/share/keyrings",
    ".local/share/gnupg",
    "library/keychains",
    "library/mail",
    "library/messages",
    "library/mobile documents",
    "library/cloudstorage",
    "library/accounts",
    "library/calendars",
    "library/reminders",
    "library/safari",
    "library/identityservices",
    "library/biome",
    "library/photos",
    "library/contacts",
    "library/passes",
    "library/homekit",
    "library/personalizationportrait",
    "library/suggestions",
    "library/intelligenceplatform",
    "library/metadata",
    "library/sharing",
    "library/shortcuts",
    "library/finance",
    "library/weather",
    "library/application support/addressbook",
    "library/application support/mobilesync",
    "library/application support/com.apple.tcc",
    "library/application support/clouddocs",
    "library/application support/icloud",
    "library/application support/fileprovider",
    "library/application support/callhistorydb",
    "library/application support/knowledge",
    "dropbox",
    "onedrive",
    "google drive",
    "box",
    "box sync",
    "creative cloud files",
    "icloud drive (archive)",
    "nextcloud",
    "proton drive",
    "synologydrive",
    "mega",
    "sync",
    "pcloud drive",
];

/// Files directly in home that hold settings, credentials or history the user made.
const PROTECTED_DOTFILES: &[&str] = &[
    ".trash",
    ".config",
    ".local",
    ".cache",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".zlogout",
    ".profile",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".zsh_history",
    ".bash_history",
    ".zsh_sessions",
    ".bash_sessions",
    ".gitconfig",
    ".git-credentials",
    ".gitignore",
    ".gitignore_global",
    ".netrc",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pypirc",
    ".vault-token",
    ".vimrc",
    ".vim",
    ".emacs.d",
    ".tmux.conf",
    ".inputrc",
    ".cfusertextencoding",
    ".ds_store",
    ".localized",
    ".lesshst",
    ".viminfo",
    ".python_history",
    ".node_repl_history",
    ".hushlogin",
    ".selected_editor",
    ".zsh",
    ".zfunc",
    ".git",
    ".dotfiles",
    ".env",
    ".wget-hsts",
    ".mailcap",
];

/// Password managers. Their vault data stays even when the app goes.
const PASSWORD_MANAGERS: &[&str] = &[
    "1password",
    "agilebits",
    "bitwarden",
    "keepassxc",
    "keepassx",
    "macpass",
    "keepassium",
    "lastpass",
    "dashlane",
    "enpass",
    "nordpass",
    "proton pass",
    "protonpass",
    "proton.pass",
    "strongbox",
    "phoebecode",
    "keeper password",
    "keepersecurity",
    "roboform",
    "authy",
    "2fas",
    "yubico",
    "secretive",
];

/// Chromium and Electron cache folders. IndexedDB, Local Storage and Service
/// Worker are not here because they can hold data that was never synced.
pub const CHROMIUM_CACHES: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "ShaderCache",
    "GrShaderCache",
    "GraphiteDawnCache",
    "component_crx_cache",
    "extensions_crx_cache",
    "Crashpad",
    "CachedData",
    "CachedExtensionVSIXs",
    "CachedProfilesData",
];

/// Newer versions of Chromium end some of these names with ".noindex".
pub fn chromium_cache(name: &str) -> bool {
    CHROMIUM_CACHES.contains(&name.strip_suffix(".noindex").unwrap_or(name))
}

/// Apple apps people install themselves. Everything else from Apple is off limits.
const REMOVABLE_APPLE: &[&str] = &[
    "com.apple.dt.xcode",
    "com.apple.iwork.pages",
    "com.apple.iwork.numbers",
    "com.apple.iwork.keynote",
    "com.apple.pages",
    "com.apple.numbers",
    "com.apple.keynote",
    "com.apple.garageband10",
    "com.apple.garageband",
    "com.apple.imovieapp",
    "com.apple.finalcut",
    "com.apple.logic10",
    "com.apple.motionapp",
    "com.apple.compressor",
    "com.apple.mainstage3",
    "com.apple.testflight",
    "com.apple.configurator.ui",
    "com.apple.sfsymbols",
    "com.apple.sf-symbols",
    "com.apple.developer",
    "com.apple.transporterapp",
    "com.apple.playgrounds",
    "com.apple.applesimulatorutilities",
];

/// Folders of macOS that carry no com.apple prefix.
const APPLE_NAMES: &[&str] = &[
    "amsdatamigratortool",
    "animoji",
    "cloudkit",
    "familycircle",
    "gamekit",
    "geoservices",
    "passkit",
    "siritts",
    "diagnosticreports",
    "applemediaservices",
    "icloud",
    "dock",
    "knowledge",
    "callhistorydb",
    "callhistorytransactions",
    "crashreporter",
    "fileprovider",
    "networkserviceproxy",
    "syncservices",
    "byhost",
    "locationaccessstored",
    "homeenergyd",
    "differentialprivacy",
    "stickers",
    "facetime",
    "diskimages",
    "icdd",
    "sesstorage",
    "intelligenceflow",
    "categories",
    "familycircled",
    "ssu",
    "sharedfilelistd",
    "loginwindow",
    "pbs",
    "contextstoreagent",
    "minilauncher",
    "diagnostics_agent",
    "localizationswitcherd",
    "tokenbucketratelimiter",
    "mobilemeaccounts",
    "apple",
    "systemgroup",
    "tcc",
    "addressbook",
    "clouddocs",
    "mobilesync",
    "videosubscriptionsd",
    "controlcenter",
    "spotlight",
    "talagent",
    "privatecloudcomputed",
    "networkextension",
    "apple80211",
    "opendirectory",
    "systemconfiguration",
    "audiocodecs",
    "proapps",
    "siritoday",
    "org.cups.printers",
    "replayd",
    "baseband",
    "mediaanalysisd",
    "coresimulator",
    "askpermission",
    "sirikit",
    "gamed",
];

pub fn is_apple(n: &str) -> bool {
    let l = n.to_lowercase();
    let l = l.strip_prefix("group.").unwrap_or(&l);
    if REMOVABLE_APPLE.iter().any(|r| {
        l.strip_prefix(r)
            .is_some_and(|x| x.is_empty() || x.starts_with('.'))
    }) {
        return false;
    }
    l == "com.apple"
        || l.starts_with("com.apple.")
        || l.contains(".com.apple.")
        || l.contains("group.com.apple")
        || l.starts_with("systemgroup.")
        || l.starts_with("is.workflow.")
        || APPLE_NAMES.contains(&l.strip_suffix(".plist").unwrap_or(l))
}

pub fn is_password_manager(n: &str) -> bool {
    let l = n.to_lowercase();
    PASSWORD_MANAGERS.iter().any(|p| l.contains(p))
}

#[derive(Clone, Debug)]
pub struct Guard {
    home: PathBuf,
    root: PathBuf,
    live: bool,
    uid: u32,
    user_var: Option<PathBuf>,
    own: Vec<PathBuf>,
    exclusions: Arc<Vec<PathBuf>>,
    /// The only paths `Scope::Own` accepts. Empty except during self-removal.
    traces: Vec<PathBuf>,
}

type No = Result<(), String>;

fn no(s: &str) -> No {
    Err(s.into())
}

impl Guard {
    pub fn new(e: &Env) -> Self {
        Self {
            home: e.home.clone(),
            root: e.root.clone(),
            live: e.live,
            uid: e.uid,
            // confstr describes this process, never an account the helper represents.
            // SAFETY: geteuid never fails.
            user_var: if !e.live || unsafe { libc::geteuid() } == e.uid {
                e.var_folder().filter(|d| {
                    !e.live || fs::symlink_metadata(d).is_ok_and(|m| m.is_dir() && m.uid() == e.uid)
                })
            } else {
                None
            },
            own: e.own.clone(),
            exclusions: e.exclusions.clone(),
            traces: Vec::new(),
        }
    }

    /// For Owl's own removal: accepts exactly the paths Owl uses and nothing else.
    pub fn own(e: &Env) -> Self {
        Self {
            traces: crate::selfremove::traces(e),
            ..Self::new(e)
        }
    }

    /// May `p` be removed for this purpose? The error says why not, for the user.
    pub fn check(&self, p: &Path, scope: Scope) -> No {
        self.shape(p)?;
        let parent = p.parent().ok_or("the disk itself cannot be removed")?;
        let meta = fs::symlink_metadata(p).map_err(|e| {
            if crate::fsutil::is_denied(&e) {
                "macOS does not let Owl read it".to_owned()
            } else {
                "it no longer exists".into()
            }
        })?;
        // If a parent is a link, the path lies about where the file really is.
        // Opening the parent also proves its spelling, so "/users/ME/.SSH" cannot dodge a rule.
        let spot = crate::fdops::Spot::exact(p).map_err(|e| e.to_string())?;
        if self.live {
            // On APFS the writable startup volume under /Users may differ from /.
            // A mounted subtree must not inherit the permission of its mount point.
            let base = if p.starts_with(&self.home) {
                &self.home
            } else {
                Path::new("/Users")
            };
            if !fs::metadata(base).is_ok_and(|m| m.dev() == meta.dev()) {
                return no("Owl cannot verify ownership on this disk");
            }
            use std::os::fd::AsRawFd;
            // SAFETY: fstatfs writes a statfs to a valid buffer for the open parent.
            let flags = unsafe {
                let mut info: libc::statfs = std::mem::zeroed();
                if libc::fstatfs(spot.dir.as_raw_fd(), &mut info) != 0 {
                    return no("its disk is not known");
                }
                info.f_flags as i32
            };
            if flags & libc::MNT_LOCAL == 0
                || flags & (libc::MNT_IGNORE_OWNERSHIP | libc::MNT_RDONLY) != 0
            {
                return no("Owl cannot verify ownership on this disk");
            }
        }
        if fs::metadata(parent).map_err(|e| e.to_string())?.dev() != meta.dev() {
            return no("a disk is mounted there");
        }
        if crate::fsutil::sip_protected(p) {
            return no("macOS protects it (System Integrity Protection)");
        }
        self.check_path(p, scope, meta.is_dir())
    }

    fn shape(&self, p: &Path) -> No {
        let raw = p.to_str().ok_or("its name is not valid text")?;
        if !p.is_absolute()
            || raw.chars().any(char::is_control)
            || raw.ends_with('/')
            || raw.contains("//")
        {
            return no("its path is not valid");
        }
        if p.components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
            || raw.contains("/./")
        {
            return no("its path contains '..'");
        }
        Ok(())
    }

    /// The rules that depend only on the path, usable for something not on disk yet (undo).
    pub fn check_path(&self, p: &Path, scope: Scope, dir: bool) -> No {
        self.shape(p)?;
        if self.home.starts_with(p) {
            return no("it is your home folder or contains it");
        }
        if !p.starts_with(&self.home) {
            if let Some(parent) = self.home.parent()
                && parent != self.root
                && parent != self.root.join("Users")
                && p.starts_with(parent)
            {
                return no("it belongs to another user");
            }
            // A mount name does not identify a personal, shared or backup disk.
            if p.strip_prefix(&self.root).is_ok_and(|r| {
                r.components()
                    .next()
                    .is_some_and(|c| c.as_os_str().eq_ignore_ascii_case("volumes"))
            }) {
                return no("Owl cannot verify ownership on this disk");
            }
        }
        if self
            .exclusions
            .iter()
            .any(|x| crate::fdops::exclusion_matches(p, x))
        {
            return no("you excluded it in Settings");
        }
        if scope == Scope::Own {
            return if self.traces.iter().any(|t| t == p) {
                Ok(())
            } else {
                no("it does not belong to Owl")
            };
        }
        if self
            .own
            .iter()
            .any(|o| p.starts_with(o) || o.starts_with(p))
        {
            return no("it belongs to Owl");
        }
        let rel = p
            .strip_prefix(&self.root)
            .map_err(|_| "it is outside this Mac's startup disk")?;
        let low = PathBuf::from(rel.to_string_lossy().to_lowercase());
        if let Some(w) = low
            .components()
            .find_map(|c| crate::fsutil::precious_name(&c.as_os_str().to_string_lossy()))
            && scope != Scope::Trash
        {
            return Err(format!("it is part of {w}"));
        }
        if let Ok(h) = p.strip_prefix(&self.home) {
            return self.check_home(p, h, scope, dir);
        }
        // A bundle id such as com.example.app also ends in ".app"; in those places it names data.
        let data = rel.starts_with("private/var") || in_places(places::SYSTEM, rel);
        if is_app(p) && scope == Scope::Uninstall && !data {
            let ok = rel.starts_with("Applications") && !rel.starts_with("Applications/Utilities")
                || rel.starts_with("Applications/Utilities") && rel.components().count() == 3
                || rel.starts_with("Library/Input Methods")
                || rel.starts_with("Library/Application Support")
                || rel.starts_with("Library/PrivilegedHelperTools")
                || rel.starts_with("Users/Shared");
            return if ok {
                Ok(())
            } else {
                no("Owl does not remove apps from this place")
            };
        }
        self.check_system(rel, scope)
    }

    fn check_system(&self, rel: &Path, scope: Scope) -> No {
        if rel.starts_with("Users") && !rel.starts_with("Users/Shared") {
            return no("it belongs to another user");
        }
        if shared_place(places::SYSTEM, rel) {
            return no("many apps keep files there");
        }
        if rel.starts_with("Users/Shared") && rel.components().count() < 3 {
            return no("it is a system folder");
        }
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if parts.first().is_some_and(|f| {
            matches!(
                f.as_str(),
                "System" | "bin" | "sbin" | "dev" | "cores" | "Network"
            )
        }) {
            return no("it is part of macOS");
        }
        if rel.starts_with("private/var/folders")
            && !self.user_var.as_ref().is_some_and(|v| {
                self.root.join(rel).strip_prefix(v).is_ok_and(|under| {
                    let mut c = under.components();
                    matches!(
                        c.next().and_then(|s| s.as_os_str().to_str()),
                        Some("C" | "T" | "0" | "X")
                    ) && c.next().is_some()
                })
            })
        {
            return no("Owl cannot verify this user's temporary folder");
        }
        if scope == Scope::Clean
            && parts.len() == 7
            && rel.starts_with("private/var/folders")
            && parts[5] == "C"
            && crate::maintenance::ICON_CACHES.contains(&parts[6].as_str())
        {
            return Ok(());
        }
        if below_place(places::SYSTEM, rel).iter().any(|c| is_apple(c)) {
            return no("it belongs to macOS");
        }
        if parts.iter().skip(1).any(|c| is_password_manager(c))
            && rel.starts_with("Library/Application Support")
        {
            return no("it may hold password manager data");
        }
        if rel.starts_with("private/var/folders") {
            return if matches!(scope, Scope::Clean | Scope::Uninstall) {
                Ok(())
            } else {
                no("it is a system folder")
            };
        }
        let r = match scope {
            Scope::Uninstall => {
                in_places(places::SYSTEM, rel)
                    || vendor_library(rel)
                    // An app folder such as /Applications/Vendor that holds only its own things.
                    || (rel.starts_with("Applications") && parts.len() >= 2 && parts[1] != "Utilities")
            }
            Scope::Clean => {
                (rel.starts_with("Library/Caches") || rel.starts_with("Library/Logs"))
                    && parts.len() >= 3
                    || rel.starts_with("private/var/log") && parts.len() >= 4
            }
            Scope::Manual => {
                rel.starts_with("Users/Shared") && parts.len() >= 3
                    || rel.starts_with("Library") && in_places(places::SYSTEM, rel)
                    || rel.starts_with("opt") && parts.len() >= 3 && parts[1] != "homebrew"
            }
            Scope::Purge => rel.starts_with("Users/Shared") && parts.len() >= 4,
            Scope::Trash | Scope::Own => false,
        };
        let shared = parts.len() <= 3
            && (rel.starts_with("usr/local") || rel.starts_with("opt"))
            && parts.last().is_some_and(|l| places::shared_unix_folder(l));
        if shared {
            return no("other software keeps files there too");
        }
        if r {
            Ok(())
        } else {
            no("it is outside the places this action may touch")
        }
    }

    fn check_home(&self, p: &Path, rel: &Path, scope: Scope, dir: bool) -> No {
        let depth = rel.components().count();
        if depth == 0 {
            return no("it is your home folder");
        }
        if shared_place(places::HOME, rel) {
            return no("many apps keep files there");
        }
        let low = PathBuf::from(rel.to_string_lossy().to_lowercase());
        let first = low
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default();
        let clean = scope == Scope::Clean && clean_exact(&low);
        if first == ".trash" {
            return if scope == Scope::Trash && depth == 2 {
                Ok(())
            } else {
                no("it is already in the Trash")
            };
        }
        if scope == Scope::Trash {
            return no("it is not in the Trash");
        }
        if !clean {
            for t in PROTECTED_TREES {
                // Neither anything inside, nor a folder that contains it.
                if low.starts_with(t) || Path::new(t).starts_with(&low) {
                    return Err(protected_why(t));
                }
            }
            if first.starts_with("onedrive") || first.starts_with("dropbox") {
                return Err(protected_why("dropbox"));
            }
        }
        if depth == 1 && PROTECTED_DOTFILES.contains(&first.as_str()) {
            return no("it holds your own settings");
        }
        if matches!(first.as_str(), "desktop" | "documents") {
            let (folder, key) = if first == "desktop" {
                ("Desktop", "FXICloudDriveDesktop")
            } else {
                ("Documents", "FXICloudDriveDocuments")
            };
            if self.icloud_synced(folder, key)? {
                return no("it is synced with iCloud, so removing it here removes it everywhere");
            }
        }
        let in_lib = low.starts_with("library");
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if in_lib && !clean {
            let recent = low.starts_with("library/application support/com.apple.sharedfilelist/com.apple.lssharedfilelist.applicationrecentdocuments")
                && depth == 5
                && parts.last().is_some_and(|l| !is_apple(l));
            if !recent && below_place(places::HOME, rel).iter().any(|c| is_apple(c)) {
                return no("it belongs to macOS");
            }
            if parts.iter().skip(2).any(|c| is_password_manager(c))
                && !low.starts_with("library/caches")
            {
                return no("it may hold password manager data");
            }
        }
        let part = scope == Scope::Uninstall && depth == 2 && first.starts_with('.');
        if !in_lib && is_password_manager(&first) || part && is_password_manager(&parts[1]) {
            return no("it may hold password manager data");
        }
        let ok = match scope {
            Scope::Clean => clean || clean_home(&low, depth, &name(p)),
            Scope::Uninstall => {
                (is_app(p) && !in_lib)
                    || in_places(places::HOME, rel)
                    || vendor_library(rel)
                    || (depth == 1 && first.starts_with('.'))
                    || (part && open_hidden_folder(&first))
                    || homebrew_download(&low)
                    || user_folder(&low, depth)
            }
            Scope::Purge => {
                !in_lib && depth >= 2 && dir && crate::purge::is_artifact_name(&name(p))
            }
            Scope::Manual => {
                const TOP: &[&str] = &[
                    "desktop",
                    "documents",
                    "downloads",
                    "library",
                    "movies",
                    "music",
                    "pictures",
                    "public",
                    "applications",
                ];
                !(depth == 1 && (TOP.contains(&first.as_str()) || first.starts_with('.')))
                    && !(in_lib && depth < 3)
            }
            Scope::Trash | Scope::Own => false,
        };
        if ok {
            Ok(())
        } else {
            no("it is outside the places this action may touch")
        }
    }

    /// Only explicit "off" overrides an old CloudDocs directory. A missing key is
    /// safe only if the corresponding directory is demonstrably absent.
    fn icloud_synced(&self, folder: &str, key: &str) -> Result<bool, String> {
        const UNKNOWN: &str = "Owl could not verify whether this folder syncs with iCloud";
        match self.finder_bool(key).map_err(|()| UNKNOWN)? {
            Some(on) => Ok(on),
            None => {
                let cloud = self
                    .home
                    .join("Library/Mobile Documents/com~apple~CloudDocs")
                    .join(folder);
                match crate::fdops::open_dir(&cloud) {
                    Ok(_) => Ok(true),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(_) => Err(UNKNOWN.into()),
                }
            }
        }
    }

    fn finder_bool(&self, key: &str) -> Result<Option<bool>, ()> {
        // SAFETY: geteuid never fails.
        let same_user = unsafe { libc::geteuid() } == self.uid;
        if self.live && same_user {
            use objc2_core_foundation::{CFPreferencesCopyAppValue, CFString};
            let (d, k) = (
                CFString::from_str("com.apple.finder"),
                CFString::from_str(key),
            );
            if let Some(v) = CFPreferencesCopyAppValue(&k, &d) {
                let pv = crate::sys::cf::to_plist(&v).ok_or(())?;
                return plist_bool(&pv).map(Some).ok_or(());
            }
        }
        let path = self.home.join("Library/Preferences/com.apple.finder.plist");
        read_plist_bool(&path, key, Some(self.uid))
    }
}

fn plist_bool(v: &plist::Value) -> Option<bool> {
    match v {
        plist::Value::Boolean(b) => Some(*b),
        plist::Value::Integer(n) => {
            if n.as_signed() == Some(0) || n.as_unsigned() == Some(0) {
                Some(false)
            } else {
                Some(true)
            }
        }
        _ => None,
    }
}

fn read_plist_bool(path: &Path, key: &str, expected_uid: Option<u32>) -> Result<Option<bool>, ()> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let meta = f.metadata().map_err(|_| ())?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.len() > 16 * 1024 * 1024
        || expected_uid.is_some_and(|uid| meta.uid() != uid)
    {
        return Err(());
    }
    let v = plist::Value::from_reader(f).map_err(|_| ())?;
    v.as_dictionary()
        .ok_or(())?
        .get(key)
        .map(|v| plist_bool(v).ok_or(()))
        .transpose()
}

fn protected_why(t: &str) -> String {
    let w = match t {
        "library/mobile documents"
        | "library/cloudstorage"
        | "dropbox"
        | "onedrive"
        | "google drive"
        | "box"
        | "box sync"
        | "creative cloud files"
        | "icloud drive (archive)"
        | "nextcloud"
        | "proton drive"
        | "synologydrive"
        | "mega"
        | "sync"
        | "pcloud drive" => {
            "it is synced with a cloud service, so removing it here removes it everywhere"
        }
        _ if t.starts_with('.') => "it may hold credentials or your own settings",
        "library/keychains" => "it holds your passwords",
        _ => "it holds your personal data",
    };
    w.into()
}

/// A hidden folder in home that may be removed as a whole, so also in parts.
fn open_hidden_folder(first: &str) -> bool {
    first.starts_with('.')
        && !PROTECTED_DOTFILES.contains(&first)
        && !PROTECTED_TREES
            .iter()
            .any(|t| Path::new(t).starts_with(first))
}

pub fn is_app(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))
}

/// A folder many apps use, or one that contains such a folder. A browser's own
/// folder is the browser's, although other apps leave connections in it.
/// Is this one of the standard places, or a folder around them?
pub(crate) fn holds_places(env: &Env, p: &Path) -> bool {
    p.strip_prefix(&env.home)
        .is_ok_and(|r| shared_place(places::HOME, r))
        || p.strip_prefix(&env.root)
            .is_ok_and(|r| shared_place(places::SYSTEM, r))
}

fn shared_place(list: &[Place], rel: &Path) -> bool {
    list.iter().any(|q| {
        Path::new(q.dir) == rel || (q.what != places::BROWSER && Path::new(q.dir).starts_with(rel))
    })
}

/// Inside one of the listed places, at the allowed depth.
fn in_places(list: &[Place], rel: &Path) -> bool {
    list.iter().any(|pl| {
        rel.strip_prefix(pl.dir).is_ok_and(|r| {
            let d = r.components().count();
            // Folders that are places themselves are shared by many apps.
            d >= 1 && d <= usize::from(pl.depth) && !shared_place(list, rel)
        })
    })
}

/// The part of a path below the standard folder it is in. Folder names such as
/// "Spotlight" mean something else there than at the end of a path.
fn below_place(list: &[Place], rel: &Path) -> Vec<String> {
    let skip = list
        .iter()
        .filter(|p| rel.starts_with(p.dir))
        .map(|p| Path::new(p.dir).components().count())
        .max()
        .unwrap_or(0);
    rel.components()
        .skip(skip)
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect()
}

/// `Library/Vendor` or `Library/Vendor/Product`, where Vendor is not a standard folder.
fn vendor_library(rel: &Path) -> bool {
    let mut c = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned());
    c.next().as_deref() == Some("Library")
        && c.next()
            .is_some_and(|v| !places::standard_library_folder(&v))
        && c.count() <= 1
}

/// One file Homebrew downloaded for a cask, or the link that names its cask.
fn homebrew_download(low: &Path) -> bool {
    ["cask", "downloads"].iter().any(|d| {
        low.strip_prefix(Path::new("library/caches/homebrew").join(d))
            .is_ok_and(|r| r.components().count() == 1)
    })
}

/// Folders an app makes for documents: `~/Documents/App`, `~/Movies/App` and so on.
fn user_folder(low: &Path, depth: usize) -> bool {
    depth == 2
        && [
            "documents",
            "movies",
            "music",
            "pictures",
            "desktop",
            "public",
        ]
        .iter()
        .any(|d| low.starts_with(d))
}

/// Cache locations inside otherwise protected trees. Each holds only copies that are recreated.
fn clean_exact(low: &Path) -> bool {
    const INSIDE: &[&str] = &[
        "library/containers/com.apple.mail/data/library/mail downloads",
        "library/messages/caches",
        "library/application support/mobilesync/backup",
        "library/itunes/iphone software updates",
        "library/itunes/ipad software updates",
        "library/itunes/ipod software updates",
        "library/group containers/k36bkf7t3d.group.com.apple.configurator/library/caches/firmware",
    ];
    INSIDE.iter().any(|d| {
        low.strip_prefix(d)
            .is_ok_and(|r| r.components().count() >= 1)
    }) || crate::clean::DEV_CACHES
        .iter()
        .any(|(d, ..)| low == Path::new(&d.to_lowercase()))
        || low.components().count() == 5
            && low.starts_with("library/containers")
            && low.ends_with("data/library/caches")
            && !low
                .components()
                .any(|c| is_apple(&c.as_os_str().to_string_lossy()))
}

fn clean_home(low: &Path, depth: usize, leaf: &str) -> bool {
    let under = |d: &str| {
        low.strip_prefix(d)
            .is_ok_and(|r| r.components().count() >= 1)
    };
    under("library/caches")
        || under("library/logs")
        || (low.starts_with("library/application support") && depth >= 4 && chromium_cache(leaf))
        || (low.starts_with("library/containers")
            && depth >= 6
            && low.to_string_lossy().contains("/data/library/caches/"))
        || (low.starts_with("library/group containers")
            && depth >= 5
            && low.to_string_lossy().contains("/library/caches/"))
        || (low.starts_with("library/group containers") && low.ends_with("postbox/media"))
        || (low.starts_with("library/preferences")
            && depth == 3
            && low.extension().is_some_and(|e| e == "plist"))
        || (low.starts_with("library/saved application state") && depth == 3)
        || (low.starts_with("downloads") && depth >= 2)
        || (low.starts_with("desktop")
            && depth == 2
            && matches!(
                crate::fsutil::ext(low).as_str(),
                "dmg" | "pkg" | "xip" | "iso"
            ))
}

/// Would the current user need root to move this? A folder can only be moved to a
/// different parent by someone who may write to the folder itself.
pub fn needs_root(p: &Path) -> bool {
    let w = |q: &Path| {
        crate::fsutil::cstr(q).is_ok_and(|c| {
            // SAFETY: valid C string.
            unsafe {
                libc::faccessat(libc::AT_FDCWD, c.as_ptr(), libc::W_OK, libc::AT_EACCESS) == 0
            }
        })
    };
    let Some(parent) = p.parent() else {
        return true;
    };
    // SAFETY: geteuid never fails.
    let me = unsafe { libc::geteuid() };
    // The user's own folder with write permission: if it still cannot be opened,
    // privacy protection is the reason and an administrator password does not help.
    let mine =
        |q: &Path| fs::symlink_metadata(q).is_ok_and(|m| m.uid() == me && m.mode() & 0o200 != 0);
    let w = |q: &Path| w(q) || (me != 0 && mine(q) && crate::fsutil::flags(q) & 0x20006 == 0);
    if !w(parent) || (is_real_dir(p) && !w(p)) {
        return true;
    }
    let sticky = fs::metadata(parent).is_ok_and(|m| m.mode() & 0o1000 != 0 && m.uid() != me);
    sticky && fs::symlink_metadata(p).is_ok_and(|m| m.uid() != me)
}

#[cfg(test)]
#[path = "tests/safety.rs"]
mod tests;
