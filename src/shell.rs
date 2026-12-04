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
            LibraryLoader::GetModuleHandleW,
            Threading::CREATE_NO_WINDOW,
        },
        UI::{
            Shell::{
                IsUserAnAdmin, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
                Shell_NotifyIconW, ShellExecuteW,
            },
            WindowsAndMessaging::{
                GetSystemMetrics, HICON, IMAGE_ICON, LR_SHARED, LoadImageW, SM_CXSMICON, SW_SHOWNORMAL,
                SYSTEM_METRICS_INDEX,
            },
        },
    },
    core::{BOOL, HSTRING, PCWSTR, w},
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

fn schtasks(args: &[&str]) -> Result<String, String> {
    let exe = PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot is not set")?);
    let out = Command::new(exe.join(r"System32\schtasks.exe"))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .map_err(|e| e.to_string())?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if out.status.success() { Ok(text(&out.stdout)) } else { Err(text(&out.stderr)) }
}

/// How rpm starts with Windows. Kept only in the task itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Startup {
    pub on: bool,
    /// In the tray, without a window.
    pub hidden: bool,
    /// Seconds after signing in.
    pub delay: u32,
}

impl Default for Startup {
    fn default() -> Self {
        Self { on: false, hidden: true, delay: 0 }
    }
}

pub fn startup() -> Startup {
    schtasks(&["/Query", "/TN", TASK, "/XML"]).map_or(Startup::default(), |xml| read_task(&xml))
}

fn read_task(xml: &str) -> Startup {
    let delay = xml.split_once("<Delay>PT").and_then(|(_, t)| t.split_once("S</Delay>"));
    Startup {
        on: true,
        hidden: xml.contains("<Arguments>--tray<"),
        delay: delay.and_then(|(n, _)| n.parse().ok()).unwrap_or(0),
    }
}

/// Starts rpm at logon, as administrator and without a question. That makes the program file a
/// target, so the task runs a copy in Program Files, which only administrators can change.
pub fn set_startup(s: Startup, dir: &Path) -> Result<(), String> {
    if !s.on {
        return schtasks(&["/Delete", "/TN", TASK, "/F"]).map(drop);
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
    let utf16: Vec<u8> = format!("\u{feff}{}", task(&exe, s)).encode_utf16().flat_map(u16::to_le_bytes).collect();
    fs::write(&xml, utf16).map_err(err)?;
    let r = schtasks(&["/Create", "/TN", TASK, "/XML", &xml.to_string_lossy(), "/F"]);
    let _ = fs::remove_file(&xml);
    r.map(drop)
}

/// The XML form, because the command line cannot say "also on battery" and "no time limit".
fn task(exe: &Path, s: Startup) -> String {
    let exe = exe.to_string_lossy().replace('&', "&amp;").replace('<', "&lt;");
    let user = std::env::var("USERDOMAIN").unwrap_or_default() + "\\" + &std::env::var("USERNAME").unwrap_or_default();
    let user = user.replace('&', "&amp;").replace('<', "&lt;");
    let delay = s.delay;
    let args = if s.hidden { "<Arguments>--tray</Arguments>" } else { "" };
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<Triggers><LogonTrigger><UserId>{user}</UserId><Delay>PT{delay}S</Delay></LogonTrigger></Triggers>
<Principals><Principal id="a"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>5</Priority></Settings>
<Actions Context="a"><Exec><Command>{exe}</Command>{args}</Exec></Actions>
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
            hIcon: icon(SM_CXSMICON),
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

/// The icon in the exe, in the size `SM_CXICON` or `SM_CXSMICON`. Windows 11 shows an icon without an alpha channel,
/// as `CreateIcon` makes them, as an empty place in the taskbar.
pub fn icon(size: SYSTEM_METRICS_INDEX) -> HICON {
    unsafe {
        let exe = GetModuleHandleW(None).ok().map(Into::into);
        let n = GetSystemMetrics(size);
        LoadImageW(exe, PCWSTR(std::ptr::without_provenance(1)), IMAGE_ICON, n, n, LR_SHARED)
            .map_or_else(|_| HICON::default(), |h| HICON(h.0))
    }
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
    fn exe_has_an_icon() {
        assert!(!icon(SM_CXSMICON).is_invalid());
    }

    #[test]
    fn startup_is_read_back_from_the_task() {
        for s in [(true, 0), (true, 30), (false, 120)] {
            let s = Startup { on: true, hidden: s.0, delay: s.1 };
            assert_eq!(read_task(&task(Path::new("C:/a & b/rpm.exe"), s)), s);
        }
    }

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
