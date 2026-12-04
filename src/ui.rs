//! The main window: a borderless popup that shows `view::View`. Win32 only moves input in and the canvas out.

mod air;
mod draw;
mod font;
mod scene;
mod view;

use crate::{
    app::App,
    config::Config,
    model::Model,
    monitor::{self, Heard},
    rig::Rig,
    shell,
};
use draw::Canvas;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::mpsc::Receiver,
    time::Instant,
};
use view::{Action, HEIGHT, Input, Key, View, WIDTH};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, PCWSTR, w},
};

const TIMER: usize = 1;
/// Turning fans and live sound, only while the window is visible.
const ANIMATION: usize = 2;
const FRAME_MS: u32 = 33;
/// A click on the tray icon.
const TRAY: u32 = WM_APP;
/// Sent by a second rpm, which then ends: show the window.
const SHOW: u32 = WM_APP + 1;

// Tray menu commands. Profiles count up from PROFILES.
const OPEN: usize = 1;
const PAUSE: usize = 2;
const QUIT: usize = 3;
const PROFILES: usize = 100;

/// Everything the window owns. Lives in a `RefCell` behind GWLP_USERDATA. Never hold a borrow across
/// a call that can send a message to the window (the move loop, DestroyWindow): it re-enters `wndproc`.
struct Ui {
    view: View,
    /// `None` after the window is closed, so that the fans are given back.
    app: Option<App>,
    /// The data folder. `None` in the simulator, which never writes a file.
    dir: Option<PathBuf>,
    tray: Option<shell::Tray>,
    /// Explorer sends this when it has (re)started and lost all tray icons.
    taskbar: u32,
    /// Scale the window has now.
    scale: i32,
    /// Last canvas, to repaint only on change.
    shown: Option<Canvas>,
    /// `shown` is what the view looks like now.
    fresh: bool,
    /// Switched on by the user. Dropping it switches the microphone off.
    mic: Option<Receiver<Heard>>,
    /// Windows is set to show animations.
    motion: bool,
    last_frame: Instant,
    /// The user chose Pause, so a resume after sleep must not undo it.
    user_paused: bool,
    /// The animation timer runs. It is started and stopped only when that changes.
    animating: bool,
}

/// A window class of its own for the simulator, so that it can run next to the real one.
fn class_of(sim: bool) -> PCWSTR {
    if sim { w!("rpm-sim") } else { w!("rpm") }
}

