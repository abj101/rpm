//! PawnIO driver access through device I/O control, and the bus locks shared with other monitoring tools.

use super::Res;
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0},
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, OPEN_EXISTING,
        },
        System::{
            IO::DeviceIoControl,
            Threading::{CreateMutexW, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject},
        },
    },
    core::{PCWSTR, w},
};

const fn ctl(function: u32) -> u32 {
    (41394 << 16) | (function << 2)
}
const LOAD: u32 = ctl(0x821);
const EXECUTE: u32 = ctl(0x841);
const NAME_LEN: usize = 32;

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// One open driver handle running one signed module.
pub struct Module(Handle);

impl Module {
    pub fn load(blob: &[u8]) -> Res<Self> {
        let h = unsafe {
            CreateFileW(
                w!(r"\\?\GLOBALROOT\Device\PawnIO"),
                (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|e| match e.code().0 as u32 & 0xFFFF {
            5 => "needs administrator rights".to_string(),
            2 | 3 => "PawnIO driver is not installed (pawnio.eu)".to_string(),
            _ => format!("cannot open PawnIO: {e}"),
        })?;
        let h = Handle(h);
        unsafe { DeviceIoControl(h.0, LOAD, Some(blob.as_ptr().cast()), blob.len() as u32, None, 0, None, None) }
            .map_err(|e| format!("PawnIO refused the module: {e}"))?;
        Ok(Self(h))
    }

    pub fn call<const OUT: usize>(&self, name: &str, args: &[u64]) -> Res<[u64; OUT]> {
        assert!(name.len() < NAME_LEN);
        let mut input = name.as_bytes().to_vec();
        input.resize(NAME_LEN, 0);
        args.iter().for_each(|a| input.extend_from_slice(&a.to_le_bytes()));
        let mut out = [0u64; OUT];
        let size = size_of_val(&out) as u32;
        let mut got = 0;
        unsafe {
            DeviceIoControl(
                self.0.0,
                EXECUTE,
                Some(input.as_ptr().cast()),
                input.len() as u32,
                Some(out.as_mut_ptr().cast()),
                size,
                Some(&mut got),
                None,
            )
        }
        .map_err(|e| format!("{name}: {e}"))?;
        if got == size { Ok(out) } else { Err(format!("{name}: short reply")) }
    }
}

/// Named lock that HWiNFO, Fan Control and LibreHardwareMonitor also honour.
pub struct BusLock(Handle);

pub const ISA: PCWSTR = w!(r"Global\Access_ISABUS.HTP.Method");
pub const PCI: PCWSTR = w!(r"Global\Access_PCI");

impl BusLock {
    pub fn new(name: PCWSTR) -> Res<Self> {
        unsafe { CreateMutexW(None, false, name).or_else(|_| OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name)) }
            .map(|h| Self(Handle(h)))
            .map_err(|e| format!("bus lock: {e}"))
    }

    pub fn lock(&self) -> Res<Guard<'_>> {
        match unsafe { WaitForSingleObject(self.0.0, 200) } {
            // Abandoned: the previous owner died, the lock is ours.
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Guard(self)),
            _ => Err("bus is busy".into()),
        }
    }
}

pub struct Guard<'a>(&'a BusLock);

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        let _ = unsafe { ReleaseMutex(self.0.0.0) };
    }
}
