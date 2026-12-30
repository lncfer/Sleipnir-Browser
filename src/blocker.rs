//! Bloqueador ligero: dominios (con subdominios), fragmentos de URL y excepciones.
use std::collections::HashSet;

const DOMAINS: &str = "doubleclick.net googlesyndication.com googleadservices.com google-analytics.com
googletagmanager.com googletagservices.com adservice.google.com adnxs.com adsrvr.org adform.net
adcolony.com applovin.com unityads.unity3d.com amazon-adsystem.com criteo.com criteo.net taboola.com
outbrain.com mgid.com revcontent.com popads.net popcash.net propellerads.com exoclick.com trafficjunky.net
pubmatic.com rubiconproject.com openx.net casalemedia.com smartadserver.com yieldmo.com sharethrough.com
indexww.com bidswitch.net 33across.com teads.tv media.net zedo.com scorecardresearch.com quantserve.com
hotjar.com mixpanel.com segment.io fullstory.com mouseflow.com clarity.ms moatads.com adsafeprotected.com
serving-sys.com demdex.net bluekai.com krxd.net chartbeat.com connect.facebook.net ads-twitter.com
analytics.tiktok.com ads.linkedin.com mc.yandex.ru";

const FRAGMENTS: &[&str] = &[
    "youtube.com/pagead/",
    "youtube.com/api/stats/ads",
    "youtube.com/ptracking",
    "youtube.com/get_midroll_",
    "facebook.com/tr?",
    "google.com/pagead/",
];

#[derive(Default)]
pub struct Blocker {
    blocked: HashSet<String>,
    allowed: HashSet<String>,
}

impl Blocker {
    pub fn new(extra_rules: &str) -> Self {
        let mut b = Blocker::default();
        b.blocked.extend(DOMAINS.split_whitespace().map(str::to_string));
        for line in extra_rules.lines() {
            b.add_rule(line);
        }
        b
    }

    /// Admite `||dominio^`, `@@||dominio^`, líneas tipo hosts y dominios sueltos.
    /// Las reglas con rutas u opciones (`$...`) se ignoran.
    fn add_rule(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['!', '#', '[']) {
            return;
        }
        let (allow, rest) = match line.strip_prefix("@@") {
            Some(r) => (true, r),
            None => (false, line),
        };
        let domain = if let Some(r) = rest.strip_prefix("||") {
            r.strip_suffix('^').unwrap_or("")
        } else {
            let mut parts = rest.split_whitespace();
            match (parts.next(), parts.next()) {
                (Some("0.0.0.0" | "127.0.0.1"), Some(d)) => d,
                (Some(d), None) => d,
                _ => "",
            }
        };
        let valid = domain.contains('.')
            && domain.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'));
        if valid {
            let set = if allow { &mut self.allowed } else { &mut self.blocked };
            set.insert(domain.to_ascii_lowercase());
        }
    }

    pub fn is_blocked(&self, url: &str) -> bool {
        let Some((scheme, rest)) = url.split_once("://") else { return false };
        if !matches!(scheme, "http" | "https" | "ws" | "wss") {
            return false;
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = authority.rsplit('@').next().unwrap_or("");
        let host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
        if suffix_in(&self.allowed, &host) {
            return false;
        }
        suffix_in(&self.blocked, &host) || {
            // Solo host + ruta, para no bloquear URLs que citen otra en sus parámetros.
            let bare = host.strip_prefix("www.").unwrap_or(&host);
            let tail = &rest[authority.len()..];
            let target = format!("{bare}{tail}");
            FRAGMENTS.iter().any(|f| target.starts_with(f))
        }
    }
}

fn suffix_in(set: &HashSet<String>, mut host: &str) -> bool {
    loop {
        if set.contains(host) {
            return true;
        }
        match host.split_once('.') {
            Some((_, parent)) => host = parent,
            None => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_domains_and_subdomains_only() {
        let b = Blocker::new("");
        assert!(b.is_blocked("https://stats.g.doubleclick.net/x"));
        assert!(b.is_blocked("https://www.youtube.com/pagead/abc"));
        assert!(!b.is_blocked("https://notdoubleclick.net/"));
        assert!(!b.is_blocked("https://example.com/?u=doubleclick.net"));
        assert!(!b.is_blocked("data:text/plain,hi"));
    }

    #[test]
    fn custom_rules() {
        let b = Blocker::new("! c\n||ads.test^\n0.0.0.0 track.test\n@@||criteo.com^\n||x.test^$script");
        assert!(b.is_blocked("https://a.ads.test/"));
        assert!(b.is_blocked("http://track.test:80/p"));
        assert!(!b.is_blocked("https://criteo.com/"));
        assert!(!b.is_blocked("https://x.test/"));
    }
}
