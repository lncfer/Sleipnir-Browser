//! Ventana Win32, bucle de mensajes, cola de comandos y pantalla completa.
use crate::app::{App, Cmd};
use crate::menu;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use windows::core::{w, BOOL, HSTRING};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_COMMANDS: u32 = WM_APP + 1;

thread_local! {
    static MAIN: Cell<isize> = const { Cell::new(0) };
    static QUEUE: RefCell<VecDeque<Cmd>> = RefCell::new(VecDeque::new());
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static MENU_OPEN: Cell<bool> = const { Cell::new(false) };
}

fn main_hwnd() -> HWND {
    HWND(MAIN.with(Cell::get) as *mut c_void)
}

fn wake() {
    unsafe {
        let _ = PostMessageW(Some(main_hwnd()), WM_COMMANDS, WPARAM(0), LPARAM(0));
    }
}

/// Los eventos nunca tocan el estado directamente: encolan un comando.
/// Así se evita la reentrada mientras WebView2 bombea mensajes.
pub fn post(cmd: Cmd) {
    QUEUE.with(|q| q.borrow_mut().push_back(cmd));
    wake();
}

fn drain() {
    let pending = APP.with(|cell| {
        // Si ya se está procesando, el bucle exterior recogerá lo pendiente.
        let Ok(mut guard) = cell.try_borrow_mut() else { return None };
        let app = guard.as_mut()?;
        while let Some(cmd) = QUEUE.with(|q| q.borrow_mut().pop_front()) {
            app.handle(cmd);
        }
        app.refresh_ui();
        app.take_menu()
    });
    // El menú tiene su propio bucle de mensajes: se abre sin retener el estado.
    if let Some(request) = pending {
        MENU_OPEN.with(|m| m.set(true));
        let action = menu::show(main_hwnd(), &request);
        MENU_OPEN.with(|m| m.set(false));
        if let Some(action) = action {
            post(Cmd::Menu(action, request.tab));
        }
        // El menú dejó el foco en la ventana: devolverlo para que sigan los atajos.
        post(Cmd::FocusPage);
    }
}

pub fn show_error(msg: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(msg), w!("Sleipnir"), MB_OK | MB_ICONERROR);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMANDS => drain(),
        WM_SIZE => post(Cmd::Layout),
        WM_MOVE => post(Cmd::Moved),
        WM_SETFOCUS => {
            if !MENU_OPEN.with(Cell::get) {
                post(Cmd::FocusPage);
            }
        }
        WM_TIMER => post(Cmd::Tick),
        WM_CLOSE => post(Cmd::Quit),
        WM_ENDSESSION => post(Cmd::Save),
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[derive(Default)]
pub struct Fullscreen {
    saved: Option<(isize, WINDOWPLACEMENT)>,
}

impl Fullscreen {
    /// Ventana sin bordes que cubre el monitor completo, barra de tareas incluida.
    pub fn set(&mut self, hwnd: HWND, on: bool) {
        unsafe {
            if on && self.saved.is_none() {
                let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                let mut place = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                if GetWindowPlacement(hwnd, &mut place).is_err() || !GetMonitorInfoW(monitor, &mut mi).as_bool() {
                    return;
                }
                self.saved = Some((style, place));
                SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW.0 as isize));
                let r = mi.rcMonitor;
                let _ = SetWindowPos(hwnd, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top,
                    SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
            } else if !on {
                if let Some((style, place)) = self.saved.take() {
                    SetWindowLongPtrW(hwnd, GWL_STYLE, style);
                    let _ = SetWindowPlacement(hwnd, &place);
                    let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
                }
            }
        }
    }
}

pub fn run() -> Result<(), String> {
    let err = |e: windows::core::Error| e.to_string();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().map_err(err)?;

        let instance = HINSTANCE::from(GetModuleHandleW(None).map_err(err)?);
        let class = w!("SleipnirWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: class,
            hIcon: LoadIconW(Some(instance), windows::core::PCWSTR(1 as *const u16)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).map_err(err)?,
            hbrBackground: CreateSolidBrush(COLORREF(0x001A1616)),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), class, w!("Sleipnir"), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT, CW_USEDEFAULT, 1280, 720, None, None, Some(instance), None,
        ).map_err(err)?;
        MAIN.with(|m| m.set(hwnd.0 as isize));
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const BOOL as *const c_void, size_of::<BOOL>() as u32);
        menu::enable_dark_mode();
        let _ = ShowWindow(hwnd, SW_SHOWMAXIMIZED);

        let app = App::new(hwnd)?;
        APP.with(|a| *a.borrow_mut() = Some(app));
        SetTimer(Some(hwnd), 1, 2000, None);
        post(Cmd::Layout);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        APP.with(|a| a.borrow_mut().take());
    }
    Ok(())
}
