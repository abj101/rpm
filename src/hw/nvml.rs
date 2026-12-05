//! NVIDIA GPU temperature and fans through the driver's own nvml.dll.

use super::{Fan, Mode, Res, Snapshot, Temp};
use crate::limits;
use std::{
    ffi::{CStr, c_char, c_void},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows::{
    Win32::{
        Foundation::HMODULE,
        System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    },
    core::{PCSTR, w},
};

type Dev = *mut c_void;
type GetU32 = unsafe extern "C" fn(Dev, *mut u32) -> i32;
type GetU32At = unsafe extern "C" fn(Dev, u32, *mut u32) -> i32;
type SetAt = unsafe extern "C" fn(Dev, u32, u32) -> i32;
type Auto = unsafe extern "C" fn(Dev, u32) -> i32;
type Range = unsafe extern "C" fn(Dev, *mut u32, *mut u32) -> i32;
type GetRpm = unsafe extern "C" fn(Dev, *mut FanSpeedInfo) -> i32;

/// Device, what to sample, newer than this, type of the values, size of the buffer, buffer.
type GetSamples = unsafe extern "C" fn(Dev, i32, u64, *mut i32, *mut u32, *mut Sample) -> i32;

/// `value` is a union of 8 bytes. Power is an `unsigned int` in its first half.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Sample {
    /// Microseconds since 1970.
    time: u64,
    value: [u32; 2],
}
const TOTAL_POWER_SAMPLES: i32 = 0;
/// Power is averaged over this long.
const POWER_WINDOW: Duration = Duration::from_secs(1);

#[repr(C)]
struct FanSpeedInfo {
    version: u32,
    fan: u32,
    speed: u32,
}
/// `NVML_TEMPERATURE_THRESHOLD_GPU_MAX`: above this the card lowers its clocks.
const THRESHOLD_GPU_MAX: u32 = 3;
const FAN_SPEED_V1: u32 = size_of::<FanSpeedInfo>() as u32 | 1 << 24;

struct Gpu {
    dev: Dev,
    name: String,
    fans: u32,
    limit: f32,
}

pub struct Nvml {
    gpus: Vec<Gpu>,
    temperature: GetU32At,
    target: GetU32At,
    policy: GetU32At,
    /// Missing on older drivers.
    rpm: Option<GetRpm>,
    /// Milliwatts. Missing on some cards.
    power: Option<GetU32>,
    /// The only way to read the power on some drivers, seen with 610.88 and an RTX 4060.
    samples: Option<GetSamples>,
    /// All three or nothing: a fan we cannot hand back must never be taken.
    write: Option<(SetAt, Auto, Range)>,
}

/// SAFETY: `T` must be the function pointer type that nvml.h declares for `name`.
pub(super) unsafe fn sym<T: Copy>(lib: HMODULE, name: &CStr) -> Res<T> {
    const { assert!(size_of::<T>() == size_of::<usize>()) };
    unsafe { GetProcAddress(lib, PCSTR(name.as_ptr().cast())) }
        .map(|f| unsafe { std::mem::transmute_copy(&f) })
        .ok_or_else(|| format!("driver has no {}", name.to_string_lossy()))
}

