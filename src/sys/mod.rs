//! Talking to macOS below the level of its public frameworks. Private or
//! undocumented interfaces live only here and simply report nothing when missing.
pub mod apps;
pub mod awake;
pub mod battery;
pub mod bluetooth;
pub mod cf;
pub mod codesign;
pub mod fsevents;
pub mod hid;
pub mod host;
pub mod iokit;
pub mod keychain;
pub mod loginitem_self;
pub mod loginitems;
pub mod notify;
pub mod power;
pub mod prefs;
pub mod proc;
pub mod sign;
pub mod smc;
pub mod sqlite;
pub mod touchbar;
pub mod usage;
pub mod usb;

pub(crate) const HOST_DISABLED: &str = "This action is unavailable in the sandbox";

/// Dispatch a macOS service which has no equivalent on a fake Mac.
pub(crate) fn host_call<T>(
    env: &crate::env::Env,
    service: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    if !env.live {
        return Err(HOST_DISABLED.into());
    }
    service()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fx::Fx;

    #[test]
    fn sandbox_host_calls_never_reach_the_service() {
        let f = Fx::new();
        let marker = f.h("calls");
        let service = || {
            std::fs::write(&marker, "called").unwrap();
            Ok(())
        };
        assert!(host_call(&f.env, service).is_err());
        assert_eq!(std::fs::read(&marker).unwrap(), b"data");

        let mut live = f.env.clone();
        live.live = true;
        host_call(&live, service).unwrap();
        assert_eq!(std::fs::read(marker).unwrap(), b"called");
    }
}