/// Runs until the user quits. `sim` runs on a simulated PC and writes no file. `hidden` starts in the tray.
pub fn run(sim: bool, hidden: bool) {
    let class = class_of(sim);
    unsafe {
        // One rpm per user; this works without administrator rights.
        if let Ok(other) = FindWindowW(class, None) {
            let _ = PostMessageW(Some(other), SHOW, WPARAM(0), LPARAM(0));
            return;
        }
        if !sim && !shell::elevated() {
            shell::elevate(if hidden { "--tray" } else { "" });
            return;
        }
        // And one per PC, also when another user is logged on. The handle stays open until the process ends.
        if !sim {
            let one = CreateMutexW(None, false, w!(r"Global\rpm-fan-control"));
            if one.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
                return alert("rpm is already running, perhaps for another user of this PC.");
            }
        }
    }
    let dir = match if sim { Ok(None) } else { shell::data_dir().map(Some) } {
        Ok(d) => d,
        Err(e) => return alert(&e),
    };
    let (cfg, cfg_note) = match dir.as_ref().map(|d| Config::load(&d.join("config.toml"))) {
        None => (Config::default(), None),
        Some(Ok(c)) => (c, None),
        Some(Err(e)) => (Config::default(), Some(format!("Config ignored: {e}"))),
    };
    let (model, model_note) = dir.as_ref().map_or((None, None), |d| load_model(&d.join("model.toml")));
    // My Rig: a broken file is reported and not overwritten until the user changes something.
    let (rig, rig_note) = match dir.as_ref().map(|d| Rig::load(&d.join("rig.toml"))) {
        Some(Ok(r)) => (r, None),
        Some(Err(e)) => (None, Some(format!("My Rig ignored: {e}"))),
        None => (None, None),
    };
    let mut view = View::new(cfg.clone(), model.clone());
    if let Some(r) = rig {
        view.set_rig(r);
    }
    if dir.as_ref().is_some_and(|d| view::first_start(d)) {
        view.begin_setup(true);
    }
    if let Some(n) = cfg_note.or(model_note).or(rig_note) {
        view.message(&n);
    }
    let scale = view.scale();
    let ui = Ui {
        view,
        app: Some(App::start(cfg, model, dir.as_ref().map(|d| d.join("held.txt")))),
        dir,
        tray: None,
        taskbar: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        scale,
        shown: None,
        fresh: false,
        mic: None,
        motion: motion(),
        last_frame: Instant::now(),
        user_paused: false,
        animating: false,
    };
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            lpszClassName: class,
            hIcon: shell::icon(SM_CXICON),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class,
            w!("rpm"),
            WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU,
            // A popup window knows no CW_USEDEFAULT: that would put it in the corner.
            (GetSystemMetrics(SM_CXSCREEN) - WIDTH * scale) / 2,
            (GetSystemMetrics(SM_CYSCREEN) - HEIGHT * scale) / 2,
            WIDTH * scale,
            HEIGHT * scale,
            None,
            None,
            Some(inst),
            None,
        )
        .unwrap();
        // Set after creation: messages sent during CreateWindowEx see no state and use the default handling.
        let raw = Box::into_raw(Box::new(RefCell::new(ui)));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        // A program without administrator rights may send these two, nothing else.
        for m in [SHOW, (*raw).borrow().taskbar] {
            let _ = ChangeWindowMessageFilterEx(hwnd, m, MSGFLT_ALLOW, None);
        }
        let tip = (*raw).borrow().view.summary();
        (*raw).borrow_mut().tray = Some(shell::Tray::new(hwnd, TRAY, &tip));
        SetTimer(Some(hwnd), TIMER, 1000, None);
        if !hidden {
            show(hwnd);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// The user has not switched animations off in Windows.
fn motion() -> bool {
    let mut on = windows::core::BOOL(1);
    let _ =
        unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&raw mut on).cast()), Default::default()) };
    on.as_bool()
}

/// The fans on screen turn, and the airflow sketch moves.
fn moves(u: &Ui) -> bool {
    u.motion && (u.view.turning() || u.view.air_moves())
}

/// Starts or stops the animation to fit what is on screen. A running timer is left alone: setting it again would
/// restart its period, so that frames would starve while the mouse moves.
fn animate(hwnd: HWND) {
    let Some(st) = (unsafe { state(hwnd) }) else { return };
    let Ok(mut u) = st.try_borrow_mut() else { return };
    let wanted =
        (moves(&u) || u.mic.is_some()) && unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
    unsafe {
        if wanted && !u.animating {
            u.last_frame = Instant::now();
            SetTimer(Some(hwnd), ANIMATION, FRAME_MS, None);
        } else if !wanted && u.animating {
            let _ = KillTimer(Some(hwnd), ANIMATION);
        }
    }
    u.animating = wanted;
}

fn on_frame(hwnd: HWND) {
    let Some(st) = (unsafe { state(hwnd) }) else { return };
    let u = &mut *st.borrow_mut();
    let dt = u.last_frame.elapsed().as_secs_f32().min(0.2);
    u.last_frame = Instant::now();
    if moves(u) {
        u.view.spin(dt);
    }
    if listen(u) {
        u.mic = None;
    }
    repaint(hwnd, u);
}

/// Passes on what the microphone heard. Returns true if it has stopped.
fn listen(u: &mut Ui) -> bool {
    let Some(mic) = &u.mic else { return false };
    let mut failed = false;
    for h in mic.try_iter() {
        failed |= matches!(h, Heard::Failed(_));
        u.view.hear(h);
    }
    failed
}

