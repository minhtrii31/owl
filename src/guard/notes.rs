//! A note for each time Owl crashed, hung or was gone without a word. The guard adds them, since
//! Owl no longer can. They hold no names of files, folders or apps.
use super::{Hello, Sign};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::SystemTime;

/// In the folder of the recorded usage, so that it is deleted with it.
pub const FILE: &str = "endings.log";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    Crash,
    Hang,
    /// Ended by force, by macOS, or with the power.
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Note {
    pub at: i64,
    pub how: How,
    pub pid: i32,
    /// How long Owl had been open.
    pub ran_secs: i64,
    /// The last sign of life.
    pub sign: Sign,
    pub owl: String,
    pub macos: String,
    /// Seconds a hang took that ended by itself.
    pub lasted: Option<i64>,
}

impl Note {
    pub fn new(at: i64, how: How, who: &Hello, sign: Sign) -> Self {
        Self {
            at,
            how,
            pid: who.pid,
            ran_secs: (at - who.started).max(0),
            sign,
            owl: who.owl.clone(),
            macos: who.macos.clone(),
            lasted: None,
        }
    }
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Adds a note to the folder, which has to be there and to belong to this user alone.
pub fn add(folder: &Path, note: &Note) -> io::Result<()> {
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY)
        .open(folder)?;
    // SAFETY: getuid takes no arguments.
    let me = unsafe { libc::getuid() };
    let private = |m: &std::fs::Metadata| m.uid() == me && m.mode() & 0o022 == 0;
    if !private(&dir.metadata()?) {
        return Err(io::Error::other("the folder is not private"));
    }
    dir.lock()?;
    let mut f = File::options()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
        .open(folder.join(FILE))?;
    let m = f.metadata()?;
    if !m.is_file() || m.nlink() != 1 || !private(&m) {
        return Err(io::Error::other("the file is not private"));
    }
    let mut line = serde_json::to_vec(note)?;
    line.push(b'\n');
    f.write_all(&line)?;
    f.sync_all()
}
