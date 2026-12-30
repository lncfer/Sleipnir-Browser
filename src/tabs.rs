//! Modelo de pestañas (sin dependencias). Invariante: las fijadas van primero.

pub const HOME: &str = "https://www.google.com";

#[derive(Debug, Clone, PartialEq)]
pub struct Tab {
    pub id: u32,
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub zoom: f64,
}

#[derive(Debug, Default)]
pub struct Tabs {
    pub list: Vec<Tab>,
    pub active: u32,
    next_id: u32,
}

impl Tabs {
    /// Añade una pestaña al final de su grupo y devuelve su id (no la activa).
    pub fn add(&mut self, url: &str, title: &str, pinned: bool, zoom: f64) -> u32 {
        self.next_id += 1;
        let tab = Tab {
            id: self.next_id,
            url: url.to_string(),
            title: title.to_string(),
            pinned,
            zoom: clamp_zoom(zoom),
        };
        let at = if pinned { self.pinned_count() } else { self.list.len() };
        self.list.insert(at, tab);
        self.next_id
    }

    pub fn pinned_count(&self) -> usize {
        self.list.iter().filter(|t| t.pinned).count()
    }

    pub fn index(&self, id: u32) -> Option<usize> {
        self.list.iter().position(|t| t.id == id)
    }

    pub fn get(&self, id: u32) -> Option<&Tab> {
        self.list.iter().find(|t| t.id == id)
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut Tab> {
        self.list.iter_mut().find(|t| t.id == id)
    }

    /// Cierra una pestaña. Si era la activa, activa la vecina. Nunca deja la lista vacía.
    pub fn close(&mut self, id: u32) {
        let Some(i) = self.index(id) else { return };
        self.list.remove(i);
        if self.list.is_empty() {
            self.active = self.add(HOME, "Nueva pestaña", false, 1.0);
        } else if self.active == id {
            self.active = self.list[i.min(self.list.len() - 1)].id;
        }
    }

    pub fn toggle_pin(&mut self, id: u32) {
        let Some(i) = self.index(id) else { return };
        let mut tab = self.list.remove(i);
        tab.pinned = !tab.pinned;
        // Fijar: al final de las fijadas. Desfijar: primera de las normales.
        let at = self.pinned_count();
        self.list.insert(at, tab);
    }

    /// Id de la pestaña siguiente (step = 1) o anterior (step = -1), en círculo.
    pub fn neighbor(&self, step: isize) -> u32 {
        let len = self.list.len() as isize;
        if len == 0 {
            return self.active;
        }
        let i = self.index(self.active).unwrap_or(0) as isize;
        self.list[(i + step).rem_euclid(len) as usize].id
    }
}

pub fn clamp_zoom(z: f64) -> f64 {
    if z.is_finite() {
        z.clamp(0.25, 4.0)
    } else {
        1.0
    }
}

/// Convierte lo escrito en la barra de direcciones en una URL o en una búsqueda.
pub fn resolve_input(input: &str) -> String {
    let s = input.trim();
    if s.is_empty() {
        return HOME.to_string();
    }
    let lower = s.to_ascii_lowercase();
    if ["http://", "https://", "file://", "about:"].iter().any(|p| lower.starts_with(p)) {
        return s.to_string();
    }
    let host = s.split(['/', '?', '#']).next().unwrap_or("");
    let looks_like_host = !s.contains(char::is_whitespace)
        && (host.starts_with("localhost") || (host.contains('.') && !host.ends_with('.')));
    if looks_like_host {
        return format!("https://{s}");
    }
    let mut q = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => q.push(b as char),
            b' ' => q.push('+'),
            _ => q.push_str(&format!("%{b:02X}")),
        }
    }
    format!("{HOME}/search?q={q}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(t: &Tabs) -> Vec<u32> {
        t.list.iter().map(|x| x.id).collect()
    }

    #[test]
    fn pinned_stay_first() {
        let mut t = Tabs::default();
        let a = t.add("a", "", false, 1.0);
        let b = t.add("b", "", false, 1.0);
        let c = t.add("c", "", false, 1.0);
        t.toggle_pin(c);
        assert_eq!(order(&t), vec![c, a, b]);
        t.toggle_pin(b);
        assert_eq!(order(&t), vec![c, b, a]);
        t.toggle_pin(c);
        assert_eq!(order(&t), vec![b, c, a]);
    }

    #[test]
    fn close_picks_neighbor_and_never_empties() {
        let mut t = Tabs::default();
        let a = t.add("a", "", false, 1.0);
        let b = t.add("b", "", false, 1.0);
        t.active = b;
        t.close(b);
        assert_eq!(t.active, a);
        t.close(a);
        assert_eq!(t.list.len(), 1);
        assert_eq!(t.list[0].url, HOME);
    }

    #[test]
    fn neighbor_wraps() {
        let mut t = Tabs::default();
        let a = t.add("a", "", false, 1.0);
        let b = t.add("b", "", false, 1.0);
        t.active = b;
        assert_eq!(t.neighbor(1), a);
        assert_eq!(t.neighbor(-1), a);
    }

    #[test]
    fn address_bar() {
        assert_eq!(resolve_input("example.com/x"), "https://example.com/x");
        assert_eq!(resolve_input("http://a.b"), "http://a.b");
        assert_eq!(resolve_input("hola mundo"), "https://www.google.com/search?q=hola+mundo");
        assert_eq!(resolve_input("javascript:alert(1)"), "https://www.google.com/search?q=javascript%3Aalert%281%29");
        assert_eq!(resolve_input("  "), HOME);
    }
}
