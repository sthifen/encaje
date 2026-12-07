//! Las apps del celular en el menú y en el dock (`encaje --integrar`).
//!
//! Por cada app del cajón del celular se crea un acceso directo normal de
//! freedesktop (`~/.local/share/applications`), con su icono y una marca de
//! teléfono en la esquina. Así salen en el menú de cualquier escritorio, se
//! buscan con su nombre y se pueden fijar en el dock. En GNOME van juntas en
//! una carpeta con el nombre del aparato.
//!
//! La ventana de cada app (`app_window`) se identifica con el mismo nombre
//! que su acceso directo (`app_id`), para que el dock la reconozca.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result};

use crate::app_window;

const PREFIX: &str = "encaje-app-";

/// Un nombre corto y seguro para la serie del aparato (va en nombres de archivo).
pub fn short_serial(serial: &str) -> String {
    serial.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase()
}

/// El nombre del acceso directo y el `app_id` de la ventana de esa app.
pub fn app_id(serial: &str, package: &str) -> String {
    format!("{PREFIX}{}-{package}", short_serial(serial))
}

fn data_home() -> Result<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .context("sin HOME")
}

/// El programa que abren los accesos directos: el AppImage si se corre desde
/// uno (su ruta dentro del montaje cambia cada vez), si no este binario.
fn program() -> Result<PathBuf> {
    if let Some(a) = std::env::var_os("APPIMAGE") {
        return Ok(PathBuf::from(a));
    }
    Ok(crate::self_exe()?)
}

/// `encaje --integrar`: crea o pone al día los accesos directos de los
/// aparatos conectados. Las apps que ya no están se borran.
pub fn run() -> Result<()> {
    // Por WiFi es el mismo aparato que ya se integró por cable (los accesos
    // guardan la serie USB y wireless::resolve la traduce).
    for serial in app_window::devices()?.into_iter().filter(|s| !crate::wireless::is_wifi_serial(s)) {
        match device(&serial) {
            Ok(n) => println!("{serial}: {n} apps en el menú"),
            Err(e) => eprintln!("{serial}: {e:#}"),
        }
    }
    refresh_caches();
    Ok(())
}

