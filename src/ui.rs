//! Placeholder window: plain text readings once per second. T10 and T11 replace the drawing.

mod draw;
mod font;
mod view;

use crate::{
    config::Config,
    hw::{Hw, Real, Snapshot},
};
use std::{path::PathBuf, sync::Mutex, time::Duration};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::w,
};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
const WIDTH: i32 = 512;
const HEIGHT: i32 = 400;

pub fn run() {
    let path = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_default().join(r"rpm\config.toml");
    let (cfg, note) = match Config::load(&path) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(format!("Config ignored: {e}"))),
    };
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            lpszClassName: w!("rpm"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&class);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let k = cfg.scale as i32;
        let mut r = RECT { left: 0, top: 0, right: WIDTH * k, bottom: HEIGHT * k };
        let _ = AdjustWindowRect(&mut r, style, false);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("rpm"),
            w!("rpm"),
            style | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(inst),
            None,
        )
        .unwrap();

        let target = hwnd.0 as usize;
        std::thread::spawn(move || {
            let mut hw = Real::open();
            loop {
                let mut lines = format(&hw.read());
                lines.extend(hw.problems.iter().cloned());
                lines.extend(note.clone());
                *LINES.lock().unwrap() = lines;
                let _ = InvalidateRect(Some(HWND(target as _)), None, true);
                std::thread::sleep(Duration::from_secs(1));
            }
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
    }
}

fn format(s: &Snapshot) -> Vec<String> {
    let v = |x: Option<f32>, unit: &str| x.map_or("--".into(), |x| format!("{x:.0}{unit}"));
    let temps = s.temps.iter().map(|t| format!("{}: {}", t.name, v(t.celsius, " °C")));
    let fans = s.fans.iter().map(|f| {
        let duty = f.duty.map_or(format!("{:?}", f.mode), |d| format!("{d:.0}%"));
        format!("{}: {} ({duty})", f.name, v(f.rpm, " rpm"))
    });
    temps.chain([format!("CPU power: {}", v(s.cpu_watts, " W"))]).chain(fans).collect()
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                SelectObject(dc, GetStockObject(SYSTEM_FONT));
                for (i, l) in LINES.lock().unwrap().iter().enumerate() {
                    let text: Vec<u16> = l.encode_utf16().collect();
                    let _ = TextOutW(dc, 12, 8 + i as i32 * 18, &text);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
