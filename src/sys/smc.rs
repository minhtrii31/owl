//! Reading the System Management Controller: fan speeds and total power.
//! Only the read commands exist here; Owl never writes to it.
use super::iokit;
use std::ffi::c_void;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    static mach_task_self_: u32;
    fn IOServiceOpen(s: u32, task: u32, kind: u32, out: *mut u32) -> i32;
    fn IOServiceClose(c: u32) -> i32;
    fn IOConnectCallStructMethod(
        c: u32,
        sel: u32,
        i: *const c_void,
        il: usize,
        o: *mut c_void,
        ol: *mut usize,
    ) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct KeyInfo {
    size: u32,
    kind: u32,
    attr: u8,
}

/// The fixed 80-byte message the controller's driver expects.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Message {
    key: u32,
    version: [u8; 6],
    limits: [u32; 4],
    info: KeyInfo,
    result: u8,
    status: u8,
    command: u8,
    index: u32,
    bytes: [u8; 32],
}

pub struct Smc(u32);

impl Smc {
    pub fn open() -> Option<Self> {
        let s = iokit::services("AppleSMC").into_iter().next()?;
        let mut c = 0;
        // SAFETY: a valid service; the connection is closed on drop.
        (unsafe { IOServiceOpen(s.0, mach_task_self_, 0, &mut c) } == 0
            && size_of::<Message>() == 80)
            .then_some(Self(c))
    }

    fn call(&self, m: &Message) -> Option<Message> {
        let mut o = Message::default();
        let mut n = size_of::<Message>();
        // SAFETY: both structures have the size passed.
        let r = unsafe {
            IOConnectCallStructMethod(
                self.0,
                2,
                (&raw const *m).cast(),
                n,
                (&raw mut o).cast(),
                &mut n,
            )
        };
        (r == 0 && o.result == 0).then_some(o)
    }

    /// The value of a four-letter key as a number.
    pub fn get(&self, key: &str) -> Option<f64> {
        let k = u32::from_be_bytes(key.as_bytes().try_into().ok()?);
        let info = self
            .call(&Message {
                key: k,
                command: 9,
                ..Default::default()
            })?
            .info;
        let o = self.call(&Message {
            key: k,
            command: 5,
            info,
            ..Default::default()
        })?;
        let b = &o.bytes;
        Some(match &info.kind.to_be_bytes() {
            b"flt " => f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            b"ui8 " => f64::from(b[0]),
            b"ui16" => f64::from(u16::from_be_bytes([b[0], b[1]])),
            b"fpe2" => f64::from(u16::from_be_bytes([b[0], b[1]])) / 4.0,
            b"sp78" => f64::from(i16::from_be_bytes([b[0], b[1]])) / 256.0,
            _ => return None,
        })
    }
}

impl Drop for Smc {
    fn drop(&mut self) {
        // SAFETY: opened in `open`, closed once.
        unsafe { IOServiceClose(self.0) };
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, PartialEq)]
pub struct Fan {
    pub rpm: f64,
    pub min: f64,
    pub max: f64,
}

impl Smc {
    pub fn fans_checked(&self) -> Option<Vec<Fan>> {
        let n = self.get("FNum")? as usize;
        let mut fans = Vec::with_capacity(n.min(10));
        for i in 0..n.min(10) {
            fans.push(Fan {
                rpm: self.get(&format!("F{i}Ac"))?,
                min: self.get(&format!("F{i}Mn")).unwrap_or(0.0),
                max: self.get(&format!("F{i}Mx")).unwrap_or(0.0),
            });
        }
        Some(fans)
    }
    pub fn fans(&self) -> Vec<Fan> {
        self.fans_checked().unwrap_or_default()
    }
    /// Watts the whole Mac uses.
    pub fn system_watts(&self) -> Option<f64> {
        self.get("PSTR").filter(|w| (0.0..2000.0).contains(w))
    }
}