/// `encaje --desintegrar`: quita todo lo que puso `--integrar`.
pub fn remove_all() -> Result<()> {
    let data = data_home()?;
    let mut serials = std::collections::BTreeSet::new();
    for (dir, ext) in [(data.join("applications"), "desktop"), (data.join("icons/hicolor/128x128/apps"), "png")] {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(rest) = name.strip_prefix(PREFIX).and_then(|r| r.strip_suffix(&format!(".{ext}"))) {
                if let Some((sid, _)) = rest.split_once('-') {
                    serials.insert(sid.to_owned());
                }
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    for sid in serials {
        gnome_folder(&sid, None);
    }
    refresh_caches();
    Ok(())
}

fn device(serial: &str) -> Result<usize> {
    let name = app_window::device_name(serial);
    let apps = app_window::list(serial)?;
    let icons = app_window::icons(serial);
    let tablet = app_window::is_tablet(serial);
    let data = data_home()?;
    let apps_dir = data.join("applications");
    let icon_dir = data.join("icons/hicolor/128x128/apps");
    std::fs::create_dir_all(&apps_dir)?;
    std::fs::create_dir_all(&icon_dir)?;
    let exe = program()?;
    let sid = short_serial(serial);
    let mut keep = std::collections::HashSet::new();

    for a in &apps {
        // La app Android de Encaje no va al menú: se llama igual que Encaje
        // del PC y abrirla en una ventana no sirve de nada.
        if a.package == "dev.encaje" {
            continue;
        }
        let id = app_id(serial, &a.package);
        keep.insert(id.clone());
        let icon_name = match icons.as_ref().map(|d| d.join(format!("{}.png", a.package))).filter(|p| p.exists()) {
            Some(src) => match badge(&src, &icon_dir.join(format!("{id}.png")), tablet) {
                Ok(()) => id.clone(),
                Err(e) => {
                    tracing::warn!("icono de {}: {e:#}", a.package);
                    "phone".into()
                }
            },
            None => if tablet { "tablet" } else { "phone" }.into(),
        };
        let entry = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name={name_app}\n\
             GenericName={name_app} ({device})\n\
             Comment={name_app} de {device}, en una ventana del PC\n\
             Exec=env ANDROID_SERIAL={serial} {exe} --app {pkg}\n\
             Icon={icon_name}\n\
             Terminal=false\n\
             Categories=X-Encaje-{sid};\n\
             Keywords={pkg};Android;Encaje;\n\
             StartupWMClass={id}\n\
             X-Encaje-Serial={serial}\n",
            name_app = escape(&a.label),
            device = escape(&name),
            exe = quote(&exe),
            pkg = a.package,
        );
        let path = apps_dir.join(format!("{id}.desktop"));
        if std::fs::read_to_string(&path).ok().as_deref() != Some(entry.as_str()) {
            std::fs::write(&path, entry)?;
        }
    }

    // Las que se desinstalaron del celular.
    let mine = format!("{PREFIX}{sid}-");
    for (dir, ext) in [(&apps_dir, "desktop"), (&icon_dir, "png")] {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if let Some(id) = n.strip_suffix(&format!(".{ext}")) {
                if id.starts_with(&mine) && !keep.contains(id) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
    gnome_folder(&sid, Some(&name));
    Ok(apps.len())
}

/// Valor de una clave .desktop: sin saltos de línea.
fn escape(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}

/// Una ruta en Exec= (entre comillas si hace falta, según la especificación).
fn quote(p: &Path) -> String {
    let s = p.to_string_lossy();
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        s.into_owned()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('`', "\\`").replace('$', "\\$"))
    }
}

/// La carpeta del aparato en la cuadrícula de apps de GNOME (sólo si hay
/// GNOME). `None` la quita.
fn gnome_folder(sid: &str, name: Option<&str>) {
    let folder = format!("encaje-{sid}");
    let get = |k: &str| {
        Command::new("gsettings").args(["get", "org.gnome.desktop.app-folders", k]).output().ok().filter(|o| o.status.success())
    };
    let Some(out) = get("folder-children") else { return };
    let current = String::from_utf8_lossy(&out.stdout);
    let mut children: Vec<String> = current
        .trim()
        .trim_start_matches("@as")
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|s| s.trim().trim_matches('\'').to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let has = children.iter().any(|c| *c == folder);
    let path = format!("/org/gnome/desktop/app-folders/folders/{folder}/");
    let schema = format!("org.gnome.desktop.app-folders.folder:{path}");
    match name {
        Some(name) => {
            let _ = Command::new("gsettings").args(["set", &schema, "name", name]).status();
            let _ = Command::new("gsettings").args(["set", &schema, "categories", &format!("['X-Encaje-{sid}']")]).status();
            if !has {
                children.push(folder);
            }
        }
        None => {
            let _ = Command::new("gsettings").args(["reset-recursively", &schema]).status();
            children.retain(|c| *c != folder);
        }
    }
    if has != name.is_some() {
        let list = children.iter().map(|c| format!("'{c}'")).collect::<Vec<_>>().join(", ");
        let _ = Command::new("gsettings").args(["set", "org.gnome.desktop.app-folders", "folder-children", &format!("[{list}]")]).status();
    }
}

fn refresh_caches() {
    if let Ok(data) = data_home() {
        let _ = Command::new("update-desktop-database").arg(data.join("applications")).status();
        let _ = Command::new("gtk-update-icon-cache").args(["-q", "-t", "-f"]).arg(data.join("icons/hicolor")).status();
    }
}

// ---- El icono con la marca de teléfono ----

/// Copia el icono de la app (128 px) con una insignia redonda abajo a la
/// derecha: un teléfono (o tablet) dibujado a mano, verde azulado sobre blanco.
fn badge(src: &Path, dst: &Path, tablet: bool) -> Result<()> {
    let mut img = image::open(src)?.to_rgba8();
    if img.width() != 128 || img.height() != 128 {
        img = image::imageops::resize(&img, 128, 128, image::imageops::FilterType::Lanczos3);
    }
    // Insignia: círculo blanco con borde oscuro suave.
    let (cx, cy, r) = (104.0f32, 104.0f32, 22.0f32);
    let teal = [15u8, 118, 110];
    for y in 76..128u32 {
        for x in 76..128u32 {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let ring = coverage(r + 2.0 - d); // sombra/borde
            let disc = coverage(r - d);
            if ring > 0.0 {
                blend(img.get_pixel_mut(x, y), [0, 0, 0], ring * 0.18);
            }
            if disc > 0.0 {
                blend(img.get_pixel_mut(x, y), [255, 255, 255], disc);
            }
            // El aparato: un rectángulo redondeado hueco (y la rayita de abajo).
            let (hw, hh) = if tablet { (11.0, 8.5) } else { (7.0, 11.5) };
            let o = rounded_box(fx - cx, fy - cy, hw, hh, 3.0);
            let stroke = coverage(1.4 - o.abs());
            if stroke > 0.0 && disc > 0.0 {
                blend(img.get_pixel_mut(x, y), teal, stroke * disc);
            }
            let bar = rounded_box(fx - cx, fy - (cy + hh - 3.5), 2.5, 0.6, 0.6);
            let b = coverage(-bar + 0.5);
            if b > 0.0 && disc > 0.0 {
                blend(img.get_pixel_mut(x, y), teal, b * disc);
            }
        }
    }
    img.save(dst)?;
    Ok(())
}

/// Distancia con signo a un rectángulo redondeado centrado (negativa dentro).
fn rounded_box(px: f32, py: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = px.abs() - (hw - r);
    let qy = py.abs() - (hh - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

fn coverage(d: f32) -> f32 {
    d.clamp(0.0, 1.0)
}

fn blend(p: &mut image::Rgba<u8>, c: [u8; 3], a: f32) {
    let a = a.clamp(0.0, 1.0);
    for i in 0..3 {
        p.0[i] = (p.0[i] as f32 * (1.0 - a) + c[i] as f32 * a).round() as u8;
    }
    p.0[3] = (p.0[3] as f32 + (255.0 - p.0[3] as f32) * a).round() as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_safe_file_names() {
        assert_eq!(app_id("R52W20C5CCN", "com.whatsapp"), "encaje-app-r52w20c5ccn-com.whatsapp");
        assert_eq!(short_serial("192.168.0.157:5555"), "19216801575555");
    }

    #[test]
    fn exec_paths_get_quoted() {
        assert_eq!(quote(Path::new("/usr/bin/encaje")), "/usr/bin/encaje");
        assert_eq!(quote(Path::new("/home/a b/encaje")), "\"/home/a b/encaje\"");
    }
}
