//! Persistencia en JSON dentro de %LOCALAPPDATA%\Sleipnir.
use crate::tabs::is_home;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{fs, path::PathBuf, time::{SystemTime, UNIX_EPOCH}};

const MAX_HISTORY: usize = 2000;

#[derive(Serialize, Deserialize, Clone)]
pub struct SavedTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub zoom: f64,
    #[serde(default)]
    pub muted: bool,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Session {
    pub tabs: Vec<SavedTab>,
    pub active: usize,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Entry {
    pub url: String,
    pub title: String,
    pub time: u64,
}

pub struct Store {
    pub dir: PathBuf,
    /// Orden cronológico: lo más nuevo al final.
    pub history: Vec<Entry>,
    pub favorites: Vec<Entry>,
    pub reading: Vec<Entry>,
    /// Orígenes silenciados desde el menú de pestaña.
    pub muted_sites: Vec<String>,
    history_dirty: bool,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl Store {
    pub fn open() -> Self {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        // Conserva los datos de versiones anteriores, que usaban la carpeta "Ligero".
        let (old, mut dir) = (base.join("Ligero"), base.join("Sleipnir"));
        if !dir.exists() && old.exists() && fs::rename(&old, &dir).is_err() {
            dir = old; // en uso: se sigue con la anterior y se migrará en otro arranque
        }
        let _ = fs::create_dir_all(&dir);
        let mut store = Store {
            dir,
            history: Vec::new(),
            favorites: Vec::new(),
            reading: Vec::new(),
            muted_sites: Vec::new(),
            history_dirty: false,
        };
        store.history = store.load("historial.json");
        store.favorites = store.load("favoritos.json");
        store.reading = store.load("lectura.json");
        store.muted_sites = store.load("silenciados.json");
        store
    }

    /// Si un archivo está dañado lo aparta como .bak en vez de sobrescribirlo.
    pub fn load<T: DeserializeOwned + Default>(&self, name: &str) -> T {
        let path = self.dir.join(name);
        let Ok(bytes) = fs::read(&path) else { return T::default() };
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            let _ = fs::rename(&path, path.with_extension("bak"));
            T::default()
        })
    }

    /// Escritura atómica: un corte de luz no deja el archivo a medias.
    pub fn save<T: Serialize>(&self, name: &str, value: &T) -> bool {
        let tmp = self.dir.join(format!("{name}.tmp"));
        serde_json::to_vec(value)
            .ok()
            .and_then(|b| fs::write(&tmp, b).ok())
            .and_then(|_| fs::rename(&tmp, self.dir.join(name)).ok())
            .is_some()
    }

    pub fn visit(&mut self, url: &str, title: &str) {
        if !url.starts_with("http") || is_home(url) {
            return;
        }
        match self.history.last_mut() {
            Some(last) if last.url == url => {
                if last.title == title {
                    return;
                }
                last.title = title.to_string();
            }
            _ => self.history.push(Entry { url: url.into(), title: title.into(), time: now() }),
        }
        if self.history.len() > MAX_HISTORY {
            self.history.drain(..self.history.len() - MAX_HISTORY);
        }
        self.history_dirty = true;
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        self.history_dirty = true;
    }

    pub fn flush(&mut self) {
        if self.history_dirty && self.save("historial.json", &self.history) {
            self.history_dirty = false;
        }
    }

    pub fn is_favorite(&self, url: &str) -> bool {
        self.favorites.iter().any(|f| f.url == url)
    }

    pub fn toggle_favorite(&mut self, url: &str, title: &str) {
        if self.is_favorite(url) {
            self.favorites.retain(|f| f.url != url);
        } else {
            self.favorites.push(Entry { url: url.into(), title: title.into(), time: now() });
        }
        self.save("favoritos.json", &self.favorites);
    }

    /// Añade a favoritos las que falten, con una sola escritura.
    pub fn add_favorites<'a>(&mut self, pages: impl Iterator<Item = (&'a str, &'a str)>) {
        for (url, title) in pages {
            if !is_home(url) && !self.is_favorite(url) {
                self.favorites.push(Entry { url: url.into(), title: title.into(), time: now() });
            }
        }
        self.save("favoritos.json", &self.favorites);
    }

    pub fn add_reading(&mut self, url: &str, title: &str) {
        if !is_home(url) && !self.reading.iter().any(|e| e.url == url) {
            self.reading.push(Entry { url: url.into(), title: title.into(), time: now() });
            self.save("lectura.json", &self.reading);
        }
    }

    pub fn remove_reading(&mut self, url: &str) {
        self.reading.retain(|e| e.url != url);
        self.save("lectura.json", &self.reading);
    }

    pub fn is_muted_site(&self, origin: &str) -> bool {
        self.muted_sites.iter().any(|s| s == origin)
    }

    pub fn toggle_muted_site(&mut self, origin: &str) {
        if self.is_muted_site(origin) {
            self.muted_sites.retain(|s| s != origin);
        } else {
            self.muted_sites.push(origin.into());
        }
        self.save("silenciados.json", &self.muted_sites);
    }
}
