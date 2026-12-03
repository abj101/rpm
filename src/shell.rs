//! Windows integration: the data folder, administrator rights, start with Windows, the tray icon,
//! and which programs run.

use std::{
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HLOCAL, HWND, LocalFree},
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
                SetNamedSecurityInfoW,
            },
            DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
            OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
            },
            Threading::CREATE_NO_WINDOW,
        },
        UI::{
            Shell::{
                IsUserAnAdmin, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
                Shell_NotifyIconW, ShellExecuteW,
            },
            WindowsAndMessaging::{CreateIcon, HICON, SW_SHOWNORMAL},
        },
    },
    core::{BOOL, HSTRING, w},
};

const TASK: &str = "rpm";

/// Where settings are kept. Only administrators may change it, because an elevated program trusts it.
pub fn data_dir() -> Result<PathBuf, String> {
    let dir = PathBuf::from(std::env::var_os("ProgramData").ok_or("ProgramData is not set")?).join("rpm");
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // Set every time: another user may have made the folder first.
    let ok = unsafe { only_admins_write(&dir) };
    ok.map_err(|e| format!("cannot protect {}: {e}", dir.display()))?;
    Ok(dir)
}

unsafe fn only_admins_write(dir: &Path) -> windows::core::Result<()> {
    // Owner: administrators. Full control for them and the system, read for users, nothing inherited.
    let sddl = w!("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)");
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SDDL_REVISION_1, &mut sd, None)?;
        let (mut owner, mut dacl) = (PSID::default(), std::ptr::null_mut());
        let (mut present, mut default) = (BOOL(0), BOOL(0));
        let mut set = || {
            GetSecurityDescriptorOwner(sd, &mut owner, &mut default)?;
            GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut default)?;
            SetNamedSecurityInfoW(
                &HSTRING::from(dir),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                Some(owner),
                None,
                Some(dacl),
                None,
            )
            .ok()
        };
        let r = set();
        LocalFree(Some(HLOCAL(sd.0)));
        r
    }
}

pub fn elevated() -> bool {
    unsafe { IsUserAnAdmin() }.as_bool()
}

/// Starts rpm again as administrator. Windows asks the user. False if they refused.
pub fn elevate(args: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let r = unsafe {
        ShellExecuteW(None, w!("runas"), &HSTRING::from(exe.as_path()), &HSTRING::from(args), None, SW_SHOWNORMAL)
    };
    r.0 as usize > 32
}

fn schtasks(args: &[&str]) -> Result<(), String> {
    let exe = PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot is not set")?);
    let out = Command::new(exe.join(r"System32\schtasks.exe"))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().into()) }
}

pub fn autostart() -> bool {
    schtasks(&["/Query", "/TN", TASK]).is_ok()
}

/// Starts rpm in the tray at logon, as administrator and without a question. That makes the program file a
/// target, so the task runs a copy in Program Files, which only administrators can change.
pub fn set_autostart(on: bool, dir: &Path) -> Result<(), String> {
    if !on {
        return schtasks(&["/Delete", "/TN", TASK, "/F"]);
    }
    let err = |e: std::io::Error| e.to_string();
    let home = PathBuf::from(std::env::var_os("ProgramFiles").ok_or("ProgramFiles is not set")?).join("rpm");
    let exe = home.join("rpm.exe");
    let me = std::env::current_exe().map_err(err)?;
    if fs::canonicalize(&exe).ok() != fs::canonicalize(&me).ok() {
        fs::create_dir_all(&home).map_err(err)?;
        fs::copy(&me, &exe).map_err(err)?;
    }
    let xml = dir.join("task.xml");
    let utf16: Vec<u8> = format!("\u{feff}{}", task(&exe)).encode_utf16().flat_map(u16::to_le_bytes).collect();
    fs::write(&xml, utf16).map_err(err)?;
    let r = schtasks(&["/Create", "/TN", TASK, "/XML", &xml.to_string_lossy(), "/F"]);
    let _ = fs::remove_file(&xml);
    r
}

/// The XML form, because the command line cannot say "also on battery" and "no time limit".
fn task(exe: &Path) -> String {
    let exe = exe.to_string_lossy().replace('&', "&amp;").replace('<', "&lt;");
    let user = std::env::var("USERDOMAIN").unwrap_or_default() + "\\" + &std::env::var("USERNAME").unwrap_or_default();
    let user = user.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<Triggers><LogonTrigger><UserId>{user}</UserId></LogonTrigger></Triggers>
<Principals><Principal id="a"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>5</Priority></Settings>
<Actions Context="a"><Exec><Command>{exe}</Command><Arguments>--tray</Arguments></Exec></Actions>
</Task>"#
    )
}

