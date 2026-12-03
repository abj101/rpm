//! NVIDIA GPU temperature and fans through the driver's own nvml.dll, read-only.

use super::{Fan, Mode, Res, Snapshot, Temp};
use std::ffi::{CStr, c_char, c_void};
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
type GetRpm = unsafe extern "C" fn(Dev, *mut FanSpeedInfo) -> i32;

#[repr(C)]
struct FanSpeedInfo {
    version: u32,
    fan: u32,
    speed: u32,
}
const FAN_SPEED_V1: u32 = size_of::<FanSpeedInfo>() as u32 | 1 << 24;

struct Gpu {
    dev: Dev,
    name: String,
    fans: u32,
}

pub struct Nvml {
    gpus: Vec<Gpu>,
    temperature: GetU32At,
    target: GetU32At,
    policy: GetU32At,
    /// Missing on older drivers.
    rpm: Option<GetRpm>,
}

/// SAFETY: `T` must be the function pointer type that nvml.h declares for `name`.
unsafe fn sym<T: Copy>(lib: HMODULE, name: &CStr) -> Res<T> {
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
                gpus.push(Gpu { dev, name: CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned(), fans });
            }
            Ok(Self {
                gpus,
                temperature: sym(lib, c"nvmlDeviceGetTemperature")?,
                target: sym(lib, c"nvmlDeviceGetTargetFanSpeed")?,
                policy: sym(lib, c"nvmlDeviceGetFanControlPolicy_v2")?,
                rpm: sym(lib, c"nvmlDeviceGetFanSpeedRPM").ok(),
            })
        }
    }

    pub fn read(&self, s: &mut Snapshot) {
        for (g, gpu) in self.gpus.iter().enumerate() {
            let get = |f: GetU32At, i: u32| {
                let mut v = 0;
                (unsafe { f(gpu.dev, i, &mut v) } == 0).then_some(v)
            };
            s.temps.push(Temp {
                id: format!("nvml{g}"),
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

fn check(code: i32, what: &str) -> Res<()> {
    if code == 0 { Ok(()) } else { Err(format!("{what} failed with code {code}")) }
}
