//! Estado del navegador y ejecución de comandos.
use crate::blocker::Blocker;
use crate::menu::{Action, TabMenu};
use crate::storage::{SavedTab, Session, Store};
use crate::tabs::{clamp_zoom, is_home, resolve_input, Tabs, HOME};
use crate::vault::{origin_of, Vault};
use crate::webview::{self, View};
use crate::window::{post, Fullscreen};
use serde_json::{json, Value};
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::take_pwstr;
use windows::core::{BOOL, HSTRING, PWSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::core::Interface;
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, GetClientRect, IsIconic, IsZoomed, ShowWindow, SW_RESTORE};

/// Máximo de pestañas cargadas a la vez; el resto se recarga al volver a ellas.
const MAX_LIVE: usize = 4;
const SUSPEND_AFTER: Duration = Duration::from_secs(60);
const TOOLBAR_HEIGHT: i32 = 80;
const ZOOM_STEPS: [f64; 14] = [0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 3.0, 4.0];

/// Devuelve usuario y contraseña del formulario, solo si la página sigue en `origin`.
const CAPTURE_JS: &str = r#"(origin) => {
  if (location.origin !== origin) return null;
  const visible = e => !e.disabled && e.getClientRects().length > 0 && getComputedStyle(e).visibility !== 'hidden';
  const fields = [...document.querySelectorAll('input')].filter(visible);
  const pass = fields.find(e => e.type === 'password' && e.value);
  if (!pass) return null;
  const user = fields.slice(0, fields.indexOf(pass)).reverse()
    .find(e => ['text', 'email', 'tel'].includes(e.type) && e.form === pass.form && e.value);
  return { user: user ? user.value : '', password: pass.value };
}"#;

/// Rellena el formulario de acceso, solo si la página sigue en `origin`.
const FILL_JS: &str = r#"(origin, user, password) => {
  if (location.origin !== origin) return false;
  const visible = e => !e.disabled && !e.readOnly && e.getClientRects().length > 0 && getComputedStyle(e).visibility !== 'hidden';
  const fields = [...document.querySelectorAll('input')].filter(visible);
  const set = (e, v) => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(e, v);
    e.dispatchEvent(new Event('input', { bubbles: true }));
    e.dispatchEvent(new Event('change', { bubbles: true }));
  };
  const pass = fields.find(e => e.type === 'password');
  const texts = (pass ? fields.slice(0, fields.indexOf(pass)).filter(e => e.form === pass.form) : fields)
    .filter(e => ['text', 'email', 'tel'].includes(e.type));
  const name = pass ? texts.pop() : texts.find(e => /user|email|login|usuario|correo/i.test(e.autocomplete + e.name + e.id + e.type));
  if (name && user) set(name, user);
  if (pass) set(pass, password);
  return Boolean(pass || (name && user));
}"#;

#[derive(Clone, Copy)]
pub enum Key { Reload, NewTab, CloseTab, Address, Favorite, Panel, NextTab, PrevTab, ZoomIn, ZoomOut, ZoomReset, Fullscreen }

pub enum Cmd {
    Ui(String),
    Key(Key),
    Open(String),
    Close(u32),
    Changed(u32),
    Loading(u32, bool),
    Zoomed(u32, f64),
    ElementFullscreen(u32, bool),
    Layout,
    Moved,
    FocusPage,
    Tick,
    Save,
    Quit,
    Menu(Action, u32),
    /// Origen, usuario escrito en el panel y resultado de `CAPTURE_JS`.
    Captured(String, String, String),
    FillFailed,
}

struct Live {
    view: View,
    used: Instant,
    suspended: bool,
    loading: bool,
    fullscreen: bool,
    blocked: Rc<Cell<u32>>,
}

pub struct App {
    hwnd: HWND,
    env: ICoreWebView2Environment,
    ui: View,
    ui_ready: bool,
    tabs: Tabs,
    live: HashMap<u32, Live>,
    store: Store,
    blocker: Rc<Blocker>,
    adblock: Rc<Cell<bool>>,
    fullscreen: Fullscreen,
    manual_fullscreen: bool,
    panel: bool,
    /// El panel muestra contraseñas en vez de la biblioteca.
    passwords: bool,
    vault: Vault,
    pending_menu: Option<TabMenu>,
    session_dirty: bool,
    last_state: String,
    quitting: bool,
}

