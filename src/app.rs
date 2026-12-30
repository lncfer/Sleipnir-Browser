//! Estado del navegador y ejecución de comandos.
use crate::blocker::Blocker;
use crate::storage::{SavedTab, Session, Store};
use crate::tabs::{clamp_zoom, resolve_input, Tabs, HOME};
use crate::webview::{self, View};
use crate::window::Fullscreen;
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
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, GetClientRect, IsIconic};

/// Máximo de pestañas cargadas a la vez; el resto se recarga al volver a ellas.
const MAX_LIVE: usize = 4;
const SUSPEND_AFTER: Duration = Duration::from_secs(60);
const TOOLBAR_HEIGHT: i32 = 80;
const ZOOM_STEPS: [f64; 14] = [0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 3.0, 4.0];

#[derive(Clone, Copy)]
pub enum Key { NewTab, CloseTab, Address, Favorite, Panel, NextTab, PrevTab, ZoomIn, ZoomOut, ZoomReset, Fullscreen }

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
            }
        }
    }

    fn active_view(&self) -> Option<&View> {
        self.live.get(&self.tabs.active).map(|l| &l.view)
    }

    fn focus_page(&self) {
        if let Some(v) = self.active_view() {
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
                    .map(|t| SavedTab { url: t.url.clone(), title: t.title.clone(), pinned: t.pinned, zoom: t.zoom })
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
        if let Some(t) = self.tabs.get(self.tabs.active) {
            self.store.toggle_favorite(&t.url, &t.title);
        }
        if self.panel {
            self.send_panel();
        }
    }

    fn toggle_panel(&mut self) {
        self.panel = !self.panel && !self.is_fullscreen();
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
            Key::Panel => self.toggle_panel(),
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
            "duplicate" => {
                if let Some(url) = self.tabs.get(id).map(|t| t.url.clone()) {
                    self.open(&url);
                }
            }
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
            "reload" => {
                if let Some(v) = self.active_view() {
                    unsafe {
                        let _ = v.web.Reload();
                    }
                }
            }
            "zoomIn" => self.set_zoom(1),
            "zoomOut" => self.set_zoom(-1),
            "zoomReset" => self.set_zoom(0),
            "star" => self.toggle_favorite(),
            "panel" => self.toggle_panel(),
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
        self.send(&json!({ "type": "panel", "favorites": self.store.favorites, "history": history }));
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
            .map(|t| json!({ "id": t.id, "title": t.title, "url": t.url, "pinned": t.pinned, "active": t.id == active }))
            .collect();
        let state = json!({
            "type": "state",
            "tabs": tabs,
            "panel": self.panel,
            "url": current.map(|t| t.url.as_str()).unwrap_or(""),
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
