//! La app del PC que corresponde a una app del celular (para abrir ahí una
//! notificación): WhatsApp → ZapZap o WhatsApp Web, Discord → Discord…
//!
//! Se busca en los `.desktop` del sistema, de Flatpak y del usuario, por el
//! nombre de la app del celular. Se dejan fuera las entradas que puso el
//! propio Encaje y las de Android dentro del PC (Waydroid, Playnix): para eso
//! es mejor la del celular de verdad.

use std::path::{Path, PathBuf};

/// Lo que de un nombre de paquete no dice qué app es.
const GENERIC: &[&str] = &["android", "app", "apps", "mobile", "client", "lite", "messenger", "launcher", "browser", "free", "pro"];
const SKIP_PREFIXES: &[&str] = &["encaje-app-", "waydroid.", "playnix.", "dev.encaje"];

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
    let mut out = vec![data_home.join("applications"), data_home.join("flatpak/exports/share/applications")];
    let system = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    out.extend(system.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join("applications")));
    out.push("/var/lib/flatpak/exports/share/applications".into());
    out.dedup();
    out
}

struct Entry {
    path: PathBuf,
    id: String,
    name: String,
    keywords: Vec<String>,
    wm_class: String,
}

fn parse(path: &Path) -> Option<Entry> {
    let text = std::fs::read_to_string(path).ok()?;
    let (mut name, mut keywords, mut wm_class) = (None, Vec::new(), String::new());
    let mut in_main = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        match k.trim() {
            "Name" => name = Some(v.trim().to_owned()),
            "Keywords" => keywords = v.split(';').map(norm).filter(|k| !k.is_empty()).collect(),
            "StartupWMClass" => wm_class = norm(v),
            "Type" if v.trim() != "Application" => return None,
            "NoDisplay" | "Hidden" if v.trim() == "true" => return None,
            _ => {}
        }
    }
    let id = path.file_stem()?.to_string_lossy().into_owned();
    Some(Entry { path: path.to_owned(), id, name: name?, keywords, wm_class })
}

/// Qué tan bien calza una entrada con la app (0 = nada). Las palabras
/// clave solo cuentan con un nombre de marca (`brand`): «Mensajes» no debe
/// abrir Telegram, «WhatsApp» sí puede abrir ZapZap.
fn score(e: &Entry, keys: &[String], brand: bool) -> u8 {
    let name = norm(&e.name);
    let last = norm(e.id.rsplit('.').next().unwrap_or(&e.id));
    let mut best = 0;
    for k in keys {
        let s = if name == *k {
            4
        } else if last == *k || e.wm_class == *k || name.starts_with(k.as_str()) {
            3
        } else if brand && e.keywords.iter().any(|w| w == k) {
            2
        } else {
            0
        };
        best = best.max(s);
    }
    best
}

fn keys(label: &str, package: &str) -> Vec<String> {
    let mut keys = vec![norm(label)];
    if let Some(seg) = package.rsplit('.').find(|s| !GENERIC.contains(s)) {
        keys.push(norm(seg));
    }
    keys.retain(|k| k.chars().count() >= 4);
    keys.dedup();
    keys
}

fn best(entries: impl IntoIterator<Item = Entry>, label: &str, package: &str) -> Option<PathBuf> {
    let keys = keys(label, package);
    if keys.is_empty() {
        return None;
    }
    // La app se llama como su paquete (WhatsApp / com.whatsapp): es una marca.
    let brand = package.rsplit('.').any(|seg| norm(seg) == norm(label));
    entries
        .into_iter()
        .filter(|e| !SKIP_PREFIXES.iter().any(|p| e.id.starts_with(p)))
        .map(|e| (score(&e, &keys, brand), e))
        .filter(|(s, _)| *s > 0)
        .max_by_key(|(s, _)| *s)
        .map(|(_, e)| e.path)
}

/// El `.desktop` de la app del PC para esta app del celular, si hay una.
pub fn find(label: &str, package: &str) -> Option<PathBuf> {
    best(entries(), label, package)
}

/// Todas las apps del PC que se pueden elegir: (nombre, `.desktop`), por nombre.
pub fn all() -> Vec<(String, PathBuf)> {
    let mut list: Vec<(String, PathBuf)> = entries()
        .into_iter()
        .filter(|e| !SKIP_PREFIXES.iter().any(|p| e.id.starts_with(p)))
        .map(|e| (e.name, e.path))
        .collect();
    list.sort_by_key(|(n, _)| n.to_lowercase());
    list.dedup_by(|a, b| a.0 == b.0);
    list
}

/// El nombre que muestra el menú para un `.desktop`.
pub fn name_of(desktop: &Path) -> Option<String> {
    parse(desktop).map(|e| e.name)
}

fn entries() -> Vec<Entry> {
    let mut seen = std::collections::HashSet::new();
    dirs()
        .into_iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .flatten()
        .map(|f| f.path())
        .filter(|p| p.extension().is_some_and(|x| x == "desktop"))
        // El mismo id en dos carpetas: vale la primera (la del usuario).
        .filter(|p| seen.insert(p.file_name().map(|n| n.to_owned())))
        .filter_map(|p| parse(&p))
        .collect()
}

/// Abre la app del PC. `false` si no se pudo.
pub fn launch(desktop: &Path) -> bool {
    std::process::Command::new("gio")
        .arg("launch")
        .arg(desktop)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(id: &str, name: &str, kw: &str) -> Entry {
        Entry { path: PathBuf::from(id), id: id.into(), name: name.into(), keywords: kw.split(';').map(norm).filter(|k| !k.is_empty()).collect(), wm_class: String::new() }
    }

    #[test]
    fn picks_the_pc_app() {
        let list = || vec![
            e("com.rtosta.zapzap", "ZapZap", "WhatsApp;Chat;"),
            e("waydroid.com.whatsapp", "WhatsApp", ""),
            e("encaje-app-x-com.whatsapp", "WhatsApp", ""),
            e("com.discordapp.Discord", "Discord", ""),
            e("org.gnome.Calculator", "Calculadora", ""),
        ];
        assert_eq!(best(list(), "WhatsApp", "com.whatsapp"), Some(PathBuf::from("com.rtosta.zapzap")));
        assert_eq!(best(list(), "Discord", "com.discord"), Some(PathBuf::from("com.discordapp.Discord")));
        assert_eq!(best(list(), "Telegram", "org.telegram.messenger"), None);
        let mut l = list();
        l.push(e("org.telegram.desktop", "Telegram", "mensajes;chat;"));
        assert_eq!(best(l, "Mensajes", "com.google.android.apps.messaging"), None);
        // Nombres cortos no adivinan.
        assert_eq!(best(list(), "X", "com.x"), None);
        // Mejor el nombre exacto que una palabra clave.
        let mut l = list();
        l.push(e("brave-abc-Default", "WhatsApp Web", ""));
        assert_eq!(best(l, "WhatsApp", "com.whatsapp"), Some(PathBuf::from("brave-abc-Default")));
    }
}

#[cfg(test)]
#[test]
#[ignore]
fn real_desktop() {
    for (l, p) in [("WhatsApp", "com.whatsapp"), ("Discord", "com.discord"), ("Gmail", "com.google.android.gm"), ("Chrome", "com.android.chrome"), ("Brave", "com.brave.browser"), ("Telegram", "org.telegram.messenger"), ("Spotify", "com.spotify.music"), ("Claude", "com.anthropic.claude"), ("Mensajes", "com.google.android.apps.messaging"), ("Calendario", "com.samsung.android.calendar")] {
        println!("{l:12} → {:?}", find(l, p));
    }
}