impl App {
    pub fn new(hwnd: HWND) -> Result<App, String> {
        let store = Store::open();
        let env = webview::environment(&store.dir)?;
        let ui = View::new(&env, hwnd)?;
        unsafe {
            if let Ok(s) = ui.web.Settings() {
                let _ = s.SetAreDefaultContextMenusEnabled(false);
                let _ = s.SetAreDevToolsEnabled(false);
                let _ = s.SetIsZoomControlEnabled(false);
            }
        }
        // Soltar un enlace sobre la barra no debe poder reemplazarla.
        unsafe {
            if let Ok(c4) = ui.controller.cast::<ICoreWebView2Controller4>() {
                let _ = c4.SetAllowExternalDrop(false);
            }
        }
        webview::messages(&ui).map_err(|e| e.to_string())?;
        webview::keyboard(&ui).map_err(|e| e.to_string())?;
        unsafe {
            ui.web.NavigateToString(&HSTRING::from(include_str!("ui.html"))).map_err(|e| e.to_string())?;
        }

        let rules = std::fs::read_to_string(store.dir.join("filtros.txt")).unwrap_or_default();
        let session: Session = store.load("sesion.json");
        let mut tabs = Tabs::default();
        let mut active = 0;
        for (i, t) in session.tabs.iter().enumerate() {
            let id = tabs.add(&t.url, &t.title, t.pinned, t.zoom);
            if let Some(tab) = tabs.get_mut(id) {
                tab.muted = t.muted;
            }
            if i == session.active {
                active = id;
            }
        }
        if tabs.list.is_empty() {
            active = tabs.add(HOME, "Nueva pestaña", false, 1.0);
        }
        tabs.active = if active != 0 { active } else { tabs.list[0].id };

        let mut app = App {
            hwnd,
            env,
            vault: Vault::new(&store.dir),
            ui,
            ui_ready: false,
            tabs,
            live: HashMap::new(),
            store,
            blocker: Rc::new(Blocker::new(&rules)),
            adblock: Rc::new(Cell::new(true)),
            fullscreen: Fullscreen::default(),
            manual_fullscreen: false,
            panel: false,
            passwords: false,
            pending_menu: None,
            session_dirty: false,
            last_state: String::new(),
            quitting: false,
        };
        let id = app.tabs.active;
        app.activate(id);
        Ok(app)
    }

