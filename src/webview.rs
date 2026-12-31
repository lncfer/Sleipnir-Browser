//! Envoltorios mínimos sobre WebView2.
use crate::app::{Cmd, Key};
use crate::blocker::Blocker;
use crate::tabs::is_home;
use crate::window::post;
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
// Import explícito: tiene prioridad sobre el alias `Result<T>` que trae `webview2_com::*`.
use std::result::Result;
use std::sync::mpsc;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::core::{w, Interface, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_POINTER, HWND};
use windows::Win32::System::Com::IStream;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows::Win32::UI::Shell::SHCreateMemStream;

const NEW_TAB: &str = include_str!("newtab.html");

pub fn environment(data_dir: &Path) -> Result<ICoreWebView2Environment, String> {
    // Menos procesos de renderizado = menos RAM.
    std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", "--renderer-process-limit=3");
    let dir = HSTRING::from(data_dir.join("perfil").as_os_str());
    let (tx, rx) = mpsc::channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &dir, None::<&ICoreWebView2EnvironmentOptions>, &handler)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |code, env| {
            code?;
            let _ = tx.send(env.ok_or_else(|| windows::core::Error::from(E_POINTER)));
            Ok(())
        }),
    )
    .map_err(|e| format!("No se pudo iniciar WebView2. ¿Está instalado el Runtime?\n{e:?}"))?;
    rx.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())
}

pub struct View {
    pub controller: ICoreWebView2Controller,
    pub web: ICoreWebView2,
}

impl View {
    pub fn new(env: &ICoreWebView2Environment, hwnd: HWND) -> Result<View, String> {
        let env = env.clone();
        let (tx, rx) = mpsc::channel();
        CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                env.CreateCoreWebView2Controller(hwnd, &handler).map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |code, controller| {
                code?;
                let _ = tx.send(controller.ok_or_else(|| windows::core::Error::from(E_POINTER)));
                Ok(())
            }),
        )
        .map_err(|e| format!("No se pudo crear la vista web: {e:?}"))?;
        let controller = rx.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        unsafe {
            let web = match controller.CoreWebView2() {
                Ok(w) => w,
                Err(e) => return Err(format!("No se pudo obtener CoreWebView2: {e:?}")),
            };
            if let Ok(c2) = controller.cast::<ICoreWebView2Controller2>() {
                let _ = c2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 255, R: 22, G: 22, B: 26 });
            }
            if let Ok(w13) = web.cast::<ICoreWebView2_13>() {
                if let Ok(profile) = w13.Profile() {
                    let _ = profile.SetPreferredColorScheme(COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK);
                }
            }
            if let Ok(s) = web.Settings() {
                let _ = s.SetIsStatusBarEnabled(false);
            }
            Ok(View { controller, web })
        }
    }

    pub fn navigate(&self, url: &str) {
        unsafe {
            let _ = self.web.Navigate(&HSTRING::from(url));
        }
    }

    pub fn script(&self, js: &str) {
        unsafe {
            let _ = self.web.ExecuteScript(&HSTRING::from(js), None::<&ICoreWebView2ExecuteScriptCompletedHandler>);
        }
    }

    /// Ejecuta JavaScript y entrega el resultado (en JSON). No requiere mensajes web.
    pub fn eval(&self, js: &str, done: impl FnOnce(String) + 'static) {
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |code, json| {
            done(if code.is_ok() { json } else { String::new() });
            Ok(())
        }));
        unsafe {
            let _ = self.web.ExecuteScript(&HSTRING::from(js), &handler);
        }
    }

    /// Dirección real del documento, según WebView2.
    pub fn source(&self) -> String {
        let mut url = PWSTR::null();
        unsafe {
            if self.web.Source(&mut url).is_err() {
                return String::new();
            }
        }
        take_pwstr(url)
    }

    pub fn set_muted(&self, muted: bool) {
        unsafe {
            if let Ok(w8) = self.web.cast::<ICoreWebView2_8>() {
                let _ = w8.SetIsMuted(muted);
            }
        }
    }

    pub fn playing_audio(&self) -> bool {
        let mut playing = BOOL::default();
        unsafe {
            if let Ok(w8) = self.web.cast::<ICoreWebView2_8>() {
                let _ = w8.IsDocumentPlayingAudio(&mut playing);
            }
        }
        playing.as_bool()
    }

    /// Congela una pestaña oculta: deja de usar CPU y libera memoria.
    pub fn suspend(&self) {
        unsafe {
            if let Ok(w19) = self.web.cast::<ICoreWebView2_19>() {
                let _ = w19.SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
            }
            if let Ok(w3) = self.web.cast::<ICoreWebView2_3>() {
                let _ = w3.TrySuspend(&TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(()))));
            }
        }
    }

    pub fn resume(&self) {
        unsafe {
            if let Ok(w3) = self.web.cast::<ICoreWebView2_3>() {
                let _ = w3.Resume();
            }
            if let Ok(w19) = self.web.cast::<ICoreWebView2_19>() {
                let _ = w19.SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
            }
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = self.controller.Close();
        }
    }
}

fn down(vk: u16) -> bool {
    unsafe { GetKeyState(vk as i32) < 0 }
}

