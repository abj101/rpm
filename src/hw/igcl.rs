//! Intel Arc temperature and fans through the driver's own ControlLib.dll (Intel Graphics Control Library).
//! Layouts from igcl_api.h. Not yet tried on a real Arc card.

use super::{Fan, Mode, Res, Snapshot, Temp, nvml::sym};
use crate::limits;
use std::ffi::c_void;
use windows::{
    Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    core::w,
};

type H = *mut c_void;

#[repr(C)]
#[derive(Default)]
struct InitArgs {
    size: u32,
    version: u8,
    app_version: u32,
    flags: u32,
    supported_version: u32,
    uid: [u8; 16],
}
/// CTL_MAKE_VERSION(1, 1)
const IMPL_VERSION: u32 = 1 << 16 | 1;
/// CTL_INIT_FLAG_USE_LEVEL_ZERO, which the sensor calls need.
const USE_LEVEL_ZERO: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Speed {
    size: u32,
    version: u8,
    speed: i32,
    units: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TempSpeed {
    size: u32,
    version: u8,
    temperature: u32,
    speed: Speed,
}

const PAIRS: usize = 32;

#[repr(C)]
#[derive(Clone, Copy)]
struct Table {
    size: u32,
    version: u8,
    points: i32,
    table: [TempSpeed; PAIRS],
}

#[repr(C)]
#[derive(Default)]
struct FanProps {
    size: u32,
    version: u8,
    can_control: bool,
    modes: u32,
    units: u32,
    max_rpm: i32,
    max_points: i32,
}

#[repr(C)]
struct Config {
    size: u32,
    version: u8,
    mode: u32,
    fixed: Speed,
    table: Table,
}

#[repr(C)]
#[derive(Default)]
struct TempProps {
    size: u32,
    version: u8,
    kind: u32,
    max: f64,
}

const RPM: u32 = 0;
const PERCENT: u32 = 1;
const MODE_DEFAULT: u32 = 0;
const MODE_FIXED: u32 = 1;
const MODE_TABLE: u32 = 2;
const SENSOR_GPU: u32 = 1;

type Enum = unsafe extern "C" fn(H, *mut u32, *mut H) -> u32;

struct Gpu {
    fans: Vec<(H, FanProps)>,
    temp: Option<H>,
    limit: f32,
}

pub struct Igcl {
    gpus: Vec<Gpu>,
    fan_state: unsafe extern "C" fn(H, u32, *mut i32) -> u32,
    fan_config: unsafe extern "C" fn(H, *mut Config) -> u32,
    temp_state: unsafe extern "C" fn(H, *mut f64) -> u32,
    /// All three or nothing: a fan we cannot hand back must never be taken.
    write: Option<Write>,
}

#[derive(Clone, Copy)]
struct Write {
    fixed: unsafe extern "C" fn(H, *const Speed) -> u32,
    table: unsafe extern "C" fn(H, *const Table) -> u32,
    default: unsafe extern "C" fn(H) -> u32,
}

/// Every handle in a list that the library counts first and fills second.
unsafe fn list(f: Enum, of: H) -> Vec<H> {
    let mut n = 0;
    if unsafe { f(of, &mut n, std::ptr::null_mut()) } != 0 {
        return vec![];
    }
    let mut v = vec![std::ptr::null_mut(); n as usize];
    if unsafe { f(of, &mut n, v.as_mut_ptr()) } != 0 {
        return vec![];
    }
    v.truncate(n as usize);
    v
}

fn speed(percent: i32) -> Speed {
    Speed { size: size_of::<Speed>() as u32, version: 0, speed: percent, units: PERCENT }
}

/// The same duty at every temperature, for cards that only take a table.
fn flat(percent: i32) -> Table {
    let point = |t| TempSpeed { size: size_of::<TempSpeed>() as u32, version: 0, temperature: t, speed: speed(percent) };
    let mut table = [TempSpeed::default(); PAIRS];
    table[0] = point(0);
    table[1] = point(100);
    Table { size: size_of::<Table>() as u32, version: 0, points: 2, table }
}

impl Igcl {
    // The library and handles stay for the life of the process, so nothing is freed.
    pub fn open() -> Res<Self> {
        unsafe {
            let lib = LoadLibraryExW(w!("ControlLib.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|_| "no Intel graphics driver".to_string())?;
            let init: unsafe extern "C" fn(*mut InitArgs, *mut H) -> u32 = sym(lib, c"ctlInit")?;
            let devices: Enum = sym(lib, c"ctlEnumerateDevices")?;
            let fans: Enum = sym(lib, c"ctlEnumFans")?;
            let temps: Enum = sym(lib, c"ctlEnumTemperatureSensors")?;
            let fan_props: unsafe extern "C" fn(H, *mut FanProps) -> u32 = sym(lib, c"ctlFanGetProperties")?;
            let temp_props: unsafe extern "C" fn(H, *mut TempProps) -> u32 = sym(lib, c"ctlTemperatureGetProperties")?;
            let mut args = InitArgs {
                size: size_of::<InitArgs>() as u32,
                app_version: IMPL_VERSION,
                flags: USE_LEVEL_ZERO,
                ..Default::default()
            };
            let mut api = std::ptr::null_mut();
            let code = init(&mut args, &mut api);
            if code != 0 {
                return Err(format!("ctlInit failed with code {code:#X}"));
            }
            let mut gpus = Vec::new();
            for dev in list(devices, api) {
                // Integrated graphics have no fan.
                let fans: Vec<_> = list(fans, dev)
                    .into_iter()
                    .filter_map(|h| {
                        let mut p = FanProps { size: size_of::<FanProps>() as u32, ..Default::default() };
                        (fan_props(h, &mut p) == 0).then_some((h, p))
                    })
                    .collect();
                if fans.is_empty() {
                    continue;
                }
                let mut max = None;
                let temp = list(temps, dev).into_iter().find(|&h| {
                    let mut p = TempProps { size: size_of::<TempProps>() as u32, ..Default::default() };
                    let gpu = temp_props(h, &mut p) == 0 && p.kind == SENSOR_GPU;
                    max = gpu.then_some(p.max as f32);
                    gpu
                });
                gpus.push(Gpu { fans, temp, limit: limits::gpu("Intel Arc", max) });
            }
            if gpus.is_empty() {
                return Err("no Intel card with a fan".into());
            }
            Ok(Self {
                gpus,
                fan_state: sym(lib, c"ctlFanGetState")?,
                fan_config: sym(lib, c"ctlFanGetConfig")?,
                temp_state: sym(lib, c"ctlTemperatureGetState")?,
                write: (|| {
                    Ok::<_, String>(Write {
                        fixed: sym(lib, c"ctlFanSetFixedSpeedMode")?,
                        table: sym(lib, c"ctlFanSetSpeedTableMode")?,
                        default: sym(lib, c"ctlFanSetDefaultMode")?,
                    })
                })()
                .ok(),
            })
        }
    }

    fn fan(&self, gpu: usize, fan: u32) -> Res<(&(H, FanProps), Write)> {
        let f = self.gpus.get(gpu).and_then(|g| g.fans.get(fan as usize)).ok_or("no such Intel GPU fan")?;
        Ok((f, self.write.ok_or("this driver cannot control fans")?))
    }

    /// Takes the fan away from the card: a fixed duty, or a flat table where the card only takes tables.
    pub fn set(&self, gpu: usize, fan: u32, percent: f32) -> Res<()> {
        let ((h, p), w) = self.fan(gpu, fan)?;
        if !(0.0..=100.0).contains(&percent) || !p.can_control || p.units & 1 << PERCENT == 0 {
            return Err(format!("this card does not take {percent}%"));
        }
        let pct = percent.round() as i32;
        let code = if p.modes & 1 << MODE_FIXED != 0 {
            unsafe { (w.fixed)(*h, &speed(pct)) }
        } else if p.modes & 1 << MODE_TABLE != 0 && p.max_points >= 2 {
            unsafe { (w.table)(*h, &flat(pct)) }
        } else {
            return Err("this card does not let software set its fan".into());
        };
        check(code, "ctlFanSet")
    }

    pub fn auto(&self, gpu: usize, fan: u32) -> Res<()> {
        let ((h, _), w) = self.fan(gpu, fan)?;
        check(unsafe { (w.default)(*h) }, "ctlFanSetDefaultMode")
    }

    pub fn read(&self, s: &mut Snapshot) {
        s.gpu_limit = s.gpu_limit.or(self.gpus.first().map(|g| g.limit));
        for (n, g) in self.gpus.iter().enumerate() {
            let celsius = g.temp.and_then(|h| {
                let mut t = 0.0;
                (unsafe { (self.temp_state)(h, &mut t) } == 0).then_some(t as f32)
            });
            s.temps.push(Temp {
                id: super::next_gpu(s),
                name: "Intel GPU".into(),
                celsius: celsius.filter(|t| (1.0..125.0).contains(t)),
            });
            for (i, (h, _)) in g.fans.iter().enumerate() {
                let state = |units| {
                    let mut v = 0;
                    (unsafe { (self.fan_state)(*h, units, &mut v) } == 0 && v >= 0).then_some(v as f32)
                };
                let mut c: Box<Config> = Box::new(unsafe { std::mem::zeroed() });
                c.size = size_of::<Config>() as u32;
                let mode = match unsafe { (self.fan_config)(*h, &mut *c) } {
                    0 if c.mode == MODE_DEFAULT => Mode::Firmware,
                    0 => Mode::Software,
                    _ => Mode::Unknown,
                };
                s.fans.push(Fan {
                    id: format!("igcl{n}/{i}"),
                    name: format!("GPU Fan {}", i + 1),
                    rpm: state(RPM),
                    mode,
                    duty: if mode == Mode::Software { state(PERCENT) } else { None },
                });
            }
        }
    }
}

fn check(code: u32, what: &str) -> Res<()> {
    match code {
        0 => Ok(()),
        0x4000_0006 => Err(format!("{what}: needs administrator rights")),
        _ => Err(format!("{what} failed with code {code:#X}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_header() {
        assert_eq!(size_of::<InitArgs>(), 36);
        assert_eq!(size_of::<Speed>(), 16);
        assert_eq!(size_of::<TempSpeed>(), 28);
        assert_eq!(size_of::<Table>(), 12 + 28 * PAIRS);
        assert_eq!(size_of::<FanProps>(), 24);
        assert_eq!(size_of::<TempProps>(), 24);
        let t = flat(40);
        assert!(t.table[0].temperature < t.table[1].temperature && t.table[1].speed.speed == 40);
    }
}