/// Draws the view and asks Windows to show it, if it looks different.
fn repaint(hwnd: HWND, u: &mut Ui) {
    let c = u.view.draw();
    if u.shown.as_ref().is_none_or(|s| s.px != c.px) {
        u.shown = Some(c);
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    }
    u.fresh = true;
}

/// For problems before there is a window.
fn alert(text: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("rpm"), MB_OK | MB_ICONWARNING) };
}

fn show(hwnd: HWND) {
    unsafe {
        on_timer(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        animate(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn load_model(path: &Path) -> (Option<Model>, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(t) => match toml::from_str::<Model>(&t) {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(format!("Model ignored: {e}"))),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None),
        Err(e) => (None, Some(format!("Model ignored: {e}"))),
    }
}

/// The window's state. `None` before it is set, or after the window is gone.
///
/// # Safety
/// The pointer is only set in `run` and freed on `WM_NCDESTROY`, so it is valid for any message the
/// window receives. The returned reference must not outlive that message.
unsafe fn state<'a>(hwnd: HWND) -> Option<&'a RefCell<Ui>> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Ui>;
    unsafe { p.as_ref() }
}

/// Window pixel position from a mouse message, in unscaled canvas pixels.
fn pos(lp: LPARAM, scale: i32) -> (i32, i32) {
    let x = (lp.0 as usize & 0xffff) as i16 as i32;
    let y = ((lp.0 as usize >> 16) & 0xffff) as i16 as i32;
    (x.div_euclid(scale), y.div_euclid(scale))
}

fn feed(hwnd: HWND, i: Input) {
    let acts = {
        let Some(st) = (unsafe { state(hwnd) }) else { return };
        let mut u = st.borrow_mut();
        u.view.input(i)
    };
    run_actions(hwnd, acts);
    refresh(hwnd);
    // Tab, airflow switch and the like may change what moves.
    animate(hwnd);
}

/// Runs what the view asked for.
fn run_actions(hwnd: HWND, acts: Vec<Action>) {
    for a in acts {
        let Some(st) = (unsafe { state(hwnd) }) else { return };
        match a {
            Action::Apply(c) => {
                let u = &mut *st.borrow_mut();
                if let Some(app) = &u.app {
                    app.configure(&c, u.view.model());
                }
            }
            // Only the file: what is in force came with an earlier `Apply` and may have newer edits.
            Action::Save(c) => {
                {
                    let u = &mut *st.borrow_mut();
                    match u.dir.as_ref().map_or(Ok(()), |d| c.save(&d.join("config.toml"))) {
                        Ok(()) => u.view.saved(*c),
                        Err(e) => u.view.message(&format!("Save failed: {e}")),
                    }
                }
                animate(hwnd);
            }
            Action::Settings => {
                let u = &mut *st.borrow_mut();
                let s = if u.dir.is_some() { shell::startup() } else { shell::Startup::default() };
                u.view.open_settings(s);
            }
            Action::Startup(s) => {
                let u = &mut *st.borrow_mut();
                if let Some(d) = &u.dir
                    && let Err(e) = shell::set_startup(s, d)
                {
                    u.view.message(&format!("Start with Windows: {e}"));
                }
            }
            Action::Pause => {
                let u = &mut *st.borrow_mut();
                u.user_paused = true;
                if let Some(app) = &u.app {
                    app.pause();
                }
            }
            Action::Resume => {
                let u = &mut *st.borrow_mut();
                u.user_paused = false;
                if let Some(app) = &u.app {
                    app.resume();
                }
            }
            Action::ListMics => {
                let mics = crate::audio::list().unwrap_or_default();
                st.borrow_mut().view.mics(mics);
            }
            Action::Calibrate(mic) => with_app(st, |a| a.calibrate(mic)),
            Action::StopCalibration => with_app(st, App::stop_calibration),
            Action::DismissCalibration => with_app(st, App::dismiss_calibration),
            Action::Use(report) => {
                let u = &mut *st.borrow_mut();
                // The user may have been listening to the old settings.
                if let Some(app) = &u.app {
                    app.configure(&report.config, Some(&report.model));
                    app.dismiss_calibration();
                }
                match u.dir.as_ref().map_or(Ok(()), |d| report.save(d)) {
                    Ok(()) => u.view.saved(report.config.clone()),
                    Err(e) => u.view.message(&format!("Save failed: {e}")),
                }
            }
            Action::Listen(on) => {
                st.borrow_mut().mic = on.then(monitor::start);
                animate(hwnd);
            }
            Action::CheckFans => with_app(st, App::check_fans),
            Action::Spin(fan, secs) => with_app(st, |a| a.spin(&fan, secs)),
            Action::SaveRig(rig) => {
                let u = &mut *st.borrow_mut();
                // Only the file: My Rig never touches Save and Revert.
                if let Err(e) = u.dir.as_ref().map_or(Ok(()), |d| rig.save(&d.join("rig.toml"))) {
                    u.view.message(&format!("Save failed: {e}"));
                }
            }
            Action::Close if st.borrow().view.quits() => return quit(hwnd),
            Action::Close => {
                {
                    // Nobody expects a closed window to listen.
                    let u = &mut *st.borrow_mut();
                    u.mic = None;
                    u.view.deaf();
                    u.shown = None;
                }
                // Closing during the setup ends it, and gives the fans back.
                let mut more = st.borrow_mut().view.end_setup();
                more.extend(st.borrow_mut().view.stop_find());
                run_actions(hwnd, more);
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                animate(hwnd);
            }
            Action::MoveWindow => unsafe {
                // Nothing is borrowed here: the move loop sends messages to this window.
                let _ = ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
            },
        }
    }
}

fn with_app(st: &RefCell<Ui>, f: impl FnOnce(&App)) {
    if let Some(app) = &st.borrow().app {
        f(app);
    }
}

/// Gives the fans back and ends the program.
fn quit(hwnd: HWND) {
    let Some(st) = (unsafe { state(hwnd) }) else { return };
    let app = st.borrow_mut().app.take();
    drop(app);
    // Frees the state on WM_NCDESTROY.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn tray_menu(hwnd: HWND) {
    let Some(st) = (unsafe { state(hwnd) }) else { return };
    let (profiles, idle, busy) = {
        let u = st.borrow();
        (u.view.profiles(), u.view.idle(), u.view.busy())
    };
    let picked = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |id: usize, text: &str, on: bool| {
            let _ = AppendMenuW(menu, if on { MF_CHECKED } else { MF_STRING }, id, &HSTRING::from(text));
        };
        let line = || drop(AppendMenuW(menu, MF_SEPARATOR, 0, None));
        add(OPEN, "Open rpm", false);
        let _ = SetMenuDefaultItem(menu, OPEN as u32, 0);
        line();
        // Not during a calibration: it decides what the fans do.
        for (i, (name, on)) in profiles.iter().enumerate().filter(|_| !busy) {
            add(PROFILES + i, &name.replace('&', "&&"), *on);
        }
        if !busy {
            line();
            add(PAUSE, if idle { "Resume" } else { "Pause" }, false);
        }
        line();
        add(QUIT, "Quit", false);
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // Without this the menu stays open when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        // Nothing is borrowed here: the menu runs its own message loop.
        let r = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        r.0 as usize
    };
    match picked {
        0 => {}
        OPEN => show(hwnd),
        PAUSE => run_actions(hwnd, vec![if idle { Action::Resume } else { Action::Pause }]),
        QUIT => quit(hwnd),
        n => {
            let acts = st.borrow_mut().view.choose_profile(n - PROFILES);
            run_actions(hwnd, acts);
            refresh(hwnd);
        }
    }
}

