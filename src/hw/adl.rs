// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at http://mozilla.org/MPL/2.0/.
// Structures and the way they are used from LibreHardwareMonitor (AtiAdlxx.cs, AmdGpu.cs, AmdGpuGroup.cs).
// Copyright (C) LibreHardwareMonitor and Contributors.

//! AMD Radeon temperature, power and fans through the driver's own atiadlxx.dll (ADL).
//! Not yet tried on a real Radeon card.

use super::{Fan, Mode, Res, Snapshot, Temp, nvml::sym};
use crate::limits;
use std::ffi::{CStr, c_char, c_void};
use windows::{
    Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    core::w,
};

type Ctx = *mut c_void;
type Alloc = extern "C" fn(i32) -> *mut c_void;

const PATH: usize = 256;

#[repr(C)]
struct AdapterInfo {
    size: i32,
    index: i32,
    udid: [c_char; PATH],
    bus: i32,
    device: i32,
    function: i32,
    vendor: i32,
    name: [c_char; PATH],
    display: [c_char; PATH],
    present: i32,
    exist: i32,
    driver_path: [c_char; PATH],
    driver_path_ext: [c_char; PATH],
    pnp: [c_char; PATH],
    os_display: i32,
}
const _: () = assert!(size_of::<AdapterInfo>() == 1572);

#[repr(C)]
#[derive(Default)]
struct FanSpeed {
    size: i32,
    kind: i32,
    speed: i32,
    flags: i32,
}

#[repr(C)]
#[derive(Default)]
struct FanInfo {
    size: i32,
    flags: i32,
    min_percent: i32,
    max_percent: i32,
    min_rpm: i32,
    max_rpm: i32,
}

#[repr(C)]
#[derive(Default)]
struct Temperature {
    size: i32,
    millidegrees: i32,
}

#[repr(C)]
struct PmLog {
    size: i32,
    /// Supported flag and value, by `PMLOG_*` index.
    sensors: [[i32; 2]; 256],
}

const PERCENT: i32 = 1;
const RPM: i32 = 2;
const USER_DEFINED: i32 = 1;
const PMLOG_EDGE: usize = 8;
const PMLOG_FAN_RPM: usize = 14;
const PMLOG_FAN_PERCENT: usize = 15;
const PMLOG_ASIC_POWER: usize = 23;
const PMLOG_GFX_TEMP: usize = 28;
const PMLOG_BOARD_POWER: usize = 73;

type GetFan = unsafe extern "C" fn(Ctx, i32, i32, *mut FanSpeed) -> i32;
type SetFan = unsafe extern "C" fn(Ctx, i32, i32, *mut FanSpeed) -> i32;
type Default_ = unsafe extern "C" fn(Ctx, i32, i32) -> i32;
type GetInfo = unsafe extern "C" fn(Ctx, i32, i32, *mut FanInfo) -> i32;
type GetTemp = unsafe extern "C" fn(Ctx, i32, i32, *mut Temperature) -> i32;
type GetPmLog = unsafe extern "C" fn(Ctx, i32, *mut PmLog) -> i32;

struct Gpu {
    index: i32,
    limit: f32,
    /// Lowest and highest duty the card accepts.
    range: (i32, i32),
}

pub struct Adl {
    ctx: Ctx,
    gpus: Vec<Gpu>,
    get: GetFan,
    set: SetFan,
    default: Default_,
    temp: GetTemp,
    /// Vega and later; missing on older drivers.
    pmlog: Option<GetPmLog>,
}

/// ADL hands some results back in memory from this. They are few and small, so they are never freed.
extern "C" fn alloc(size: i32) -> *mut c_void {
    Box::leak(vec![0u8; size.max(0) as usize].into_boxed_slice()).as_mut_ptr().cast()
}

/// The PCI vendor in the UDID: the vendor field itself is wrong on Windows, as LibreHardwareMonitor notes.
fn vendor(udid: &str) -> Option<u16> {
    let v = udid.split("PCI_VEN_").nth(1)?;
    u16::from_str_radix(v.get(..4)?, 16).ok()
}