fn shortcut(vk: u32) -> Option<Key> {
    if vk == 0x7A {
        return Some(Key::Fullscreen); // F11
    }
    if !down(VK_CONTROL.0) || down(VK_MENU.0) {
        return None; // AltGr (Ctrl+Alt) queda libre para escribir
    }
    Some(match vk {
        0x54 => Key::NewTab,
        0x57 => Key::CloseTab,
        0x4C => Key::Address,
        0x44 => Key::Favorite,
        0x48 => Key::Panel,
        0x52 if !down(VK_SHIFT.0) => Key::Reload, // Ctrl+Shift+R sigue siendo recarga forzada
        0x09 if down(VK_SHIFT.0) => Key::PrevTab,
        0x09 => Key::NextTab,
        0xBB | 0x6B => Key::ZoomIn,
        0xBD | 0x6D => Key::ZoomOut,
        0x30 | 0x60 => Key::ZoomReset,
        _ => return None,
    })
}

pub fn keyboard(view: &View) -> windows::core::Result<()> {
    let handler = AcceleratorKeyPressedEventHandler::create(Box::new(|_, args| {
        let Some(args) = args else { return Ok(()) };
        unsafe {
            let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
            let mut vk = 0u32;
            args.KeyEventKind(&mut kind)?;
            args.VirtualKey(&mut vk)?;
            if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN {
                if let Some(key) = shortcut(vk) {
                    args.SetHandled(true)?;
                    post(Cmd::Key(key));
                }
            }
        }
        Ok(())
    }));
    unsafe {
        let mut token = Default::default();
        view.controller.add_AcceleratorKeyPressed(&handler, &mut token)
    }
}

/// Mensajes de la interfaz. Solo se conecta a la vista de la barra, nunca a las páginas.
pub fn messages(view: &View) -> windows::core::Result<()> {
    let handler = WebMessageReceivedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            let mut text = PWSTR::null();
            unsafe { args.TryGetWebMessageAsString(&mut text)? };
            post(Cmd::Ui(take_pwstr(text)));
        }
        Ok(())
    }));
    unsafe {
        let mut token = Default::default();
        view.web.add_WebMessageReceived(&handler, &mut token)
    }
}

/// Conecta los eventos de una pestaña y el bloqueador.
pub fn tab_events(
    view: &View,
    id: u32,
    env: &ICoreWebView2Environment,
    blocker: Rc<Blocker>,
    enabled: Rc<Cell<bool>>,
    count: Rc<Cell<u32>>,
) -> windows::core::Result<()> {
    let web = &view.web;
    let mut token = Default::default();
    unsafe {
        web.Settings()?.SetIsWebMessageEnabled(false)?;

        web.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        let env = env.clone();
        web.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut uri = PWSTR::null();
                args.Request()?.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                if is_home(&uri) {
                    // Nueva pestaña: se sirve desde el ejecutable, con o sin bloqueador.
                    let page = SHCreateMemStream(Some(NEW_TAB.as_bytes()));
                    let response = env.CreateWebResourceResponse(
                        page.as_ref(), 200, w!("OK"), w!("Content-Type: text/html; charset=utf-8"))?;
                    args.SetResponse(&response)?;
                } else if enabled.get() && blocker.is_blocked(&uri) {
                    let response = env.CreateWebResourceResponse(None::<&IStream>, 403, w!("Blocked"), w!(""))?;
                    args.SetResponse(&response)?;
                    count.set(count.get().saturating_add(1));
                }
                Ok(())
            })),
            &mut token,
        )?;

        web.add_DocumentTitleChanged(
            &DocumentTitleChangedEventHandler::create(Box::new(move |_, _| {
                post(Cmd::Changed(id));
                Ok(())
            })),
            &mut token,
        )?;
        web.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |_, _| {
                post(Cmd::Changed(id));
                Ok(())
            })),
            &mut token,
        )?;
        web.add_HistoryChanged(
            &HistoryChangedEventHandler::create(Box::new(move |_, _| {
                post(Cmd::Changed(id));
                Ok(())
            })),
            &mut token,
        )?;
        web.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, _| {
                post(Cmd::Loading(id, true));
                Ok(())
            })),
            &mut token,
        )?;
        web.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, _| {
                post(Cmd::Loading(id, false));
                Ok(())
            })),
            &mut token,
        )?;
        web.add_ContainsFullScreenElementChanged(
            &ContainsFullScreenElementChangedEventHandler::create(Box::new(move |sender, _| {
                if let Some(web) = sender {
                    let mut on = BOOL::default();
                    web.ContainsFullScreenElement(&mut on)?;
                    post(Cmd::ElementFullscreen(id, on.as_bool()));
                }
                Ok(())
            })),
            &mut token,
        )?;
        web.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                post(Cmd::Close(id));
                Ok(())
            })),
            &mut token,
        )?;
        web.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else { return Ok(()) };
                // Ventanas emergentes con tamaño (p. ej. inicios de sesión) se dejan nativas.
                let mut sized = BOOL::default();
                args.WindowFeatures()?.HasSize(&mut sized)?;
                if !sized.as_bool() {
                    let mut uri = PWSTR::null();
                    args.Uri(&mut uri)?;
                    args.SetHandled(true)?;
                    post(Cmd::Open(take_pwstr(uri)));
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.controller.add_ZoomFactorChanged(
            &ZoomFactorChangedEventHandler::create(Box::new(move |sender, _| {
                if let Some(c) = sender {
                    let mut z = 1.0;
                    c.ZoomFactor(&mut z)?;
                    post(Cmd::Zoomed(id, z));
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    keyboard(view)
}