/// Applies a new scale if the view chose one, and asks for a repaint.
fn refresh(hwnd: HWND) {
    let Some(st) = (unsafe { state(hwnd) }) else { return };
    let k = {
        let u = st.borrow();
        u.view.scale()
    };
    let changed = {
        let mut u = st.borrow_mut();
        let changed = u.scale != k;
        u.scale = k;
        u.fresh = false;
        changed
    };
    unsafe {
        if changed {
            let _ = SetWindowPos(hwnd, None, 0, 0, WIDTH * k, HEIGHT * k, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn on_timer(hwnd: HWND) {
    let Some(st) = (unsafe { state(hwnd) }) else { return };
    // Taken out for the call: it waits for Explorer, and other messages may arrive meanwhile.
    let (tip, tray) = {
        let mut u = st.borrow_mut();
        (u.view.summary(), u.tray.take())
    };
    if let Some(mut t) = tray {
        t.tip(&tip);
        st.borrow_mut().tray = Some(t);
    }
    let acts = {
        let u = &mut *st.borrow_mut();
        u.app.as_ref().map(App::shared).map_or(vec![], |s| u.view.update(&s))
    };
    run_actions(hwnd, acts);
    {
        let u = &mut *st.borrow_mut();
        // Nothing else takes it while the window is minimised.
        if listen(u) {
            u.mic = None;
        }
        // A hidden window is not repainted; the next paint draws the current view anyway.
        u.fresh = false;
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            repaint(hwnd, u);
        }
    }
    // A calibration may have started or ended, and then the sketch stops or goes on.
    animate(hwnd);
}

/// Gives the fans back, for sleep and logoff.
fn pause_app(hwnd: HWND) {
    if let Some(st) = unsafe { state(hwnd) }
        && let Some(app) = &st.borrow().app
    {
        app.pause();
    }
}

/// After sleep: resumes unless the user paused rpm.
fn resume_app(hwnd: HWND) {
    if let Some(st) = unsafe { state(hwnd) }
        && let u = st.borrow()
        && !u.user_paused
        && let Some(app) = &u.app
    {
        app.resume();
    }
}

/// Canvas to the screen: one 32-bit DIB, stretched by whole numbers with nearest neighbour.
unsafe fn blit(dc: HDC, c: &Canvas, scale: i32) {
    let px: Vec<u32> = c.px.iter().map(|&p| if p == 1 { 0x0000_0000 } else { 0x00FF_FFFF }).collect();
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: c.w,
            // Negative height: rows top-down, as the canvas stores them.
            biHeight: -c.h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [RGBQUAD::default()],
    };
    unsafe {
        SetStretchBltMode(dc, COLORONCOLOR);
        StretchDIBits(
            dc,
            0,
            0,
            c.w * scale,
            c.h * scale,
            0,
            0,
            c.w,
            c.h,
            Some(px.as_ptr().cast()),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let scale = unsafe { state(hwnd) }.map_or(1, |st| st.borrow().scale);
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let dc = BeginPaint(hwnd, &mut ps);
                if let Some(st) = state(hwnd) {
                    let u = &mut *st.borrow_mut();
                    if !u.fresh {
                        u.shown = Some(u.view.draw());
                        u.fresh = true;
                    }
                    if let Some(c) = &u.shown {
                        blit(dc, c, u.scale);
                    }
                }
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // Windows may resize a window when the screen or its scaling changes. This one is as large as what it draws.
        WM_WINDOWPOSCHANGING if !unsafe { IsIconic(hwnd) }.as_bool() => {
            // SAFETY: the message comes with a WINDOWPOS that the receiver may change.
            if let Some(p) = unsafe { (lp.0 as *mut WINDOWPOS).as_mut() } {
                (p.cx, p.cy) = (WIDTH * scale, HEIGHT * scale);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            unsafe { SetCapture(hwnd) };
            feed(hwnd, Input::Down(pos(lp, scale).0, pos(lp, scale).1));
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            unsafe { SetCapture(hwnd) };
            let (x, y) = pos(lp, scale);
            feed(hwnd, Input::Double(x, y));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = pos(lp, scale);
            feed(hwnd, Input::Move(x, y));
            // Windows sends the timer only when nothing else waits, so the fans would stutter while the mouse moves.
            let due = unsafe { state(hwnd) }.is_some_and(|st| {
                let u = st.borrow();
                u.animating && u.last_frame.elapsed().as_millis() >= FRAME_MS.into()
            });
            if due {
                on_frame(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = pos(lp, scale);
            let _ = unsafe { ReleaseCapture() };
            feed(hwnd, Input::Up(x, y));
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
            let key = match VIRTUAL_KEY(wp.0 as u16) {
                VK_TAB if shift => Some(Key::BackTab),
                VK_TAB => Some(Key::Tab),
                VK_RETURN => Some(Key::Enter),
                VK_ESCAPE => Some(Key::Escape),
                VK_SPACE => Some(Key::Space),
                VK_DELETE => Some(Key::Delete),
                VK_BACK => Some(Key::Backspace),
                VK_LEFT => Some(Key::Left),
                VK_RIGHT => Some(Key::Right),
                VK_UP => Some(Key::Up),
                VK_DOWN => Some(Key::Down),
                VK_HOME => Some(Key::Home),
                VK_END => Some(Key::End),
                _ => None,
            };
            if let Some(k) = key {
                feed(hwnd, Input::Key(k));
            }
            LRESULT(0)
        }
        WM_CHAR => {
            // Control characters arrive here too, and the keys they come from are handled above. Space is a key.
            if let Some(c) = char::from_u32(wp.0 as u32).filter(|c| !c.is_control() && *c != ' ') {
                feed(hwnd, Input::Char(c));
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == ANIMATION => {
            on_frame(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            on_timer(hwnd);
            LRESULT(0)
        }
        // Also sent when it is minimised and restored.
        WM_SIZE => {
            animate(hwnd);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if let Some(st) = unsafe { state(hwnd) }
                && let Ok(mut u) = st.try_borrow_mut()
            {
                u.motion = motion();
            }
            animate(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            run_actions(hwnd, vec![Action::Close]);
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            match wp.0 as u32 {
                PBT_APMSUSPEND => pause_app(hwnd),
                PBT_APMRESUMEAUTOMATIC => resume_app(hwnd),
                _ => {}
            }
            LRESULT(1)
        }
        // Logoff or shutdown is certain now, and the process ends when this returns: the fans go back first.
        WM_ENDSESSION => {
            if wp.0 != 0 {
                pause_app(hwnd);
            }
            LRESULT(0)
        }
        TRAY => {
            match lp.0 as u32 {
                WM_LBUTTONUP => show(hwnd),
                WM_RBUTTONUP => tray_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        SHOW => {
            show(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            // The last use of the state. Dropping it drops any app still running.
            let raw = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut RefCell<Ui>;
            if !raw.is_null() {
                drop(unsafe { Box::from_raw(raw) });
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        _ => {
            if let Some(st) = unsafe { state(hwnd) }
                && let Ok(u) = st.try_borrow()
                && msg == u.taskbar
                && let Some(t) = &u.tray
            {
                t.show();
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext;

    #[test]
    fn keeps_its_size_whatever_windows_wants() {
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let class = w!("rpm-test");
            let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let hwnd =
                CreateWindowExW(WS_EX_APPWINDOW, class, class, WS_POPUP, 10, 10, WIDTH, HEIGHT, None, None, None, None)
                    .unwrap();
            // Seen on the dev PC after its scaling had gone from 150% to 100%.
            let _ = SetWindowPos(hwnd, None, 20, 30, 341, 267, SWP_NOZORDER | SWP_NOACTIVATE);
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r).unwrap();
            for how in [SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE] {
                let _ = ShowWindow(hwnd, how);
            }
            let mut back = RECT::default();
            GetWindowRect(hwnd, &mut back).unwrap();
            let _ = DestroyWindow(hwnd);
            assert_eq!(r, RECT { left: 20, top: 30, right: 20 + WIDTH, bottom: 30 + HEIGHT });
            assert_eq!(back, r, "after minimising");
        }
    }
}