fn text(s: &[c_char]) -> String {
    unsafe { CStr::from_ptr(s.as_ptr()) }.to_string_lossy().into_owned()
}

impl Adl {
    // The library and context stay for the life of the process, so nothing is freed.
    pub fn open() -> Res<Self> {
        unsafe {
            let lib = LoadLibraryExW(w!("atiadlxx.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|_| "no AMD driver".to_string())?;
            let create: unsafe extern "C" fn(Alloc, i32, *mut Ctx) -> i32 = sym(lib, c"ADL2_Main_Control_Create")?;
            let count: unsafe extern "C" fn(Ctx, *mut i32) -> i32 = sym(lib, c"ADL2_Adapter_NumberOfAdapters_Get")?;
            let infos: unsafe extern "C" fn(Ctx, *mut AdapterInfo, i32) -> i32 =
                sym(lib, c"ADL2_Adapter_AdapterInfo_Get")?;
            let fan_info: GetInfo = sym(lib, c"ADL2_Overdrive5_FanSpeedInfo_Get")?;
            let mut ctx = std::ptr::null_mut();
            check(create(alloc, 1, &mut ctx), "ADL2_Main_Control_Create")?;
            let mut n = 0;
            check(count(ctx, &mut n), "ADL2_Adapter_NumberOfAdapters_Get")?;
            let mut list: Vec<AdapterInfo> = (0..n.max(0)).map(|_| std::mem::zeroed()).collect();
            if n > 0 {
                let size = (list.len() * size_of::<AdapterInfo>()) as i32;
                check(infos(ctx, list.as_mut_ptr(), size), "ADL2_Adapter_AdapterInfo_Get")?;
            }
            let mut seen = Vec::new();
            let mut gpus = Vec::new();
            for a in &list {
                // One card shows up once per display output.
                if vendor(&text(&a.udid)) != Some(0x1002) || seen.contains(&(a.bus, a.device)) {
                    continue;
                }
                seen.push((a.bus, a.device));
                // Integrated graphics have no fan.
                let mut info = FanInfo { size: size_of::<FanInfo>() as i32, ..Default::default() };
                if fan_info(ctx, a.index, 0, &mut info) != 0 || info.max_percent <= 0 {
                    continue;
                }
                let name = text(&a.name);
                gpus.push(Gpu {
                    index: a.index,
                    limit: limits::gpu(&name, None),
                    range: (info.min_percent.max(0), info.max_percent.min(100)),
                });
            }
            if gpus.is_empty() {
                return Err("no AMD card with a fan".into());
            }
            Ok(Self {
                ctx,
                gpus,
                get: sym(lib, c"ADL2_Overdrive5_FanSpeed_Get")?,
                set: sym(lib, c"ADL2_Overdrive5_FanSpeed_Set")?,
                default: sym(lib, c"ADL2_Overdrive5_FanSpeedToDefault_Set")?,
                temp: sym(lib, c"ADL2_Overdrive5_Temperature_Get")?,
                pmlog: sym(lib, c"ADL2_New_QueryPMLogData_Get").ok(),
            })
        }
    }

    fn gpu(&self, gpu: usize) -> Res<&Gpu> {
        self.gpus.get(gpu).ok_or_else(|| "no such AMD card".into())
    }

    /// Takes the fan away from the card. Cards that only take fan curves refuse this.
    pub fn set(&self, gpu: usize, percent: f32) -> Res<()> {
        let g = self.gpu(gpu)?;
        let (min, max) = g.range;
        // False for NaN as well.
        if !(percent >= min as f32 && percent <= max as f32) {
            return Err(format!("the card accepts {min}-{max}%, not {percent}%"));
        }
        let mut v = FanSpeed {
            size: size_of::<FanSpeed>() as i32,
            kind: PERCENT,
            speed: percent.round() as i32,
            flags: USER_DEFINED,
        };
        check(unsafe { (self.set)(self.ctx, g.index, 0, &mut v) }, "ADL2_Overdrive5_FanSpeed_Set")
    }

    pub fn auto(&self, gpu: usize) -> Res<()> {
        let g = self.gpu(gpu)?;
        check(unsafe { (self.default)(self.ctx, g.index, 0) }, "ADL2_Overdrive5_FanSpeedToDefault_Set")
    }

    fn fan(&self, g: &Gpu, kind: i32) -> Option<FanSpeed> {
        let mut v = FanSpeed { size: size_of::<FanSpeed>() as i32, kind, ..Default::default() };
        (unsafe { (self.get)(self.ctx, g.index, 0, &mut v) } == 0).then_some(v)
    }

    pub fn read(&self, s: &mut Snapshot) {
        s.gpu_limit = s.gpu_limit.or(self.gpus.first().map(|g| g.limit));
        for (n, g) in self.gpus.iter().enumerate() {
            let log = self.pmlog.and_then(|f| {
                let mut out: Box<PmLog> = Box::new(unsafe { std::mem::zeroed() });
                out.size = size_of::<PmLog>() as i32;
                (unsafe { f(self.ctx, g.index, &mut *out) } == 0).then_some(out)
            });
            let at = |i: usize| log.as_ref().and_then(|l| (l.sensors[i][0] != 0).then_some(l.sensors[i][1]));
            let celsius = at(PMLOG_EDGE).or_else(|| at(PMLOG_GFX_TEMP)).map(|t| t as f32).or_else(|| {
                let mut t = Temperature { size: size_of::<Temperature>() as i32, ..Default::default() };
                (unsafe { (self.temp)(self.ctx, g.index, 0, &mut t) } == 0).then_some(t.millidegrees as f32 / 1000.0)
            });
            s.temps.push(Temp {
                id: super::next_gpu(s),
                name: "AMD GPU".into(),
                celsius: celsius.filter(|t| (1.0..125.0).contains(t)),
            });
            let watts = at(PMLOG_BOARD_POWER).or_else(|| at(PMLOG_ASIC_POWER)).map(|w| w as f32);
            s.gpu_watts = s.gpu_watts.or(watts.filter(|w| *w > 0.0));
            let percent = self.fan(g, PERCENT);
            let mode = match &percent {
                Some(v) if v.flags & USER_DEFINED != 0 => Mode::Software,
                Some(_) => Mode::Firmware,
                None => Mode::Unknown,
            };
            let rpm = at(PMLOG_FAN_RPM).or_else(|| self.fan(g, RPM).map(|v| v.speed));
            s.fans.push(Fan {
                id: format!("adl{n}/0"),
                name: "GPU Fan".into(),
                rpm: rpm.filter(|r| *r >= 0).map(|r| r as f32),
                mode,
                duty: if mode == Mode::Software {
                    at(PMLOG_FAN_PERCENT).or(percent.map(|v| v.speed)).map(|d| d as f32)
                } else {
                    None
                },
            });
        }
    }
}

fn check(code: i32, what: &str) -> Res<()> {
    match code {
        0 | 1 => Ok(()), // ADL_OK, ADL_OK_WARNING
        -8 => Err(format!("{what}: not supported by this card")),
        _ => Err(format!("{what} failed with code {code}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_vendor_from_the_udid() {
        assert_eq!(vendor(r"PCI_VEN_1002&DEV_744C&SUBSYS_0E3B1002&REV_C8_6&1A2B3C4D&0&0008"), Some(0x1002));
        assert_eq!(vendor("PCI_VEN_10DE&DEV_2882"), Some(0x10DE));
        assert_eq!(vendor(""), None);
    }
}

/// Reads only: `cargo test opens_amd_and_intel_cards -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore = "needs the real drivers"]
fn opens_amd_and_intel_cards() {
    let mut s = Snapshot::default();
    match Adl::open() {
        Ok(a) => a.read(&mut s),
        Err(e) => println!("AMD: {e}"),
    }
    match super::igcl::Igcl::open() {
        Ok(i) => i.read(&mut s),
        Err(e) => println!("Intel: {e}"),
    }
    println!("{:?}\n{:?}", s.temps, s.fans);
}