    pub fn handle(&mut self, cmd: Cmd) {
        if self.quitting {
            return;
        }
        match cmd {
            Cmd::Ui(text) => self.ui_message(&text),
            Cmd::Key(key) => self.key(key),
            Cmd::Open(url) => self.open(&url),
            Cmd::Close(id) => self.close(id),
            Cmd::Changed(id) => self.changed(id),
            Cmd::Loading(id, on) => {
                if let Some(l) = self.live.get_mut(&id) {
                    l.loading = on;
                }
                if !on {
                    self.changed(id);
                }
            }
            Cmd::Zoomed(id, z) => {
                if let Some(t) = self.tabs.get_mut(id) {
                    t.zoom = clamp_zoom(z);
                    self.session_dirty = true;
                }
            }
            Cmd::ElementFullscreen(id, on) => {
                if let Some(l) = self.live.get_mut(&id) {
                    l.fullscreen = on;
                }
                self.apply_fullscreen();
            }
            Cmd::Layout => self.layout(),
            Cmd::Moved => unsafe {
                let _ = self.ui.controller.NotifyParentWindowPositionChanged();
                for l in self.live.values() {
                    let _ = l.view.controller.NotifyParentWindowPositionChanged();
                }
            },
            Cmd::FocusPage => self.focus_page(),
            Cmd::Tick => self.tick(),
            Cmd::Save => self.save(),
            Cmd::Menu(action, id) => self.menu_action(action, id),
            Cmd::Captured(origin, user, result) => self.vault_captured(&origin, &user, &result),
            Cmd::FillFailed => {
                if !self.panel {
                    self.toggle_panel(true);
                }
                self.notice("No encontré un formulario de acceso en esta página.");
            }
            Cmd::Quit => {
                self.save();
                self.quitting = true;
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
        }
    }

    fn open(&mut self, url: &str) {
        let id = self.tabs.add(url, "Nueva pestaña", false, 1.0);
        self.session_dirty = true;
        self.activate(id);
    }

    fn close(&mut self, id: u32) {
        self.live.remove(&id);
        self.tabs.close(id);
        self.session_dirty = true;
        let active = self.tabs.active;
        self.activate(active);
    }

    /// Activa una pestaña, creando su vista solo cuando hace falta.
    fn activate(&mut self, id: u32) {
        let Some(tab) = self.tabs.get(id).cloned() else { return };
        let previous = self.tabs.active;
        if previous != id {
            if let Some(l) = self.live.get_mut(&previous) {
                l.used = Instant::now();
                if l.fullscreen {
                    l.view.script("document.exitFullscreen()");
                    l.fullscreen = false;
                }
            }
        }
        self.tabs.active = id;
        self.panel = false;
        self.session_dirty = true;
        if !self.live.contains_key(&id) {
            self.unload_extra();
            match self.create_tab_view(id) {
                Ok(live) => {
                    unsafe {
                        let _ = live.view.controller.SetZoomFactor(tab.zoom);
                    }
                    live.view.set_muted(self.is_muted(tab.muted, &tab.url));
                    live.view.navigate(&tab.url);
                    self.live.insert(id, live);
                }
                Err(e) => crate::window::show_error(&e),
            }
        }
        if let Some(l) = self.live.get_mut(&id) {
            if l.suspended {
                l.view.resume();
                l.suspended = false;
            }
        }
        self.layout();
        self.focus_page();
    }

    fn create_tab_view(&self, id: u32) -> Result<Live, String> {
        let view = View::new(&self.env, self.hwnd)?;
        let blocked = Rc::new(Cell::new(0));
        webview::tab_events(&view, id, &self.env, self.blocker.clone(), self.adblock.clone(), blocked.clone())
            .map_err(|e| e.to_string())?;
        Ok(Live { view, used: Instant::now(), suspended: false, loading: true, fullscreen: false, blocked })
    }

    fn unload_extra(&mut self) {
        while self.live.len() >= MAX_LIVE {
            let oldest = self
                .live
                .iter()
                .filter(|(id, l)| **id != self.tabs.active && !l.view.playing_audio())
                .min_by_key(|(_, l)| l.used)
                .map(|(id, _)| *id);
            match oldest {
                Some(id) => self.live.remove(&id),
                None => break,
            };
        }
    }

    fn changed(&mut self, id: u32) {
        let Some(l) = self.live.get(&id) else { return };
        let (mut url, mut title) = (PWSTR::null(), PWSTR::null());
        unsafe {
            if l.view.web.Source(&mut url).is_err() || l.view.web.DocumentTitle(&mut title).is_err() {
                return;
            }
        }
        let (url, title) = (take_pwstr(url), take_pwstr(title));
        if url.is_empty() || url == "about:blank" {
            return;
        }
        if let Some(t) = self.tabs.get_mut(id) {
            if t.url != url || t.title != title {
                t.url = url.clone();
                t.title = title.clone();
                self.session_dirty = true;
                self.store.visit(&url, &title);
                let muted = t.muted;
                if let Some(l) = self.live.get(&id) {
                    l.view.set_muted(self.is_muted(muted, &url));
                }
            }
        }
    }

    fn active_view(&self) -> Option<&View> {
        self.live.get(&self.tabs.active).map(|l| &l.view)
    }

    fn focus_page(&self) {
        let view = if self.panel { Some(&self.ui) } else { self.active_view() };
        if let Some(v) = view {
            unsafe {
                let _ = v.controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        }
    }

    fn is_fullscreen(&self) -> bool {
        self.manual_fullscreen || self.live.get(&self.tabs.active).is_some_and(|l| l.fullscreen)
    }

    fn apply_fullscreen(&mut self) {
        let on = self.is_fullscreen();
        if on {
            self.panel = false;
        }
        self.fullscreen.set(self.hwnd, on);
        self.layout();
    }

    fn layout(&mut self) {
        // Al entrar o salir de pantalla completa por cambio de pestaña.
        let full = self.is_fullscreen();
        self.fullscreen.set(self.hwnd, full);
        let mut r = RECT::default();
        let minimized = unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
            IsIconic(self.hwnd).as_bool()
        };
        let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96) as i32;
        let bar = if full { 0 } else { TOOLBAR_HEIGHT * dpi / 96 };
        unsafe {
            let ui_bottom = if self.panel { r.bottom } else { bar };
            let _ = self.ui.controller.SetBounds(RECT { left: 0, top: 0, right: r.right, bottom: ui_bottom });
            let _ = self.ui.controller.SetIsVisible(!full && !minimized);
            for (id, l) in &self.live {
                let show = *id == self.tabs.active && !self.panel && !minimized;
                if show {
                    let _ = l.view.controller.SetBounds(RECT { left: 0, top: bar, right: r.right, bottom: r.bottom });
                }
                let _ = l.view.controller.SetIsVisible(show);
            }
        }
    }

