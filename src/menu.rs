//! Menú contextual de pestañas: menú nativo de Windows (oscuro, sin coste de memoria).
use windows::core::{w, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy)]
pub enum Action {
    NewRight,
    Reload,
    Duplicate,
    Pin,
    Mute,
    MuteSite,
    ReadLater,
    Close,
    CloseDuplicates,
    CloseOthers,
    CloseRight,
    Restore,
    BookmarkAll,
}

/// Estado de la pestaña sobre la que se abrió el menú.
pub struct TabMenu {
    pub tab: u32,
    pub pinned: bool,
    pub muted: bool,
    /// `None` si la pestaña no es de un sitio web.
    pub site_muted: Option<bool>,
    pub can_read_later: bool,
    pub can_close_duplicates: bool,
    pub can_close_others: bool,
    pub can_close_right: bool,
    pub can_restore: bool,
    pub can_bookmark_all: bool,
}

/// Una línea: texto y, si está disponible, la acción. `None` = separador.
type Line = Option<(&'static str, Option<Action>)>;

fn lines(m: &TabMenu) -> Vec<Line> {
    use Action::*;
    let item = |text, action: Action, enabled: bool| Some((text, enabled.then_some(action)));
    let unavailable = |text| Some((text, None));
    vec![
        item("Nueva pestaña a la derecha", NewRight, true),
        unavailable("Añadir pestaña al nuevo grupo"),
        unavailable("Mover pestaña a una nueva ventana"),
        unavailable("Nueva vista dividida con la pestaña actual"),
        None,
        item("Volver a cargar\tCtrl+R", Reload, true),
        item("Duplicar", Duplicate, true),
        item(if m.pinned { "Desfijar" } else { "Fijar" }, Pin, true),
        item(if m.muted { "Activar sonido de la pestaña" } else { "Silenciar pestaña" }, Mute, true),
        item(
            if m.site_muted == Some(true) { "Activar sonido del sitio" } else { "Silenciar sitio" },
            MuteSite,
            m.site_muted.is_some(),
        ),
        None,
        item("Añadir pestaña a lista de lectura", ReadLater, m.can_read_later),
        None,
        item("Cerrar\tCtrl+W", Close, true),
        item("Cerrar pestañas duplicadas", CloseDuplicates, m.can_close_duplicates),
        item("Cerrar las demás pestañas", CloseOthers, m.can_close_others),
        item("Cerrar pestañas a la derecha", CloseRight, m.can_close_right),
        None,
        item("Restaurar ventana", Restore, m.can_restore),
        item("Añadir todas las pestañas a marcadores...", BookmarkAll, m.can_bookmark_all),
        None,
        unavailable("Usar pestañas verticales"),
    ]
}

/// Abre el menú en el cursor y devuelve lo elegido.
pub fn show(hwnd: HWND, state: &TabMenu) -> Option<Action> {
    let lines = lines(state);
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (i, line) in lines.iter().enumerate() {
            let _ = match line {
                Some((text, action)) => {
                    let flags = if action.is_some() { MF_STRING } else { MF_STRING | MF_GRAYED };
                    AppendMenuW(menu, flags, i + 1, &HSTRING::from(*text))
                }
                None => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
            };
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // El menú debe pertenecer a la ventana en primer plano para cerrarse con Esc o clic fuera.
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, None, hwnd, None).0;
        let _ = DestroyMenu(menu);
        let index = usize::try_from(picked).ok()?.checked_sub(1)?;
        lines.get(index).copied().flatten()?.1
    }
}

/// Menús oscuros. Usa las funciones de `uxtheme` sin nombre público (ordinales 135 y 136,
/// Windows 10 1903 o posterior); si no existen, el menú simplemente se ve claro.
pub fn enable_dark_mode() {
    const FORCE_DARK: i32 = 2;
    unsafe {
        let Ok(lib) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
        if let Some(f) = GetProcAddress(lib, PCSTR(135 as *const u8)) {
            let set_app_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set_app_mode(FORCE_DARK);
        }
        if let Some(f) = GetProcAddress(lib, PCSTR(136 as *const u8)) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}
