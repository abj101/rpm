//! The main window: a borderless popup that shows `view::View`. Win32 only moves input in and the canvas out.

mod draw;
mod font;
mod view;

use crate::{app::App, config::Config, model::Model};
use draw::Canvas;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
};
use view::{Action, HEIGHT, Input, Key, View, WIDTH};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::w,
};

const TIMER: usize = 1;

/// Everything the window owns. Lives in a `RefCell` behind GWLP_USERDATA. Never hold a borrow across
/// a call that can send a message to the window (the move loop, DestroyWindow): it re-enters `wndproc`.
struct Ui {
    view: View,
    /// `None` after the window is closed, so that the fans are given back.
    app: Option<App>,
    model: Option<Model>,
    /// Where Save writes. `None` in the simulator, which never writes a file.
    path: Option<PathBuf>,
    /// Scale the window has now.
    scale: i32,
    /// Last canvas shown, to repaint only on change.
    shown: Vec<u8>,
    /// The user chose Pause, so a resume after sleep must not undo it.
    user_paused: bool,
}

/// Runs the window until it is closed. `sim` runs on a simulated PC and writes no file.
pub fn run(sim: bool) {
    let dir = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_default().join("rpm");
    let (cfg, cfg_note) = if sim {
        (Config::default(), None)
    } else {
        match Config::load(&dir.join("config.toml")) {
            Ok(c) => (c, None),
            Err(e) => (Config::default(), Some(format!("Config ignored: {e}"))),
        }
    };
    let (model, model_note) = if sim { (None, None) } else { load_model(&dir.join("model.toml")) };
    let mut view = View::new(cfg.clone(), model.clone());
    if let Some(n) = cfg_note.or(model_note) {
        view.message(&n);
    }
    let scale = view.scale();
    let ui = Ui {
        view,
        app: Some(App::start(cfg, model.clone(), sim)),
        model,
        path: (!sim).then(|| dir.join("config.toml")),
        scale,
        shown: Vec::new(),
        user_paused: false,
    };
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            lpszClassName: w!("rpm"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            w!("rpm"),
            w!("rpm"),
            WS_POPUP | WS_MINIMIZEBOX | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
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
        SetTimer(Some(hwnd), TIMER, 1000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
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
    if !run_actions(hwnd, acts) {
        refresh(hwnd);
    }
}

/// Runs what the view asked for. Returns true when the window was closed.
fn run_actions(hwnd: HWND, acts: Vec<Action>) -> bool {
    for a in acts {
        let Some(st) = (unsafe { state(hwnd) }) else { return true };
        match a {
            Action::Apply(c) => {
                let u = &mut *st.borrow_mut();
                if let Some(app) = &u.app {
                    app.configure(&c, u.model.as_ref());
                }
            }
            Action::Save(c) => {
                let u = &mut *st.borrow_mut();
                if let Some(app) = &u.app {
                    app.configure(&c, u.model.as_ref());
                }
                if let Some(path) = &u.path {
                    let _ = path.parent().map(std::fs::create_dir_all);
                    if let Err(e) = c.save(path) {
                        u.view.message(&format!("Save failed: {e}"));
                    }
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
            Action::Calibrate => st.borrow_mut().view.message("Calibration is not built yet."),
            Action::Close => {
                // Dropping the app gives the fans back. Then the window goes; the state is freed on WM_NCDESTROY.
                let app = st.borrow_mut().app.take();
                drop(app);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return true;
            }
            Action::MoveWindow => unsafe {
                // Nothing is borrowed here: the move loop sends messages to this window.
                let _ = ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
            },
        }
    }
    false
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
    let changed = {
        let u = &mut *st.borrow_mut();
        if let Some(s) = u.app.as_ref().map(App::shared) {
            u.view.update(&s);
        }
        // A hidden window is not repainted; the next paint draws the current view anyway.
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            let c = u.view.draw();
            let differs = c.px != u.shown;
            u.shown = c.px;
            differs
        } else {
            false
        }
    };
    if changed {
        refresh(hwnd);
    }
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
                    let c = u.view.draw();
                    u.shown = c.px.clone();
                    blit(dc, &c, u.scale);
                }
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_LBUTTONDOWN => {
            unsafe { SetCapture(hwnd) };
            feed(hwnd, Input::Down(pos(lp, scale).0, pos(lp, scale).1));
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = pos(lp, scale);
            feed(hwnd, Input::Double(x, y));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = pos(lp, scale);
            feed(hwnd, Input::Move(x, y));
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
        WM_TIMER => {
            on_timer(hwnd);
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
        // Logoff or shutdown: the fans go back before the session ends.
        WM_QUERYENDSESSION => {
            pause_app(hwnd);
            LRESULT(1)
        }
        WM_ENDSESSION => {
            if wp.0 != 0 {
                pause_app(hwnd);
            }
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
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