    fn tick(&mut self) {
        let active = self.tabs.active;
        for (id, l) in &mut self.live {
            if *id == active {
                l.used = Instant::now();
            } else if !l.suspended && l.used.elapsed() > SUSPEND_AFTER && !l.view.playing_audio() {
                l.view.suspend();
                l.suspended = true;
            }
        }
        self.save();
    }

    fn save(&mut self) {
        if self.session_dirty {
            let session = Session {
                active: self.tabs.index(self.tabs.active).unwrap_or(0),
                tabs: self
                    .tabs
                    .list
                    .iter()
                    .map(|t| SavedTab {
                        url: t.url.clone(),
                        title: t.title.clone(),
                        pinned: t.pinned,
                        zoom: t.zoom,
                        muted: t.muted,
                    })
                    .collect(),
            };
            self.session_dirty = !self.store.save("sesion.json", &session);
        }
        self.store.flush();
    }

    fn set_zoom(&mut self, direction: i32) {
        let id = self.tabs.active;
        let Some(current) = self.tabs.get(id).map(|t| t.zoom) else { return };
        let next = match direction {
            1 => ZOOM_STEPS.iter().copied().find(|z| *z > current + 0.001).unwrap_or(4.0),
            -1 => ZOOM_STEPS.iter().rev().copied().find(|z| *z < current - 0.001).unwrap_or(0.25),
            _ => 1.0,
        };
        if let Some(t) = self.tabs.get_mut(id) {
            t.zoom = next;
            self.session_dirty = true;
        }
        if let Some(v) = self.active_view() {
            unsafe {
                let _ = v.controller.SetZoomFactor(next);
            }
        }
    }

    fn toggle_favorite(&mut self) {
        if let Some(t) = self.tabs.get(self.tabs.active).filter(|t| !is_home(&t.url)) {
            self.store.toggle_favorite(&t.url, &t.title);
        }
        if self.panel {
            self.send_panel();
        }
    }

