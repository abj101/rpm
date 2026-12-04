//! T14 (docs/PLAN.md): the real calibration without the window, for a first run that logs everything.
//! Run as administrator. A file called `stop` in the folder stops it. After a good run it waits for a file
//! called `use` or `discard`; `use` saves the result just like the button. Then rpm starts as usual.
//! Delete this file once calibration has proved itself on real PCs.

use crate::{
    app::{App, Calibration},
    audio,
    calibrate::Report,
    config::Config,
    hw::Snapshot,
    shell,
};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM},
        System::Threading::CreateMutexW,
        UI::WindowsAndMessaging::{FindWindowW, PostMessageW, SendMessageW, WM_DESTROY, WM_ENDSESSION},
    },
    core::w,
};

/// How long the result waits for an answer.
const ANSWER: Duration = Duration::from_secs(3600);

pub fn run(dir: &str) -> i32 {
    let dir = Path::new(dir);
    let Ok(mut log) = fs::create_dir_all(dir).and_then(|()| File::create(dir.join("log.txt"))) else { return 3 };
    for old in ["stop", "use", "discard"] {
        let _ = fs::remove_file(dir.join(old));
    }
    let result = take_over().and_then(|one| {
        let r = calibrate(dir, &mut log);
        let _ = unsafe { CloseHandle(one) };
        r
    });
    let _ = writeln!(log, "RESULT: {result:?}");
    if result.is_ok() || shell::elevated() {
        let _ = std::env::current_exe().map(|exe| Command::new(exe).spawn());
    }
    i32::from(result.is_err())
}

/// Ends a running rpm, fans first, and takes its place.
pub fn take_over() -> Result<HANDLE, String> {
    if !shell::elevated() {
        return Err("needs administrator rights".into());
    }
    unsafe {
        if let Ok(w) = FindWindowW(w!("rpm"), None) {
            SendMessageW(w, WM_ENDSESSION, Some(WPARAM(1)), Some(LPARAM(0)));
            PostMessageW(Some(w), WM_DESTROY, WPARAM(0), LPARAM(0)).map_err(|e| e.to_string())?;
        }
        for _ in 0..20 {
            let one = CreateMutexW(None, false, w!(r"Global\rpm-fan-control"));
            let taken = GetLastError() == ERROR_ALREADY_EXISTS;
            match one {
                Ok(h) if !taken => {
                    // Its watchdog may still be looking after the fans.
                    sleep(Duration::from_secs(3));
                    return Ok(h);
                }
                Ok(h) => drop(CloseHandle(h)),
                Err(_) => {}
            }
            sleep(Duration::from_millis(500));
        }
    }
    Err("rpm is still running".into())
}

fn calibrate(dir: &Path, log: &mut File) -> Result<(), String> {
    let data = shell::data_dir()?;
    let cfg = Config::load(&data.join("config.toml")).unwrap_or_default();
    let mic = audio::list()?.into_iter().find(|m| m.refuse.is_none());
    let mut say = |s: String| {
        let _ = writeln!(log, "{s}");
    };
    say(format!("mic: {mic:?}"));
    let app = App::start(cfg, None, Some(data.join("held.txt")));
    for _ in 0..8 {
        sleep(Duration::from_secs(1));
        let s = app.shared();
        say(format!("before\t{}\t{:?}", line(&s.status.snapshot), s.status.alerts));
    }
    app.calibrate(mic.map(|m| m.id));
    let t0 = Instant::now();
    let mut started = false;
    let report = loop {
        sleep(Duration::from_secs(1));
        if dir.join("stop").exists() {
            app.stop_calibration();
        }
        let s = app.shared();
        let now = t0.elapsed().as_secs();
        match s.calibration {
            Some(Calibration::Running(p)) => {
                started = true;
                let level = p.level.map_or("-".into(), |l| format!("{l:.1}"));
                let done = p.done * 100.0;
                say(format!("{now}\t{done:.0}%\t{}\t{}\t{level} dB\t{}", p.step, p.text, line(&s.status.snapshot)));
            }
            Some(Calibration::Done(r)) => break r,
            Some(Calibration::Failed(e)) => {
                after(&app, &mut say);
                return Err(e);
            }
            None if started || now > 30 => {
                after(&app, &mut say);
                return Err("stopped".into());
            }
            None => {}
        }
    };
    after(&app, &mut say);
    write(dir, &report)?;
    say(format!("DONE after {} s, waiting for `use` or `discard`", t0.elapsed().as_secs()));
    let t0 = Instant::now();
    while t0.elapsed() < ANSWER && !dir.join("discard").exists() {
        if dir.join("use").exists() {
            report.save(&data)?;
            say("saved".into());
            break;
        }
        sleep(Duration::from_secs(1));
    }
    Ok(())
}

/// The fans should be back with the firmware.
fn after(app: &App, say: &mut impl FnMut(String)) {
    for _ in 0..10 {
        sleep(Duration::from_secs(1));
        let s = app.shared();
        say(format!("after\t{}\t{:?}", line(&s.status.snapshot), s.status.alerts));
    }
}

fn write(dir: &Path, r: &Report) -> Result<(), String> {
    r.save(dir)?;
    let text = format!("{:#?}\n{:#?}\npredicted and measured [cpu, gpu]: {:?}\n", r.notes, r.rows, r.check);
    fs::write(dir.join("report.txt"), text).map_err(|e| e.to_string())
}

pub fn line(s: &Snapshot) -> String {
    let n = |v: Option<f32>| v.map_or("-".into(), |v| format!("{v:.0}"));
    let temps = s.temps.iter().map(|t| format!("{}={}", t.id, n(t.celsius)));
    let fans = s.fans.iter().map(|f| format!("{}={}rpm/{}%/{:?}", f.id, n(f.rpm), n(f.duty), f.mode));
    let all: Vec<String> = temps.chain(fans).collect();
    format!("{} W={}+{}", all.join(" "), n(s.cpu_watts), n(s.gpu_watts))
}
