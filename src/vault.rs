//! Bóveda local de contraseñas: un único archivo cifrado con DPAPI, ligado al usuario de Windows.
//! Vive en la carpeta de datos, fuera de `perfil`. No pide contraseña maestra.
use serde::{Deserialize, Serialize};
use std::{fs, io, path::{Path, PathBuf}};

const FILE: &str = "boveda.dat";

#[derive(Serialize, Deserialize, Clone)]
pub struct Credential {
    pub origin: String,
    pub user: String,
    pub password: String,
}

/// Origen exacto `esquema://host[:puerto]`, igual que `location.origin`.
/// Solo http y https; el puerto por defecto se omite.
pub fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port: u16 = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#', '\\']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let (host, port) = if host_port.starts_with('[') {
        let end = host_port.find(']')? + 1;
        let tail = &host_port[end..];
        let port = if tail.is_empty() { None } else { Some(tail.strip_prefix(':')?) };
        (&host_port[..end], port)
    } else {
        match host_port.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_port, None),
        }
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control() || "%\"'<>".contains(c)) {
        return None;
    }
    let host = host.to_lowercase();
    match port.filter(|p| !p.is_empty()) {
        Some(p) => {
            let p: u16 = p.parse().ok()?;
            Some(if p == default_port { format!("{scheme}://{host}") } else { format!("{scheme}://{host}:{p}") })
        }
        None => Some(format!("{scheme}://{host}")),
    }
}

pub struct Vault {
    path: PathBuf,
}

impl Vault {
    pub fn new(data_dir: &Path) -> Self {
        Vault { path: data_dir.join(FILE) }
    }

    /// Si no se puede descifrar se informa el error y el archivo queda intacto.
    pub fn list(&self) -> Result<Vec<Credential>, String> {
        let sealed = match fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("No se pudo leer la bóveda: {e}")),
        };
        let plain = dpapi::unprotect(&sealed)?;
        serde_json::from_slice(&plain).map_err(|_| "La bóveda está dañada; no se ha modificado.".to_string())
    }

    /// Credenciales de ese origen exacto: ni subdominios, ni otro esquema o puerto.
    pub fn find(&self, origin: &str) -> Result<Vec<Credential>, String> {
        Ok(self.list()?.into_iter().filter(|c| c.origin == origin).collect())
    }

    /// Guarda o actualiza (mismo origen y usuario). Devuelve el origen normalizado.
    pub fn put(&self, site: &str, user: &str, password: &str) -> Result<String, String> {
        let site = site.trim();
        let url = if site.contains("://") { site.to_string() } else { format!("https://{site}") };
        let origin = origin_of(&url).ok_or("Sitio no válido: usa una dirección http o https.")?;
        if user.is_empty() || password.is_empty() {
            return Err("Faltan el usuario o la contraseña.".into());
        }
        let mut all = self.list()?;
        match all.iter_mut().find(|c| c.origin == origin && c.user == user) {
            Some(c) => c.password = password.into(),
            None => all.push(Credential { origin: origin.clone(), user: user.into(), password: password.into() }),
        }
        self.write(&all)?;
        Ok(origin)
    }

    pub fn remove(&self, origin: &str, user: &str) -> Result<(), String> {
        let mut all = self.list()?;
        all.retain(|c| !(c.origin == origin && c.user == user));
        self.write(&all)
    }

    fn write(&self, all: &[Credential]) -> Result<(), String> {
        let plain = serde_json::to_vec(all).map_err(|e| e.to_string())?;
        let sealed = dpapi::protect(&plain)?;
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, sealed)
            .and_then(|_| fs::rename(&tmp, &self.path))
            .map_err(|e| format!("No se pudo guardar la bóveda: {e}"))
    }
}

#[cfg(windows)]
mod dpapi {
    use windows::core::w;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};

    const ENTROPY: &[u8] = b"Sleipnir.boveda.v1";
    const NO_UI: u32 = 0x1; // CRYPTPROTECT_UI_FORBIDDEN

    fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr() as *mut u8 }
    }

    /// Copia la salida de DPAPI y libera la memoria que reservó Windows.
    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let copy = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        copy
    }

    pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
        let (input, entropy) = (blob(data), blob(ENTROPY));
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptProtectData(&input, w!("Sleipnir"), Some(&entropy), None, None, NO_UI, &mut out)
                .map_err(|e| format!("Windows no pudo cifrar: {e}"))?;
            Ok(take(out))
        }
    }

    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
        let (input, entropy) = (blob(data), blob(ENTROPY));
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptUnprotectData(&input, None, Some(&entropy), None, None, NO_UI, &mut out)
                .map_err(|e| format!("Windows no pudo descifrar la bóveda (¿otro usuario o equipo?): {e}"))?;
            Ok(take(out))
        }
    }
}

#[cfg(not(windows))]
mod dpapi {
    pub fn protect(_: &[u8]) -> Result<Vec<u8>, String> {
        Err("DPAPI solo existe en Windows".into())
    }
    pub fn unprotect(_: &[u8]) -> Result<Vec<u8>, String> {
        Err("DPAPI solo existe en Windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_origin() {
        let o = |u| origin_of(u);
        assert_eq!(o("https://Example.com:443/a?b#c").as_deref(), Some("https://example.com"));
        assert_eq!(o("http://example.com:80").as_deref(), Some("http://example.com"));
        assert_eq!(o("https://example.com:8443/x").as_deref(), Some("https://example.com:8443"));
        assert_eq!(o("https://a.com@evil.com/").as_deref(), Some("https://evil.com"));
        assert_eq!(o("https://evil.com\\@a.com/").as_deref(), Some("https://evil.com"));
        assert_eq!(o("http://[::1]:3000/").as_deref(), Some("http://[::1]:3000"));
        assert_ne!(o("https://example.com"), o("http://example.com"));
        assert_ne!(o("https://example.com"), o("https://www.example.com"));
        assert_eq!(o("file:///c:/x"), None);
        assert_eq!(o("data:text/html,x"), None);
        assert_eq!(o("https://"), None);
        assert_eq!(o("https://a b.com"), None);
    }

    #[cfg(windows)]
    #[test]
    fn encrypted_round_trip() {
        let dir = std::env::temp_dir().join(format!("sleipnir-boveda-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let v = Vault::new(&dir);
        v.put("example.com", "ana", "secreto-123").unwrap();
        v.put("https://example.com/login", "ana", "secreto-456").unwrap();
        assert_eq!(v.find("https://example.com").unwrap().len(), 1);
        assert_eq!(v.find("https://example.com").unwrap()[0].password, "secreto-456");
        assert!(v.find("http://example.com").unwrap().is_empty());
        let raw = fs::read(dir.join(FILE)).unwrap();
        assert!(!raw.windows(7).any(|w| w == b"secreto"));
        v.remove("https://example.com", "ana").unwrap();
        assert!(v.list().unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