impl Nvml {
    // The library stays loaded for the life of the process, so nothing is freed.
    pub fn open() -> Res<Self> {
        unsafe {
            let lib = LoadLibraryExW(w!("nvml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|_| "no NVIDIA driver".to_string())?;
            let init: unsafe extern "C" fn() -> i32 = sym(lib, c"nvmlInit_v2")?;
            let count: unsafe extern "C" fn(*mut u32) -> i32 = sym(lib, c"nvmlDeviceGetCount_v2")?;
            let handle: unsafe extern "C" fn(u32, *mut Dev) -> i32 = sym(lib, c"nvmlDeviceGetHandleByIndex_v2")?;
            let get_name: unsafe extern "C" fn(Dev, *mut c_char, u32) -> i32 = sym(lib, c"nvmlDeviceGetName")?;
            let num_fans: GetU32 = sym(lib, c"nvmlDeviceGetNumFans")?;
            let threshold: Option<GetU32At> = sym(lib, c"nvmlDeviceGetTemperatureThreshold").ok();
            check(init(), "nvmlInit")?;
            let mut n = 0;
            check(count(&mut n), "nvmlDeviceGetCount")?;
            let mut gpus = Vec::new();
            for i in 0..n {
                let mut dev = std::ptr::null_mut();
                check(handle(i, &mut dev), "nvmlDeviceGetHandleByIndex")?;
                let mut buf = [0 as c_char; 96];
                check(get_name(dev, buf.as_mut_ptr(), 95), "nvmlDeviceGetName")?;
                let mut fans = 0;
                if num_fans(dev, &mut fans) != 0 {
                    fans = 0; // passively cooled
                }
                let name = CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned();
                let mut t = 0;
                let own = threshold.is_some_and(|f| f(dev, THRESHOLD_GPU_MAX, &mut t) == 0).then_some(t as f32);
                gpus.push(Gpu { dev, limit: limits::gpu(&name, own), name, fans });
            }
            Ok(Self {
                gpus,
                temperature: sym(lib, c"nvmlDeviceGetTemperature")?,
                target: sym(lib, c"nvmlDeviceGetTargetFanSpeed")?,
                policy: sym(lib, c"nvmlDeviceGetFanControlPolicy_v2")?,
                rpm: sym(lib, c"nvmlDeviceGetFanSpeedRPM").ok(),
                power: sym(lib, c"nvmlDeviceGetPowerUsage").ok(),
                samples: sym(lib, c"nvmlDeviceGetSamples").ok(),
                write: sym(lib, c"nvmlDeviceSetFanSpeed_v2")
                    .and_then(|set| Ok((set, sym(lib, c"nvmlDeviceSetDefaultFanSpeed_v2")?)))
                    .and_then(|(set, auto)| Ok((set, auto, sym(lib, c"nvmlDeviceGetMinMaxFanSpeed")?)))
                    .ok(),
            })
        }
    }

    /// Lowest and highest duty the card accepts.
    pub fn range(&self, gpu: usize) -> Res<(u32, u32)> {
        let (dev, (_, _, range)) = self.writable(gpu, 0)?;
        let (mut min, mut max) = (0, 0);
        check(unsafe { range(dev, &mut min, &mut max) }, "nvmlDeviceGetMinMaxFanSpeed")?;
        Ok((min, max))
    }

    /// Takes the fan away from the card. From here on the caller must watch the temperature.
    pub fn set(&self, gpu: usize, fan: u32, percent: f32) -> Res<()> {
        let level = level(percent, self.range(gpu)?)?;
        let (dev, (set, _, _)) = self.writable(gpu, fan)?;
        check(unsafe { set(dev, fan, level) }, "nvmlDeviceSetFanSpeed")
    }

    /// Gives the fan back to the card, which may then stop it.
    pub fn auto(&self, gpu: usize, fan: u32) -> Res<()> {
        let (dev, (_, auto, _)) = self.writable(gpu, fan)?;
        check(unsafe { auto(dev, fan) }, "nvmlDeviceSetDefaultFanSpeed")
    }

    fn writable(&self, gpu: usize, fan: u32) -> Res<(Dev, (SetAt, Auto, Range))> {
        let g = self.gpus.get(gpu).filter(|g| fan < g.fans).ok_or("no such GPU fan")?;
        Ok((g.dev, self.write.ok_or("this driver cannot control fans")?))
    }

    fn watts(&self, dev: Dev) -> Option<f32> {
        let mut mw = 0;
        if self.power.is_some_and(|f| unsafe { f(dev, &mut mw) } == 0) {
            return Some(mw as f32 / 1000.0);
        }
        let since = (SystemTime::now() - POWER_WINDOW).duration_since(UNIX_EPOCH).ok()?.as_micros() as u64;
        let mut buf = [Sample::default(); 256];
        let (mut kind, mut n) = (0, buf.len() as u32);
        // SAFETY: the driver writes at most `n` samples.
        let code = unsafe { self.samples?(dev, TOTAL_POWER_SAMPLES, since, &mut kind, &mut n, buf.as_mut_ptr()) };
        let got = buf.get(..n as usize).filter(|b| code == 0 && !b.is_empty())?;
        Some(got.iter().map(|s| s.value[0] as f32 / 1000.0).sum::<f32>() / got.len() as f32)
    }

    pub fn read(&self, s: &mut Snapshot) {
        s.gpu_limit = s.gpu_limit.or(self.gpus.first().map(|g| g.limit));
        for (g, gpu) in self.gpus.iter().enumerate() {
            let get = |f: GetU32At, i: u32| {
                let mut v = 0;
                (unsafe { f(gpu.dev, i, &mut v) } == 0).then_some(v)
            };
            s.gpu_watts = s.gpu_watts.or_else(|| self.watts(gpu.dev));
            s.temps.push(Temp {
                id: super::next_gpu(s),
                name: gpu.name.clone(),
                celsius: get(self.temperature, 0).filter(|t| (1..125).contains(t)).map(|t| t as f32),
            });
            for i in 0..gpu.fans {
                let rpm = self.rpm.and_then(|f| {
                    let mut v = FanSpeedInfo { version: FAN_SPEED_V1, fan: i, speed: 0 };
                    (unsafe { f(gpu.dev, &mut v) } == 0).then_some(v.speed as f32)
                });
                let mode = match get(self.policy, i) {
                    Some(0) => Mode::Firmware,
                    Some(1) => Mode::Software,
                    _ => Mode::Unknown,
                };
                s.fans.push(Fan {
                    id: format!("nvml{g}/{i}"),
                    name: format!("GPU Fan {}", i + 1),
                    rpm,
                    mode,
                    duty: if mode == Mode::Software { get(self.target, i).map(|d| d as f32) } else { None },
                });
            }
        }
    }
}

fn level(percent: f32, (min, max): (u32, u32)) -> Res<u32> {
    // False for NaN as well.
    if percent >= min as f32 && percent <= max as f32 {
        Ok(percent.round() as u32)
    } else {
        Err(format!("the card accepts {min}-{max}%, not {percent}%"))
    }
}

fn check(code: i32, what: &str) -> Res<()> {
    match code {
        0 => Ok(()),
        3 => Err(format!("{what}: not supported by this card")),
        4 => Err(format!("{what}: needs administrator rights")),
        _ => Err(format!("{what} failed with code {code}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads only: `cargo test reads_gpu_power -- --ignored --nocapture`
    #[test]
    #[ignore = "needs an NVIDIA card"]
    fn reads_gpu_power() {
        let n = Nvml::open().unwrap();
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(500));
            let mut s = Snapshot::default();
            n.read(&mut s);
            println!("{:?} W at {:?} C, limit {:?} C", s.gpu_watts, s.temps[0].celsius, s.gpu_limit);
        }
    }

    #[test]
    fn level_stays_in_the_cards_range() {
        assert_eq!(level(30.0, (30, 100)), Ok(30));
        assert_eq!(level(44.6, (30, 100)), Ok(45));
        for bad in [0.0, 29.9, 100.1, f32::NAN] {
            assert!(level(bad, (30, 100)).is_err());
        }
    }
}