/// The icon next to the clock. Dropping it removes it.
pub struct Tray {
    data: NOTIFYICONDATAW,
    tip: String,
}

impl Tray {
    /// Clicks arrive at `hwnd` as `message`, with the mouse message in `lparam`.
    pub fn new(hwnd: HWND, message: u32, tip: &str) -> Self {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: message,
            hIcon: icon(),
            ..Default::default()
        };
        put(&mut data.szTip, tip);
        let t = Self { data, tip: tip.into() };
        t.show();
        t
    }

    /// Again after Explorer restarted.
    pub fn show(&self) {
        // Fails while Explorer is still starting. It then announces itself, and this runs again.
        let _ = unsafe { Shell_NotifyIconW(NIM_ADD, &self.data) };
    }

    pub fn tip(&mut self, tip: &str) {
        if self.tip != tip {
            self.tip = tip.into();
            put(&mut self.data.szTip, tip);
            let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data) };
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data) };
    }
}

/// Copies as much of `text` as fits, and ends it with a 0.
fn put(to: &mut [u16], text: &str) {
    to.fill(0);
    let room = to.len() - 1;
    to[..room].iter_mut().zip(text.encode_utf16()).for_each(|(t, c)| *t = c);
}

/// A four-blade fan, black on white, 16x16.
pub fn icon() -> HICON {
    const ROWS: [u16; 16] = [
        0b0000011111100000,
        0b0001100000011000,
        0b0010001111000100,
        0b0100011111000010,
        0b0100011110000010,
        0b1000011100110001,
        0b1011001101111001,
        0b1011111111111101,
        0b1011111111111101,
        0b1001111011001101,
        0b1000110011100001,
        0b0100000111100010,
        0b0100001111100010,
        0b0010001111000100,
        0b0001100000011000,
        0b0000011111100000,
    ];
    // White inside the ring, see-through outside it.
    let mask = ROWS.map(|r| !(u16::MAX >> r.leading_zeros() & u16::MAX << r.trailing_zeros()));
    let color = std::array::from_fn::<u16, 16, _>(|i| !ROWS[i] & !mask[i]);
    let bytes = |rows: [u16; 16]| rows.map(u16::to_be_bytes).concat();
    let (mask, color) = (bytes(mask), bytes(color));
    unsafe { CreateIcon(None, 16, 16, 1, 1, mask.as_ptr(), color.as_ptr()) }.unwrap_or_default()
}

/// Programs that write to fans. Compared with the start of the lower-case executable name.
const FAN_APPS: [&str; 6] = ["msiafterburner", "fancontrol", "speedfan", "argusmonitor", "gcc.exe", "siv.exe"];

/// The first running program that would fight over the fans.
pub fn conflict() -> Result<Option<String>, String> {
    Ok(rival(&processes()?))
}

/// The same for a list of processes.
pub fn rival(running: &[String]) -> Option<String> {
    running.iter().find(|p| is_fan_app(p)).cloned()
}

fn is_fan_app(exe: &str) -> bool {
    let exe = exe.to_lowercase();
    FAN_APPS.iter().any(|a| exe.starts_with(a))
}

/// Executable names of everything that runs.
pub fn processes() -> Result<Vec<String>, String> {
    let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut names = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).map_err(|e| format!("process list: {e}"))?;
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            names.push(String::from_utf16_lossy(&e.szExeFile[..len]));
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    // An empty list would read as "no conflict", so treat it as a failure.
    if names.is_empty() { Err("process list is empty".into()) } else { Ok(names) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_tray_tips_are_cut() {
        let mut b = [7u16; 4];
        put(&mut b, "abcdef");
        assert_eq!(b, [97, 98, 99, 0]);
        put(&mut b, "a");
        assert_eq!(b, [97, 0, 0, 0]);
    }

    #[test]
    fn finds_processes_and_fan_apps() {
        assert!(processes().unwrap().iter().any(|p| p.to_lowercase().starts_with("rpm")));
        assert!(is_fan_app("FanControl.exe") && is_fan_app("FanControl.Service.exe"));
        assert!(!is_fan_app("explorer.exe"));
    }
}