    /// Abre el panel pedido; si ya estaba a la vista, lo cierra.
    fn toggle_panel(&mut self, passwords: bool) {
        self.panel = !(self.panel && self.passwords == passwords) && !self.is_fullscreen();
        self.passwords = passwords;
        self.layout();
        if self.panel {
            self.send_panel();
            unsafe {
                let _ = self.ui.controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        }
    }

    fn key(&mut self, key: Key) {
        match key {
            Key::Reload => {
                let id = self.tabs.active;
                self.reload(id);
            }
            Key::NewTab => self.open(HOME),
            Key::CloseTab => self.close(self.tabs.active),
            Key::Address => {
                if !self.is_fullscreen() {
                    unsafe {
                        let _ = self.ui.controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                    }
                    self.send(&json!({ "type": "focus" }));
                }
            }
            Key::Favorite => self.toggle_favorite(),
            Key::Panel => self.toggle_panel(false),
            Key::NextTab => self.activate(self.tabs.neighbor(1)),
            Key::PrevTab => self.activate(self.tabs.neighbor(-1)),
            Key::ZoomIn => self.set_zoom(1),
            Key::ZoomOut => self.set_zoom(-1),
            Key::ZoomReset => self.set_zoom(0),
            Key::Fullscreen => {
                if self.is_fullscreen() {
                    self.manual_fullscreen = false;
                    if let Some(l) = self.live.get_mut(&self.tabs.active) {
                        l.fullscreen = false;
                        l.view.script("document.exitFullscreen()");
                    }
                } else {
                    self.manual_fullscreen = true;
                }
                self.apply_fullscreen();
            }
        }
    }

    fn ui_message(&mut self, text: &str) {
        let Ok(m) = serde_json::from_str::<Value>(text) else { return };
        let id = m["id"].as_u64().unwrap_or(0) as u32;
        let value = m["value"].as_str().unwrap_or("");
        match m["cmd"].as_str().unwrap_or("") {
            "ready" => {
                self.ui_ready = true;
                self.last_state.clear();
            }
            "new" => self.key(Key::NewTab),
            "select" => self.activate(id),
            "close" => self.close(id),
            "tabMenu" => self.pending_menu = self.tab_menu(id),
            "pin" => {
                self.tabs.toggle_pin(id);
                self.session_dirty = true;
            }
            "go" | "openNew" => {
                let url = resolve_input(value);
                if m["cmd"] == "openNew" {
                    self.open(&url);
                } else {
                    let active = self.tabs.active;
                    self.activate(active);
                    if let Some(v) = self.active_view() {
                        v.navigate(&url);
                    }
                }
            }
            "back" => {
                if let Some(v) = self.active_view() {
                    unsafe {
                        let _ = v.web.GoBack();
                    }
                }
            }
            "forward" => {
                if let Some(v) = self.active_view() {
                    unsafe {
                        let _ = v.web.GoForward();
                    }
                }
            }
            "reload" => self.key(Key::Reload),
            "zoomIn" => self.set_zoom(1),
            "zoomOut" => self.set_zoom(-1),
            "zoomReset" => self.set_zoom(0),
            "star" => self.toggle_favorite(),
            "panel" => self.toggle_panel(false),
            "vault" => self.toggle_panel(true),
            "vaultSave" => self.vault_capture(value),
            "vaultFill" => self.vault_fill(m["origin"].as_str().unwrap_or(""), value),
            "vaultAdd" => {
                let origin = m["origin"].as_str().unwrap_or("");
                self.vault_put(origin, value, m["password"].as_str().unwrap_or(""));
            }
            "vaultDelete" => {
                let result = self.vault.remove(m["origin"].as_str().unwrap_or(""), value);
                self.send_panel();
                if let Err(e) = result {
                    self.notice(&e);
                }
            }
            "unread" => {
                self.store.remove_reading(value);
                self.send_panel();
            }
            "unstar" => {
                self.store.toggle_favorite(value, "");
                self.send_panel();
            }
            "clearHistory" => {
                self.store.clear_history();
                self.send_panel();
            }
            "shield" => {
                self.adblock.set(!self.adblock.get());
                if let Some(v) = self.active_view() {
                    unsafe {
                        let _ = v.web.Reload();
                    }
                }
            }
            _ => {}
        }
    }

    fn send(&self, message: &Value) {
        unsafe {
            let _ = self.ui.web.PostWebMessageAsJson(&HSTRING::from(message.to_string()));
        }
    }

    fn send_panel(&self) {
        let history: Vec<_> = self.store.history.iter().rev().take(300).collect();
        self.send(&json!({
            "type": "panel",
            "favorites": self.store.favorites,
            "reading": self.store.reading,
            "history": history,
        }));
        if self.passwords {
            // A la barra solo van sitio y usuario: las contraseñas no salen de Rust.
            match self.vault.list() {
                Ok(list) => {
                    let list: Vec<Value> = list.iter().map(|c| json!({ "origin": c.origin, "user": c.user })).collect();
                    let origin = self.page_origin().unwrap_or_default();
                    self.send(&json!({ "type": "vault", "origin": origin, "entries": list }));
                }
                Err(e) => self.notice(&e),
            }
        }
    }

    fn notice(&self, text: &str) {
        self.send(&json!({ "type": "notice", "text": text }));
    }

    /// Origen de la página activa (nunca el de la nueva pestaña interna).
    fn page_origin(&self) -> Option<String> {
        let url = self.active_view()?.source();
        if is_home(&url) {
            return None;
        }
        origin_of(&url)
    }

    fn vault_capture(&mut self, typed_user: &str) {
        let Some(origin) = self.page_origin() else {
            return self.notice("Esta página no admite contraseñas.");
        };
        let Some(view) = self.active_view() else { return };
        let js = format!("({CAPTURE_JS})({})", Value::from(origin.as_str()));
        let user = typed_user.to_string();
        view.eval(&js, move |result| post(Cmd::Captured(origin, user, result)));
    }

    fn vault_captured(&mut self, origin: &str, typed_user: &str, result: &str) {
        let found: Value = serde_json::from_str(result).unwrap_or(Value::Null);
        let password = found["password"].as_str().unwrap_or("");
        let user = found["user"].as_str().filter(|u| !u.is_empty()).unwrap_or(typed_user);
        if password.is_empty() {
            self.notice("No hay ninguna contraseña escrita en la página. Escríbela y pulsa Guardar antes de iniciar sesión.");
        } else if user.is_empty() {
            self.notice("No encontré el usuario en la página: escríbelo en la casilla Usuario y vuelve a pulsar.");
        } else {
            self.vault_put(origin, user, password);
        }
    }

    fn vault_put(&mut self, origin: &str, user: &str, password: &str) {
        let text = match self.vault.put(origin, user, password) {
            Ok(saved) => format!("Guardada para {saved}"),
            Err(e) => e,
        };
        self.send_panel();
        self.notice(&text);
    }

    /// Autocompleta solo si la credencial es exactamente del origen de la página activa.
    fn vault_fill(&mut self, origin: &str, user: &str) {
        if self.page_origin().as_deref() != Some(origin) {
            return self.notice("Esa contraseña es de otro sitio: no se rellena.");
        }
        let found = match self.vault.find(origin) {
            Ok(list) => list.into_iter().find(|c| c.user == user),
            Err(e) => return self.notice(&e),
        };
        let Some(found) = found else { return };
        self.panel = false;
        self.layout();
        self.focus_page();
        let Some(view) = self.active_view() else { return };
        let js = format!(
            "({FILL_JS})({}, {}, {})",
            Value::from(origin),
            Value::from(found.user),
            Value::from(found.password)
        );
        view.eval(&js, |result| {
            if result != "true" {
                post(Cmd::FillFailed);
            }
        });
    }

    fn reload(&mut self, id: u32) {
        // Una pestaña descargada de memoria se cargará de nuevo al seleccionarla.
        let Some(l) = self.live.get_mut(&id) else { return };
        if l.suspended {
            l.view.resume();
            l.suspended = false;
            l.used = Instant::now();
        }
        unsafe {
            let _ = l.view.web.Reload();
        }
    }

    fn is_muted(&self, tab_muted: bool, url: &str) -> bool {
        tab_muted || origin_of(url).is_some_and(|o| self.store.is_muted_site(&o))
    }

    fn apply_mute(&self) {
        for (id, l) in &self.live {
            if let Some(t) = self.tabs.get(*id) {
                l.view.set_muted(self.is_muted(t.muted, &t.url));
            }
        }
    }

    fn tab_menu(&self, id: u32) -> Option<TabMenu> {
        let t = self.tabs.get(id)?;
        let web_page = !is_home(&t.url);
        Some(TabMenu {
            tab: id,
            pinned: t.pinned,
            muted: t.muted,
            site_muted: origin_of(&t.url).filter(|_| web_page).map(|o| self.store.is_muted_site(&o)),
            can_read_later: web_page && !self.store.reading.iter().any(|e| e.url == t.url),
            can_close_duplicates: !self.tabs.duplicates(id).is_empty(),
            can_close_others: !self.tabs.others(id).is_empty(),
            can_close_right: !self.tabs.right_of(id).is_empty(),
            can_restore: unsafe { IsZoomed(self.hwnd) }.as_bool(),
            can_bookmark_all: self.tabs.list.iter().any(|t| !is_home(&t.url)),
        })
    }

    pub fn take_menu(&mut self) -> Option<TabMenu> {
        self.pending_menu.take()
    }

    fn close_many(&mut self, ids: Vec<u32>, fallback: u32) {
        if ids.is_empty() {
            return;
        }
        for id in &ids {
            self.live.remove(id);
        }
        self.tabs.close_many(&ids, fallback);
        self.session_dirty = true;
        let active = self.tabs.active;
        self.activate(active);
    }

    fn menu_action(&mut self, action: Action, id: u32) {
        let Some(tab) = self.tabs.get(id).cloned() else { return };
        match action {
            Action::NewRight => {
                let new = self.tabs.insert_right(id, HOME);
                self.activate(new);
            }
            Action::Reload => self.reload(id),
            Action::Duplicate => self.open(&tab.url),
            Action::Pin => {
                self.tabs.toggle_pin(id);
                self.session_dirty = true;
            }
            Action::Mute => {
                if let Some(t) = self.tabs.get_mut(id) {
                    t.muted = !t.muted;
                    self.session_dirty = true;
                }
                self.apply_mute();
            }
            Action::MuteSite => {
                if let Some(origin) = origin_of(&tab.url) {
                    self.store.toggle_muted_site(&origin);
                    self.apply_mute();
                }
            }
            Action::ReadLater => {
                self.store.add_reading(&tab.url, &tab.title);
                if self.panel {
                    self.send_panel();
                }
            }
            Action::Close => self.close(id),
            Action::CloseDuplicates => self.close_many(self.tabs.duplicates(id), id),
            Action::CloseOthers => self.close_many(self.tabs.others(id), id),
            Action::CloseRight => self.close_many(self.tabs.right_of(id), id),
            Action::Restore => unsafe {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            },
            Action::BookmarkAll => {
                self.store.add_favorites(self.tabs.list.iter().map(|t| (t.url.as_str(), t.title.as_str())));
                if self.panel {
                    self.send_panel();
                }
            }
        }
    }

    /// Envía el estado a la barra solo si cambió.
    pub fn refresh_ui(&mut self) {
        if !self.ui_ready || self.quitting {
            return;
        }
        let active = self.tabs.active;
        let live = self.live.get(&active);
        let (mut back, mut forward) = (BOOL::default(), BOOL::default());
        if let Some(l) = live {
            unsafe {
                let _ = l.view.web.CanGoBack(&mut back);
                let _ = l.view.web.CanGoForward(&mut forward);
            }
        }
        let current = self.tabs.get(active);
        let tabs: Vec<Value> = self
            .tabs
            .list
            .iter()
            .map(|t| {
                let home = is_home(&t.url);
                json!({
                    "id": t.id,
                    "title": t.title,
                    "url": if home { "" } else { t.url.as_str() },
                    "home": home,
                    "pinned": t.pinned,
                    "muted": self.is_muted(t.muted, &t.url),
                    "active": t.id == active,
                })
            })
            .collect();
        let state = json!({
            "type": "state",
            "tabs": tabs,
            "panel": self.panel,
            "vault": self.panel && self.passwords,
            "id": active,
            "home": current.is_some_and(|t| is_home(&t.url)),
            "url": current.map(|t| t.url.as_str()).filter(|u| !is_home(u)).unwrap_or(""),
            "zoom": current.map(|t| (t.zoom * 100.0).round() as u32).unwrap_or(100),
            "starred": current.is_some_and(|t| self.store.is_favorite(&t.url)),
            "back": back.as_bool(),
            "forward": forward.as_bool(),
            "loading": live.is_some_and(|l| l.loading),
            "blocked": live.map(|l| l.blocked.get()).unwrap_or(0),
            "adblock": self.adblock.get(),
        });
        let text = state.to_string();
        if text != self.last_state {
            self.send(&state);
            self.last_state = text;
        }
    }
}
