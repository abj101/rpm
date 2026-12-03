//! Windows integration. T12 adds tray, autostart and power events.

use windows::Win32::{
    Foundation::CloseHandle,
    System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    },
};

/// Programs that write to fans. Compared with the start of the lower-case executable name.
const FAN_APPS: [&str; 6] = ["msiafterburner", "fancontrol", "speedfan", "argusmonitor", "gcc.exe", "siv.exe"];

/// The first running program that would fight over the fans.
pub fn conflict() -> Result<Option<String>, String> {
    Ok(processes()?.into_iter().find(|p| is_fan_app(p)))
}

fn is_fan_app(exe: &str) -> bool {
    let exe = exe.to_lowercase();
    FAN_APPS.iter().any(|a| exe.starts_with(a))
}

fn processes() -> Result<Vec<String>, String> {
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
    fn finds_processes_and_fan_apps() {
        assert!(processes().unwrap().iter().any(|p| p.to_lowercase().starts_with("rpm")));
        assert!(is_fan_app("FanControl.exe") && is_fan_app("FanControl.Service.exe"));
        assert!(!is_fan_app("explorer.exe"));
    }
}
