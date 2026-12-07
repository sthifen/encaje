//! `encaje --borde`: el borde de Encaje, sin extensiones.
//!
//! Como las pestañas de Sync Tablet que se abren al acercar el lápiz: debajo
//! de la barra de arriba, al centro, hay solo una rayita casi invisible (una
//! ventana pequeña, siempre encima). Al dejar el ratón en ella se despliega
//! el panel (aparatos, apps, cámara, audio, monitor, control, música) y al
//! sacarlo se vuelve a plegar. Los avisos (aparato conectado, batería baja)
//! estiran la rayita unos segundos.
//!
//! Es un proceso que se queda abierto (arranca con la sesión). Va por X11
//! (XWayland en GNOME) porque ahí una ventana sí puede pedir «siempre encima»
//! y una posición exacta. GNOME dibuja su barra encima de todas las ventanas,
//! así que el borde va pegado justo debajo de ella.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::borde_estilo::{self as estilo, Actividad, Borde, Estilo, Lugar, Pantalla};
use crate::gui::Proc;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;

const W_OPEN: f32 = 480.0;
/// El cuadro grande: ancho fijo, alto según lo que haya.
const CUADRO_W: f32 = 760.0;
const W_APPS: f32 = 480.0;
const H_APPS: f32 = 470.0;
/// Margen de arriba: la ventana sale justo debajo de la barra de GNOME.
const TOP: f32 = 16.0;
const RADIUS: u8 = 24;
/// Cuánto puede estar el ratón fuera antes de plegarse (más si se escribe).
const HOVER_GRACE: Duration = Duration::from_millis(380);
/// Abierto desde el menú: cuánto espera desplegado a que llegue el ratón.
const HELD_FROM_MENU: Duration = Duration::from_secs(5);
/// Abierto con el atajo: espera más, el ratón suele estar lejos.
const HELD_FROM_KEYS: Duration = Duration::from_secs(60);
const TYPING_GRACE: Duration = Duration::from_secs(4);
/// Lo que hay que dejar el ratón en la rayita para que abra (no abrir de paso).
const DWELL: Duration = Duration::from_millis(90);
/// La ventana plegada: la zona que despierta el panel, con la rayita adentro.
const EDGE_W: f32 = 180.0;
const EDGE_H: f32 = 10.0;
/// La muesca en reposo: una montañita que cuelga de la barra. La base mide
/// BUMP_W, baja con curvas suaves (BUMP_FLARE de cada lado) y abajo queda
/// plana en LINE_W.
const BUMP_W: f32 = 84.0;
const BUMP_FLARE: f32 = 18.0;
const LINE_W: f32 = BUMP_W - 2.0 * BUMP_FLARE;
const LINE_H: f32 = 5.0;
/// Resortes del despliegue (rad/s): el ancho sale un poco antes que el alto,
/// como la isla del Mac. Amortiguación crítica: llega sin rebotar.
const SPRING_W: f32 = 22.0;
const SPRING_H: f32 = 17.0;
const TOAST_W: f32 = 340.0;
const TOAST_H: f32 = 30.0;
const TOAST_FOR: Duration = Duration::from_millis(3200);
/// Una notificación del celular: más grande, con el icono de la app.
const NOTE_W: f32 = 420.0;
const NOTE_H: f32 = 68.0;
const NOTE_FOR: Duration = Duration::from_millis(5500);
const CALL_FOR: Duration = Duration::from_secs(12);
/// La animación: la rayita se estira hasta el aviso y vuelve.
const GROW: Duration = Duration::from_millis(320);
const SHRINK: Duration = Duration::from_millis(260);

const BLACK: egui::Color32 = egui::Color32::from_rgb(0, 0, 0);
const CARD: egui::Color32 = egui::Color32::from_rgb(0x16, 0x16, 0x16);
const BUTTON: egui::Color32 = egui::Color32::from_rgb(0x26, 0x26, 0x26);
const HOVER: egui::Color32 = egui::Color32::from_rgb(0x33, 0x33, 0x33);
const ACCENT: egui::Color32 = egui::Color32::from_rgb(0x2d, 0xd4, 0xbf);
const ACCENT_HOVER: egui::Color32 = egui::Color32::from_rgb(0x5e, 0xea, 0xd4);
const ON_ACCENT: egui::Color32 = egui::Color32::from_rgb(0x04, 0x20, 0x1d);
const LOW: egui::Color32 = egui::Color32::from_rgb(0xe0, 0xa4, 0x3a);
const SUB: egui::Color32 = egui::Color32::from_rgb(0x9b, 0x9a, 0x97);
const TEXT: egui::Color32 = egui::Color32::from_rgb(0xe3, 0xe2, 0xe0);

fn runtime_file(name: &str) -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join(name)
}

/// El PID guardado en `file`, si ese proceso sigue vivo y es Encaje con `arg`.
/// Uno solo por sesión, de verdad: el candado (`flock`) lo tiene un proceso
/// a la vez y el sistema lo suelta solo si muere. El archivo de PID solo no
/// basta: si se lanzan varios a la vez, todos lo leen vacío antes de que el
/// primero lo escriba. Devuelve false si otro ya lo tiene.
fn claim(lock: &str) -> bool {
    use std::os::unix::io::AsRawFd;
    let Ok(file) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(runtime_file(lock)) else {
        // Sin carpeta donde ponerlo: mejor abrir que no abrir.
        return true;
    };
    // SAFETY: flock sobre un descriptor que es nuestro.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return false;
    }
    // Se queda abierto (y con el candado) mientras viva el proceso.
    std::mem::forget(file);
    true
}

/// El que ganó el candado puede no haber escrito aún su PID: se le espera un
/// poco para poder avisarle.
fn wait_alive(file: &str, arg: &str) -> Option<i32> {
    for _ in 0..30 {
        if let Some(pid) = alive(file, arg) {
            return Some(pid);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

fn alive(file: &str, arg: &str) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(runtime_file(file)).ok()?.trim().parse().ok()?;
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let cmd = String::from_utf8_lossy(&cmd);
    (cmd.contains("encaje") && cmd.split('\0').any(|a| a == arg)).then_some(pid)
}

/// El WAYLAND_DISPLAY de la sesión. El notch se lo quita a sí mismo para
/// dibujarse por X11, pero lo que lanza (monitor, control, apps, cámara) lo
/// necesita: sin él iban por XWayland y respondían más lento.
static WAYLAND: std::sync::OnceLock<Option<std::ffi::OsString>> = std::sync::OnceLock::new();

/// Un `encaje` hijo con el entorno de la sesión completo.
fn child_command() -> Command {
    let mut c = Command::new(program());
    if let Some(Some(w)) = WAYLAND.get() {
        c.env("WAYLAND_DISPLAY", w);
    }
    c
}

pub fn program_pub() -> PathBuf {
    program()
}

fn program() -> PathBuf {
    std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| crate::self_exe().ok()).unwrap_or_else(|| "encaje".into())
}

/// Lanza `encaje ARGS` suelto (sigue vivo aunque el notch se cierre).
fn launch(args: &[&str], serial: Option<&str>) -> Option<std::process::Child> {
    use std::os::unix::process::CommandExt;
    let mut c = child_command();
    c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).process_group(0);
    if let Some(s) = serial {
        c.env("ANDROID_SERIAL", s);
    }
    c.spawn().ok()
}

#[derive(Clone)]
struct Device {
    serial: String,
    name: String,
    tablet: bool,
    battery: Option<u8>,
    charging: bool,
    wifi: bool,
    /// Solo por la app de Encaje (sin adb): cámara y audio sí, apps y
    /// notificaciones no.
    app_only: bool,
}

fn devices() -> Vec<Device> {
    crate::app_window::status()
        .unwrap_or_default()
        .into_iter()
        .map(|v| Device {
            serial: v["serial"].as_str().unwrap_or_default().to_owned(),
            name: v["name"].as_str().unwrap_or("Celular").to_owned(),
            tablet: v["tablet"].as_bool().unwrap_or(false),
            battery: v["battery"].as_u64().map(|b| b.min(100) as u8),
            charging: v["charging"].as_bool().unwrap_or(false),
            wifi: v["via"].as_str() != Some("usb"),
            app_only: v["via"].as_str() == Some("app"),
        })
        .collect()
}

// ---- Avisos ----

/// Un aviso en el borde: de Encaje (aparato conectado, batería) o una
/// notificación del celular (con app e icono; al tocarlo abre la app).
struct Toast {
    title: String,
    sub: String,
    /// (serial, paquete, nombre de la app) si viene del celular.
    app: Option<(String, String, String)>,
    icon: Option<egui::ColorImage>,
    texture: Option<egui::TextureHandle>,
    call: bool,
    at: Instant,
    shown_for: Duration,
}

impl Toast {
    fn simple(title: String, sub: &str) -> Self {
        Self { title, sub: sub.into(), app: None, icon: None, texture: None, call: false, at: Instant::now(), shown_for: TOAST_FOR }
    }
    fn rich(&self) -> bool {
        self.app.is_some()
    }
    /// 0 = rayita, 1 = aviso entero.
    fn progress(&self) -> f32 {
        let t = self.at.elapsed().as_secs_f32();
        let grow = (t / GROW.as_secs_f32()).clamp(0.0, 1.0);
        let left = (self.shown_for.as_secs_f32() - t).max(0.0);
        let shrink = (left / SHRINK.as_secs_f32()).clamp(0.0, 1.0);
        // Sale rápido y frena al llegar; al volver, al revés.
        let out = 1.0 - (1.0 - grow).powi(3);
        let back = 1.0 - (1.0 - shrink).powi(2);
        out.min(back)
    }
    fn done(&self) -> bool {
        self.at.elapsed() >= self.shown_for
    }
}

/// Lee las notificaciones de los aparatos conectados y las deja en `out`.
fn notes_thread(devices: Arc<Mutex<Option<Vec<Device>>>>, out: Arc<Mutex<std::collections::VecDeque<Toast>>>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let mut watcher = crate::phone_notes::Watcher::default();
        let mut labels: HashMap<String, HashMap<String, String>> = HashMap::new();
        let mut last: Vec<String> = Vec::new();
        loop {
            std::thread::sleep(Duration::from_millis(2500));
            if !prefs()["notificaciones"].as_bool().unwrap_or(true) {
                continue;
            }
            let now = devices.lock().unwrap().clone().unwrap_or_default();
            for gone in last.iter().filter(|s| !now.iter().any(|d| &d.serial == *s)) {
                watcher.forget(gone);
            }
            last = now.iter().map(|d| d.serial.clone()).collect();
            for d in now.iter().filter(|d| !d.app_only) {
                let notes = watcher.poll(&d.serial);
                if notes.is_empty() {
                    continue;
                }
                let names = labels.entry(d.serial.clone()).or_insert_with(|| {
                    crate::app_window::list(&d.serial).unwrap_or_default().into_iter().map(|a| (a.package, a.label)).collect()
                });
                let icons = crate::app_window::icons(&d.serial);
                for n in notes {
                    let app = names.get(&n.package).cloned().unwrap_or_else(|| short_name(&n.package));
                    let icon = icons.as_ref().map(|dir| dir.join(format!("{}.png", n.package))).and_then(|p| {
                        let img = image::open(p).ok()?.resize(96, 96, image::imageops::FilterType::Triangle).to_rgba8();
                        let size = [img.width() as usize, img.height() as usize];
                        Some(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
                    });
                    remember_note_app(&n.package, &app);
                    let mut q = out.lock().unwrap();
                    // Si se juntan muchas, quedan las últimas.
                    while q.len() >= 3 {
                        q.pop_front();
                    }
                    q.push_back(Toast {
                        title: n.title,
                        sub: if n.call { "Llamada entrante".into() } else { n.text },
                        app: Some((d.serial.clone(), n.package, app)),
                        icon,
                        texture: None,
                        call: n.call,
                        at: Instant::now(),
                        shown_for: if n.call { CALL_FOR } else { NOTE_FOR },
                    });
                }
                ctx.request_repaint();
            }
        }
    });
}

/// Con qué se abre una notificación de `package` (borde.json → "abrir"):
/// "auto" (la del PC si hay, si no la del celular), "celular" o la ruta de
/// un `.desktop` del PC.
fn open_choice(package: &str) -> String {
    prefs()["abrir"][package].as_str().unwrap_or("auto").to_owned()
}

fn set_open_choice(package: &str, choice: &str) {
    let mut map = prefs()["abrir"].clone();
    if !map.is_object() {
        map = serde_json::json!({});
    }
    if choice == "auto" {
        map.as_object_mut().unwrap().remove(package);
    } else {
        map[package] = choice.into();
    }
    set_pref("abrir", map);
}

/// Las apps que mandaron notificaciones (para elegir con qué se abren).
fn remember_note_app(package: &str, label: &str) {
    let mut map = prefs()["apps_avisos"].clone();
    if !map.is_object() {
        map = serde_json::json!({});
    }
    if map[package].as_str() != Some(label) {
        map[package] = label.into();
        set_pref("apps_avisos", map);
    }
}

/// Abre lo que corresponde al tocar una notificación.
fn open_note_app(serial: &str, package: &str, label: &str) {
    let choice = open_choice(package);
    let pc = match choice.as_str() {
        "celular" => None,
        "auto" => crate::pc_apps::find(label, package),
        path => Some(PathBuf::from(path)).filter(|p| p.exists()).or_else(|| crate::pc_apps::find(label, package)),
    };
    if !pc.is_some_and(|d| crate::pc_apps::launch(&d)) {
        launch(&["--app", package], Some(serial));
    }
}

/// `com.whatsapp` → `Whatsapp` (si la app no está en el cajón).
fn short_name(package: &str) -> String {
    let last = package.rsplit('.').next().unwrap_or(package);
    let mut c = last.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Corta a `max` caracteres con «…».
fn ellipsize(s: &str, max: usize) -> String {
    let s = s.replace('\n', " ");
    if s.chars().count() > max { s.chars().take(max - 1).collect::<String>() + "…" } else { s }
}

// ---- Música (MPRIS) ----

#[derive(Clone)]
struct Song {
    player: String,
    title: String,
    artist: String,
    playing: bool,
}

enum MusicCmd {
    Run(String, &'static str),
}

async fn call<T: serde::de::DeserializeOwned + zbus::zvariant::Type>(
    conn: &zbus::Connection,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
) -> Option<T> {
    let fut = conn.call_method(Some(dest), path, Some(iface), method, body);
    let reply = tokio::time::timeout(Duration::from_millis(800), fut).await.ok()?.ok()?;
    reply.body().deserialize::<T>().ok()
}

async fn current_song(conn: &zbus::Connection) -> Option<Song> {
    use zbus::zvariant::OwnedValue;
    let names: Vec<String> = call(conn, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ListNames", &()).await?;
    let mut best = None;
    for name in names.into_iter().filter(|n| n.starts_with("org.mpris.MediaPlayer2.")) {
        let Some(props): Option<HashMap<String, OwnedValue>> = call(conn, &name, "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties", "GetAll", &("org.mpris.MediaPlayer2.Player",)).await else { continue };
        let playing = props.get("PlaybackStatus").and_then(|v| v.downcast_ref::<String>().ok()).as_deref() == Some("Playing");
        let Some(meta) = props.get("Metadata").and_then(|v| v.downcast_ref::<zbus::zvariant::Dict>().ok()) else { continue };
        let title: Option<String> = meta.get::<_, String>(&"xesam:title").ok().flatten();
        let Some(title) = title.filter(|t| !t.is_empty()) else { continue };
        let artist: Vec<String> = meta
            .get::<_, zbus::zvariant::Value>(&"xesam:artist")
            .ok()
            .flatten()
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| Vec::<String>::try_from(v).ok())
            .unwrap_or_default();
        let song = Song { player: name, title, artist: artist.join(", "), playing };
        if playing {
            return Some(song);
        }
        best.get_or_insert(song);
    }
    best
}

/// Un hilo con su runtime: lee lo que suena cada 2 s y manda los botones.
fn music_thread(out: Arc<Mutex<Option<Song>>>, ctx: egui::Context) -> std::sync::mpsc::Sender<MusicCmd> {
    let (tx, rx) = std::sync::mpsc::channel::<MusicCmd>();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        rt.block_on(async move {
            let Ok(conn) = zbus::Connection::session().await else { return };
            let mut misses = 0u32;
            loop {
                while let Ok(MusicCmd::Run(player, method)) = rx.try_recv() {
                    let _: Option<()> = call(&conn, &player, "/org/mpris/MediaPlayer2", "org.mpris.MediaPlayer2.Player", method, &()).await;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                // Un reproductor que tarda en contestar no borra la tarjeta:
                // así la ventana no cambia de alto a cada rato.
                match current_song(&conn).await {
                    Some(song) => {
                        misses = 0;
                        *out.lock().unwrap() = Some(song);
                    }
                    None => {
                        misses += 1;
                        if misses >= 3 {
                            *out.lock().unwrap() = None;
                        }
                    }
                }
                ctx.request_repaint();
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    if let Ok(cmd) = rx.try_recv() {
                        let MusicCmd::Run(player, method) = cmd;
                        let _: Option<()> = call(&conn, &player, "/org/mpris/MediaPlayer2", "org.mpris.MediaPlayer2.Player", method, &()).await;
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        break;
                    }
                }
            }
        });
    });
    tx
}

// ---- La ventana ----

struct AppEntry {
    package: String,
    label: String,
    /// Ya decodificado (en el hilo que carga la lista, no al dibujar).
    icon: Option<egui::ColorImage>,
}

enum View {
    Open,
    Apps { serial: String, name: String, search: String },
    Settings { qr: bool },
}

struct Notch {
    devices: Arc<Mutex<Option<Vec<Device>>>>,
    /// Servidores de Encaje abiertos (monitor / ratón y teclado) y la interfaz.
    servers: Arc<Mutex<Vec<(i32, Proc)>>>,
    /// Milisegundos desde `started` del último cuadro (para el vigilante).
    heartbeat: Arc<AtomicU64>,
    music: Arc<Mutex<Option<Song>>>,
    music_tx: std::sync::mpsc::Sender<MusicCmd>,
    apps: Arc<Mutex<Option<(String, Vec<AppEntry>)>>>,
    textures: HashMap<String, Option<egui::TextureHandle>>,
    view: View,
    /// El aparato elegido con un clic en su tarjeta (serial); las
    /// herramientas van a él. Se guarda en borde.json como «aparato».
    chosen: Option<String>,
    /// Los monitores (se releen cada 5 s) y dónde va el borde en ellos.
    pantallas: Vec<Pantalla>,
    lugar: Lugar,
    /// Modo «Mover»: el borde se arrastra a cualquier lado (y si ya se está
    /// arrastrando, con la conexión a X11 para leer dónde está el ratón).
    moving: bool,
    drag: Option<(x11rb::rust_connection::RustConnection, u32)>,
    size: egui::Vec2,
    started: Instant,
    message: Option<String>,
    tool_check: Option<(Tool, Instant)>,
    above_at: Option<Instant>,
    /// Desplegado (si no, la rayita o un aviso).
    open: bool,
    hover_since: Option<Instant>,
    /// Abierto desde el menú: no plegar hasta esta hora si el ratón no entra.
    held_until: Option<Instant>,
    pointer_out: Option<Instant>,
    toast: Option<Toast>,
    /// Notificaciones del celular que esperan su turno.
    notes: Arc<Mutex<std::collections::VecDeque<Toast>>>,
    /// En la configuración: la app del celular a la que se le elige con qué
    /// se abren sus avisos, y las apps del PC para elegir (se leen al abrir).
    choosing: Option<String>,
    pc_list: Option<Vec<(String, PathBuf)>>,
    pc_search: String,
    /// Lo que elegiría «Automático» para cada app (leer los .desktop cuesta).
    pc_guess: HashMap<String, Option<(PathBuf, String)>>,
    /// Lo último que se vio de los aparatos, para avisar de los cambios.
    known: Option<Vec<Device>>,
    integrated: std::collections::HashSet<String>,
    anchor_at: Instant,
    qr: Option<(String, egui::TextureHandle)>,
    open_size: egui::Vec2,
    /// El despliegue animado (0 = muesca, 1 = panel) y su velocidad, para
    /// ancho y alto. Si se vuelve a entrar a medio cerrar, sigue desde ahí.
    morph: [f32; 2],
    morph_v: [f32; 2],
    /// ENCAJE_NOTCH_VISTA=apps: abrir directo en las apps (para probar).
    start_apps: bool,
    /// La forma del borde (muesca, isla…), de la configuración.
    estilo: Estilo,
    /// Lo que enseña la isla y cuándo se miró (se revisa cada segundo).
    actividad: (Instant, Actividad),
    /// Esta ventana es el cuadro grande (`--cuadro`) y no el borde.
    cuadro: bool,
    /// Estilo Cuadro: la rayita abre el cuadro una vez por visita del ratón.
    cuadro_armed: bool,
    /// Cuadro abierto desde la bandeja: se cierra al hacer clic fuera, y si
    /// la barra está abajo, crece hacia arriba desde esa línea (x, abajo).
    popup: bool,
    had_focus: bool,
    /// Desde cuándo tiene el foco y cuántas veces lo pidió (máximo 3).
    focus_at: Option<Instant>,
    asked_focus: u8,
    bottom_anchor: Option<(f32, f32)>,
}

impl Notch {
    /// Plegar el panel (lo piden los botones que abren otra cosa).
    fn close(ctx: &egui::Context) {
        ctx.data_mut(|d| d.insert_temp(egui::Id::new("encaje-plegar"), true));
    }

    /// Avisa de aparatos que llegan o se van y de la batería baja; manda sus
    /// apps al menú la primera vez que se ve cada uno.
    fn watch_devices(&mut self) {
        let Some(now) = self.devices.lock().unwrap().clone() else { return };
        if let Some(before) = &self.known {
            for d in &now {
                match before.iter().find(|b| b.serial == d.serial) {
                    None => {
                        let via = if d.wifi { "Por WiFi" } else { "Por cable" };
                        self.toast = Some(Toast::simple(format!("{} conectado", d.name), via));
                    }
                    Some(old) => {
                        let low = |x: &Device| x.battery.is_some_and(|b| b <= 15) && !x.charging;
                        if low(d) && !low(old) {
                            self.toast = Some(Toast::simple(format!("{}: {} %", d.name, d.battery.unwrap_or(0)), "Batería baja"));
                        }
                    }
                }
            }
            for b in before {
                if !now.iter().any(|d| d.serial == b.serial) {
                    self.toast = Some(Toast::simple(format!("{} desconectado", b.name), "Lejos"));
                }
            }
        }
        if now.iter().any(|d| !self.integrated.contains(&d.serial)) {
            self.integrated.extend(now.iter().map(|d| d.serial.clone()));
            if let Some(mut c) = launch(&["--integrar"], None) {
                std::thread::spawn(move || c.wait());
            }
        }
        self.known = Some(now);
    }

    /// Relee monitores, estilo y lugar (por si se conectó otro monitor o se
    /// cambió algo en la configuración).
    fn refresh_anchor(&mut self, ctx: &egui::Context) {
        self.anchor_at = Instant::now();
        let p = prefs();
        self.set_estilo(ctx, Estilo::from_prefs(&p));
        if !self.moving {
            let lugar = Lugar::from_prefs(&p);
            if lugar != self.lugar {
                self.lugar = lugar;
                self.size = egui::Vec2::ZERO;
                ctx.request_repaint();
            }
        }
        if let Some(all) = pantallas() {
            if all != self.pantallas {
                self.pantallas = all;
                self.size = egui::Vec2::ZERO;
                ctx.request_repaint();
            }
        }
    }

    /// Un aviso: la rayita se estira hasta su tamaño y el contenido aparece
    /// cuando ya casi llegó. La ventana toma el tamaño final de una vez (es
    /// transparente) y lo que crece es el dibujo: así no tiembla.
    fn draw_toast(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, t: &mut Toast, full: egui::Rect) {
        let painter = ui.painter().clone();
        let title_font = egui::FontId::proportional(13.5);
        let sub_font = egui::FontId::proportional(12.5);
        let (size, radius) = if t.rich() {
            (egui::vec2(NOTE_W, NOTE_H), 22.0)
        } else {
            let a = painter.layout_no_wrap(t.title.clone(), title_font.clone(), egui::Color32::WHITE).size().x;
            let b = painter.layout_no_wrap(t.sub.clone(), sub_font.clone(), SUB).size().x;
            (egui::vec2(TOAST_W.max(a + b + 50.0), TOAST_H), 14.0)
        };
        let folded = self.folded_size();
        let size = egui::vec2(size.x.max(folded.x), size.y.max(folded.y));
        self.fit(ctx, size);
        let p = t.progress();
        let lerp = |a: f32, b: f32| a + (b - a) * p;
        let shape = estilo::attach(full, self.lugar.borde, egui::vec2(lerp(folded.x, size.x), lerp(folded.y, size.y)));
        let r0 = if self.estilo.floats() { folded.y / 2.0 } else { 2.0 };
        let r = lerp(r0, radius).min(shape.height() / 2.0) as u8;
        painter.rect_filled(shape, self.corners(r), BLACK);
        let alpha = ((p - 0.55) / 0.45).clamp(0.0, 1.0);
        if alpha > 0.0 {
            let fade = |c: egui::Color32| c.gamma_multiply(alpha);
            if t.rich() {
                let (_, _, app) = t.app.clone().unwrap();
                let icon = egui::Rect::from_min_size(shape.min + egui::vec2(16.0, (size.y - 40.0) / 2.0), egui::vec2(40.0, 40.0));
                if t.texture.is_none() {
                    if let Some(img) = t.icon.take() {
                        t.texture = Some(ctx.load_texture("aviso", img, egui::TextureOptions::LINEAR));
                    }
                }
                match &t.texture {
                    Some(tex) => {
                        painter.image(tex.id(), icon, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), fade(egui::Color32::WHITE));
                    }
                    None => {
                        painter.rect_filled(icon, 12, fade(egui::Color32::from_rgb(0x2f, 0x3b, 0x3a)));
                        let letter = app.chars().take(1).collect::<String>().to_uppercase();
                        painter.text(icon.center(), egui::Align2::CENTER_CENTER, letter, egui::FontId::proportional(18.0), fade(egui::Color32::WHITE));
                    }
                }
                let x = icon.right() + 12.0;
                let right = shape.right() - 18.0;
                let chars = ((right - x) / 7.0) as usize;
                let head = if t.call { format!("{app} · llamada") } else { app.clone() };
                painter.text(egui::pos2(x, shape.top() + 13.0), egui::Align2::LEFT_TOP, ellipsize(&head, chars + 8), egui::FontId::proportional(11.0), fade(SUB));
                painter.text(egui::pos2(x, shape.top() + 28.0), egui::Align2::LEFT_TOP, ellipsize(&t.title, chars), title_font, fade(egui::Color32::WHITE));
                if !t.sub.is_empty() {
                    let color = if t.call { ACCENT } else { TEXT };
                    painter.text(egui::pos2(x, shape.top() + 46.0), egui::Align2::LEFT_TOP, ellipsize(&t.sub, chars + 4), sub_font, fade(color));
                }
                let resp = ui.interact(shape, egui::Id::new("aviso"), egui::Sense::click()).on_hover_text("Clic: abrir · Clic derecho: abrir con…");
                if resp.hovered() {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                // Clic derecho: «Abrir con…», en la configuración del borde.
                if resp.secondary_clicked() {
                    let (_, package, _) = t.app.clone().unwrap();
                    self.choosing = Some(package);
                    self.view = View::Settings { qr: false };
                    self.open = true;
                    self.pointer_out = None;
                    t.at = Instant::now() - t.shown_for;
                } else if resp.clicked() {
                    // La app del PC si la hay (ahí se contesta más cómodo);
                    // si no, la del celular en una ventana.
                    let (serial, package, app) = t.app.clone().unwrap();
                    std::thread::spawn(move || open_note_app(&serial, &package, &app));
                    // Se recoge enseguida.
                    t.at = Instant::now() - t.shown_for + SHRINK;
                }
            } else {
                let g = painter.layout_no_wrap(t.title.clone(), title_font, fade(egui::Color32::WHITE));
                let sg = painter.layout_no_wrap(t.sub.clone(), sub_font, fade(SUB));
                let total = g.size().x + 10.0 + sg.size().x;
                let x = shape.center().x - total / 2.0;
                let y = shape.center().y;
                painter.galley(egui::pos2(x, y - g.size().y / 2.0), g.clone(), egui::Color32::WHITE);
                painter.galley(egui::pos2(x + g.size().x + 10.0, y - sg.size().y / 2.0), sg, SUB);
            }
        }
        // Mientras se mueve, cada cuadro; quieto, solo hasta que empiece a volver.
        let e = t.at.elapsed();
        if e < GROW || e + SHRINK >= t.shown_for {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(t.shown_for - SHRINK - e);
        }
    }

    /// Cambia el tamaño sin moverse del centro de la pastilla.
    fn fit(&mut self, ctx: &egui::Context, size: egui::Vec2) {
        let size = egui::vec2(size.x.round(), size.y.round());
        if (size - self.size).length() < 1.0 {
            return;
        }
        self.size = size;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(self.position(size)));
    }

    /// Dónde va una ventana de `size`: en su monitor, pegada a su borde (la
    /// isla, un poco separada).
    fn position(&self, size: egui::Vec2) -> egui::Pos2 {
        match Pantalla::pick(&self.pantallas, &self.lugar) {
            Some(p) => estilo::place(p, &self.lugar, size, self.estilo.gap()),
            None => egui::pos2(960.0 - size.x / 2.0, 32.0),
        }
    }

    /// Guarda estilo y lugar en la configuración.
    fn save_aspecto(&self) {
        let mut aspecto = prefs()["aspecto"].clone();
        self.lugar.write_into(&mut aspecto);
        aspecto["estilo"] = serde_json::json!(self.estilo.key());
        set_pref("aspecto", aspecto);
    }

    /// Cambia el lugar y lo guarda.
    fn set_lugar(&mut self, ctx: &egui::Context, lugar: Lugar) {
        if lugar != self.lugar {
            self.lugar = lugar;
            self.size = egui::Vec2::ZERO;
            self.save_aspecto();
            ctx.request_repaint();
        }
    }

    /// Cambia la forma (desde la configuración o al releerla).
    fn set_estilo(&mut self, ctx: &egui::Context, e: Estilo) {
        if e != self.estilo {
            self.estilo = e;
            // Forzar a que se vuelva a colocar con el margen nuevo.
            self.size = egui::Vec2::ZERO;
            ctx.request_repaint();
        }
    }

    /// Lo que está pasando, para la isla (se mira como mucho cada segundo).
    fn actividad(&mut self) -> Actividad {
        if self.actividad.0.elapsed() < Duration::from_secs(1) {
            return self.actividad.1.clone();
        }
        let servers = self.servers.lock().unwrap().clone();
        let device = self.main_device();
        let a = Actividad {
            camara: alive("encaje-camara.pid", "--camara").is_some(),
            microfono: alive("encaje-microfono.pid", "--microfono").is_some(),
            parlante: alive("encaje-parlante.pid", "--parlante").is_some(),
            monitor: servers.iter().any(|(_, k)| *k == Proc::Monitor),
            control: servers.iter().any(|(_, k)| *k == Proc::Input),
            musica: self.music.lock().unwrap().as_ref().is_some_and(|s| s.playing),
            conectado: device.is_some(),
            bateria: device.as_ref().and_then(|d| d.battery),
            cargando: device.as_ref().is_some_and(|d| d.charging),
        };
        self.actividad = (Instant::now(), a.clone());
        a
    }

    /// La figura plegada de la que sale el panel o el aviso: (ancho, alto).
    fn folded_size(&mut self) -> egui::Vec2 {
        let b = self.lugar.borde;
        match self.estilo {
            Estilo::Muesca | Estilo::Cuadro => estilo::oriented(b, LINE_W, LINE_H),
            Estilo::Pestana => estilo::oriented(b, estilo::TAB_ALONG, estilo::TAB_DEPTH),
            Estilo::Isla => estilo::isla_size(&self.actividad()),
        }
    }

    /// Esquinas: lo que cuelga va recto del lado del borde; la isla flota.
    fn corners(&self, r: u8) -> egui::CornerRadius {
        estilo::corners(self.lugar.borde, self.estilo.floats(), r)
    }

    /// Lo plegado de cada estilo (la zona que despierta el panel).
    fn draw_folded(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, full: egui::Rect) {
        let b = self.lugar.borde;
        match self.estilo {
            Estilo::Muesca | Estilo::Cuadro => {
                let color = self.bump_color();
                self.fit(ctx, estilo::oriented(b, EDGE_W, EDGE_H));
                estilo::draw_bump(ui.painter(), full, b, BUMP_W, BUMP_FLARE, LINE_H, color);
            }
            Estilo::Pestana => {
                // Algo más visible que la muesca: no hay barra que la enmarque.
                let color = self.bump_color().gamma_multiply(1.4);
                self.fit(ctx, estilo::oriented(b, estilo::TAB_ALONG + 30.0, estilo::TAB_DEPTH + 6.0));
                estilo::draw_tab(ui.painter(), full, b, color);
            }
            Estilo::Isla => {
                let a = self.actividad();
                let size = estilo::isla_size(&a);
                self.fit(ctx, size);
                let rect = estilo::attach(full, b, size);
                estilo::draw_isla(ui.painter(), rect, &a, self.started.elapsed().as_secs_f64(), ACCENT);
                if a.animated() {
                    ctx.request_repaint_after(Duration::from_millis(33));
                }
            }
        }
    }

    /// Modo «Mover»: una pastilla que se arrastra; al soltarla se queda en el
    /// borde más cercano (de cualquier monitor). Clic sin arrastrar o Esc: listo.
    fn draw_moving(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, full: egui::Rect) {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::{ConnectionExt as _, KeyButMask};
        let size = egui::vec2(236.0, 40.0);
        self.fit(ctx, size);
        let rect = estilo::attach(full, self.lugar.borde, size);
        let resp = ui.interact(rect, egui::Id::new("mover-borde"), egui::Sense::click_and_drag());
        ui.painter().rect_filled(rect, 20, ACCENT);
        let text = if self.drag.is_some() { "Suelta en cualquier borde" } else { "✋ Arrástrame · clic: listo" };
        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(13.5), ON_ACCENT);
        ctx.set_cursor_icon(if self.drag.is_some() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
        ctx.request_repaint();
        if resp.drag_started() && self.drag.is_none() {
            if let Ok((conn, screen)) = x11rb::connect(None) {
                let root = conn.setup().roots[screen].root;
                self.drag = Some((conn, root));
            }
        }
        if let Some((conn, root)) = &self.drag {
            // Dónde está el ratón en la pantalla (fuera de la ventana también).
            let reply = conn.query_pointer(*root).ok().and_then(|c| c.reply().ok());
            let Some(r) = reply else {
                self.drag = None;
                return;
            };
            let held = r.mask.contains(KeyButMask::BUTTON1);
            if let Some(l) = estilo::snap(&self.pantallas, egui::pos2(f32::from(r.root_x), f32::from(r.root_y))) {
                if l != self.lugar {
                    self.lugar = l;
                    self.size = egui::Vec2::ZERO;
                    self.fit(ctx, size);
                }
            }
            if !held {
                self.drag = None;
                self.finish_moving();
            }
            return;
        }
        if resp.clicked() || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.finish_moving();
        }
    }

    fn finish_moving(&mut self) {
        self.moving = false;
        self.size = egui::Vec2::ZERO;
        self.save_aspecto();
        let donde = match &self.lugar.monitor {
            Some(m) => format!("{} · {m}", self.lugar.borde.label()),
            None => self.lugar.borde.label().to_owned(),
        };
        self.toast = Some(Toast::simple("El borde se queda aquí".to_owned(), &donde));
    }

    /// Avanza los resortes del despliegue hacia abierto o cerrado.
    fn step_morph(&mut self, ctx: &egui::Context) {
        let target = if self.open { 1.0 } else { 0.0 };
        // En reposo el último cuadro pudo ser hace un segundo: arrancar suave.
        let resting = self.morph_v == [0.0; 2];
        let dt = if resting { 1.0 / 120.0 } else { ctx.input(|i| i.unstable_dt).clamp(0.0, 0.05) };
        let steps = (dt / 0.004).ceil().max(1.0) as usize;
        let h = dt / steps as f32;
        let mut moving = false;
        for (i, k) in [SPRING_W, SPRING_H].into_iter().enumerate() {
            // Cerrando, un poco más rápido que abriendo.
            let k = if self.open { k } else { k * 1.25 };
            for _ in 0..steps {
                let a = -k * k * (self.morph[i] - target) - 2.0 * k * self.morph_v[i];
                self.morph_v[i] += a * h;
                self.morph[i] += self.morph_v[i] * h;
            }
            if (self.morph[i] - target).abs() > 0.002 || self.morph_v[i].abs() > 0.01 {
                moving = true;
            } else {
                self.morph[i] = target;
                self.morph_v[i] = 0.0;
            }
        }
        if moving {
            ctx.request_repaint();
        }
    }

    /// Gris sin aparatos; verde azulado con alguno (más fuerte por cable).
    fn bump_color(&self) -> egui::Color32 {
        let devices = self.devices.lock().unwrap().clone().unwrap_or_default();
        if devices.is_empty() {
            egui::Color32::from_white_alpha(80)
        } else if devices.iter().all(|d| d.wifi) {
            egui::Color32::from_rgba_unmultiplied(0x2d, 0xd4, 0xbf, 120)
        } else {
            egui::Color32::from_rgba_unmultiplied(0x2d, 0xd4, 0xbf, 180)
        }
    }

    fn main_device(&self) -> Option<Device> {
        let d = self.devices.lock().unwrap();
        let d = d.as_ref()?;
        self.chosen
            .as_ref()
            .and_then(|s| d.iter().find(|d| &d.serial == s))
            .or_else(|| d.iter().find(|d| !d.tablet))
            .or(d.first())
            .cloned()
    }

    /// Las tarjetas de todos los aparatos (de a tres por fila). Con más de
    /// uno, un clic en una tarjeta la elige para las herramientas.
    fn device_cards(&mut self, ui: &mut egui::Ui, list: &[Device], inner: f32) {
        let main = self.main_device().map(|d| d.serial);
        let pickable = list.len() > 1;
        let n = list.len().min(3);
        let w = (inner - 12.0 * (n as f32 - 1.0)) / n as f32;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(12.0, 12.0);
            for d in list {
                let picked = pickable && main.as_deref() == Some(d.serial.as_str());
                let resp = Self::card(ui, d, w, picked);
                if !pickable {
                    continue;
                }
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                let tip = if picked { format!("Las herramientas usan {}", d.name) } else { format!("Usar {} para las herramientas", d.name) };
                if resp.on_hover_text(tip).clicked() && !picked {
                    self.chosen = Some(d.serial.clone());
                    set_pref("aparato", serde_json::json!(d.serial));
                    self.message = Some(format!("Apps, cámara, micrófono y parlante ahora usan {}.", d.name));
                }
            }
        });
    }

    fn action(ui: &mut egui::Ui, icon: &str, text: &str, main: bool, width: f32) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 68.0), egui::Sense::click());
        let hover = resp.hovered();
        let (bg, fg) = match (main, hover) {
            (true, false) => (ACCENT, ON_ACCENT),
            (true, true) => (ACCENT_HOVER, ON_ACCENT),
            (false, false) => (BUTTON, egui::Color32::WHITE),
            (false, true) => (HOVER, egui::Color32::WHITE),
        };
        let p = ui.painter();
        p.rect_filled(rect, 16, bg);
        p.text(rect.center() - egui::vec2(0.0, 11.0), egui::Align2::CENTER_CENTER, icon, egui::FontId::proportional(20.0), fg);
        p.text(rect.center() + egui::vec2(0.0, 15.0), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(12.5), fg);
        if hover {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        resp
    }

    fn round(ui: &mut egui::Ui, icon: &str, filled: bool) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(38.0, 38.0), egui::Sense::click());
        let (bg, fg) = match (filled, resp.hovered()) {
            (true, _) => (egui::Color32::WHITE, BLACK),
            (false, true) => (BUTTON, egui::Color32::WHITE),
            (false, false) => (egui::Color32::TRANSPARENT, egui::Color32::WHITE),
        };
        ui.painter().circle_filled(rect.center(), 19.0, bg);
        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, icon, egui::FontId::proportional(16.0), fg);
        resp
    }

    /// Una tarjeta de aparato; `picked` la marca con el borde de color.
    fn card(ui: &mut egui::Ui, d: &Device, width: f32, picked: bool) -> egui::Response {
        // El borde siempre ocupa su lugar (del color de la tarjeta si no está
        // elegida) para que nada salte al elegir.
        let stroke = egui::Stroke::new(2.0, if picked { ACCENT } else { CARD });
        let shown = egui::Frame::new().fill(CARD).stroke(stroke).corner_radius(18).inner_margin(14).show(ui, |ui| ui.vertical(|ui| {
            ui.set_width(width - 32.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.add(egui::Label::new(egui::RichText::new(&d.name).size(14.0).strong().color(egui::Color32::WHITE)).truncate());
            if let Some(b) = d.battery {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(90.0, 6.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 3, HOVER);
                    let mut fill = rect;
                    fill.set_width(90.0 * b as f32 / 100.0);
                    ui.painter().rect_filled(fill, 3, if b <= 20 { LOW } else { ACCENT });
                    let txt = format!("{b} %{}", if d.charging { " ⚡" } else { "" });
                    ui.label(egui::RichText::new(txt).size(12.0).color(TEXT));
                });
            }
            ui.label(egui::RichText::new(if d.wifi { "Conectado por WiFi" } else { "Conectado por cable" }).size(12.0).color(SUB));
        }));
        ui.interact(shown.response.rect, egui::Id::new(("aparato", &d.serial)), egui::Sense::click())
    }

    fn show_open(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let inner = W_OPEN - 40.0;
        ui.spacing_mut().item_spacing = egui::vec2(10.0, 14.0);

        // Encabezado: marca a la izquierda, configuración a la derecha.
        ui.allocate_ui_with_layout(egui::vec2(inner, 38.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_width(inner);
            ui.label(egui::RichText::new("Encaje").size(15.0).strong().color(egui::Color32::WHITE));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if Self::round(ui, "⚙", false).on_hover_text("Configuración").clicked() {
                    self.view = View::Settings { qr: false };
                }
                if Self::round(ui, "🗖", false).on_hover_text("Abrir en grande").clicked() {
                    open_cuadro();
                    Self::close(&ctx);
                }
            });
        });

        let devices = self.devices.lock().unwrap().clone();
        match &devices {
            None => {
                ui.label(egui::RichText::new("Buscando tus aparatos…").size(13.0).color(SUB));
            }
            Some(list) if list.is_empty() => {
                egui::Frame::new().fill(CARD).corner_radius(16).inner_margin(14).show(ui, |ui| {
                    ui.set_width(inner - 28.0);
                    ui.label(egui::RichText::new("No hay ningún celular ni tablet conectado.").size(13.5).color(egui::Color32::WHITE));
                    ui.label(egui::RichText::new("Abre Encaje en la tablet o conéctala por cable.").size(12.0).color(SUB));
                });
            }
            Some(list) => {
                self.device_cards(ui, list, inner);
            }
        }

        self.tool_row(ui, inner);
        let servers = self.servers.lock().unwrap().clone();
        let monitor_on = servers.iter().any(|(_, k)| *k == Proc::Monitor);
        let input_on = servers.iter().any(|(_, k)| *k == Proc::Input);
        // Fila 2: la tablet como pantalla.
        let w = (inner - 10.0) / 2.0;
        ui.horizontal(|ui| {
            if Self::action(ui, "🖵", "Monitor", monitor_on, w).on_hover_text("La tablet como segundo monitor").clicked() {
                self.message = Some(toggle_server(Proc::Monitor, &servers));
            }
            if Self::action(ui, "✋", "Controlar", input_on, w).on_hover_text("Manejar la tablet con el ratón y el teclado del PC").clicked() {
                self.message = Some(toggle_server(Proc::Input, &servers));
            }
        });

        if let Some(msg) = &self.message {
            ui.add(egui::Label::new(egui::RichText::new(msg).size(12.5).color(TEXT)).wrap());
        }

        self.music_card(ui, inner);
    }

    /// Fila de lo del aparato: apps, cámara, micrófono, parlante.
    fn tool_row(&mut self, ui: &mut egui::Ui, inner: f32) {
        let ctx = ui.ctx().clone();
        let phone = self.main_device();
        let camera = alive("encaje-camara.pid", "--camara");
        let mic = alive("encaje-microfono.pid", "--microfono");
        let speaker = alive("encaje-parlante.pid", "--parlante");
        // Fila 1: lo del aparato (apps, cámara, micrófono, parlante).
        if let Some(p) = &phone {
            let buttons = if p.app_only { 3.0 } else { 4.0 };
            let w = (inner - 10.0 * (buttons - 1.0)) / buttons;
            ui.horizontal(|ui| {
                if !p.app_only && Self::action(ui, "☰", "Apps", false, w).on_hover_text(format!("Abrir una app de {} en una ventana", p.name)).clicked() {
                    self.view = View::Apps { serial: p.serial.clone(), name: p.name.clone(), search: String::new() };
                    self.load_apps(&ctx, p.serial.clone());
                }
                if Self::action(ui, "📷", "Cámara", camera.is_some(), w).on_hover_text("Usar su cámara como webcam").clicked() {
                    self.toggle_tool(p, Tool::Camera, camera);
                }
                if Self::action(ui, "🎤", "Micrófono", mic.is_some(), w).on_hover_text("Usar su micrófono en el PC").clicked() {
                    self.toggle_tool(p, Tool::Mic, mic);
                }
                if Self::action(ui, "🔊", "Parlante", speaker.is_some(), w).on_hover_text("Que el sonido del PC salga por ahí").clicked() {
                    self.toggle_tool(p, Tool::Speaker, speaker);
                }
            });
        }
    }

    /// La música que suena en el PC, con sus botones.
    fn music_card(&mut self, ui: &mut egui::Ui, inner: f32) {
        let song = self.music.lock().unwrap().clone();
        if let Some(s) = song {
            egui::Frame::new().fill(CARD).corner_radius(16).inner_margin(egui::Margin { left: 10, right: 8, top: 8, bottom: 8 }).show(ui, |ui| {
                ui.set_width(inner - 18.0);
                ui.horizontal(|ui| {
                    let (art, _) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
                    ui.painter().rect_filled(art, 10, egui::Color32::from_rgb(0x2f, 0x3b, 0x3a));
                    ui.painter().text(art.center(), egui::Align2::CENTER_CENTER, "♪", egui::FontId::proportional(18.0), ACCENT);
                    let text_w = inner - 18.0 - 40.0 - 3.0 * 38.0 - 30.0;
                    ui.vertical(|ui| {
                        ui.set_width(text_w);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.add(egui::Label::new(egui::RichText::new(&s.title).size(13.5).strong().color(egui::Color32::WHITE)).truncate());
                        if !s.artist.is_empty() {
                            ui.add(egui::Label::new(egui::RichText::new(&s.artist).size(12.0).color(SUB)).truncate());
                        }
                    });
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if Self::round(ui, "⏮", false).clicked() {
                        let _ = self.music_tx.send(MusicCmd::Run(s.player.clone(), "Previous"));
                    }
                    if Self::round(ui, if s.playing { "⏸" } else { "▶" }, true).clicked() {
                        let _ = self.music_tx.send(MusicCmd::Run(s.player.clone(), "PlayPause"));
                        if let Some(m) = self.music.lock().unwrap().as_mut() {
                            m.playing = !m.playing;
                        }
                    }
                    if Self::round(ui, "⏭", false).clicked() {
                        let _ = self.music_tx.send(MusicCmd::Run(s.player.clone(), "Next"));
                    }
                });
            });
        }
    }

    // ---- Cuadro grande (`--cuadro`) ----

    /// La ventana grande: el mismo contenido que el panel, con aire. Se
    /// arrastra por el encabezado; Esc o 🗙 la cierran.
    fn ui_cuadro(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(Duration::from_secs(1));
        if OPEN_REQUEST.swap(false, Ordering::SeqCst) {
            activate(frame);
        }
        if self.anchor_at.elapsed() > Duration::from_secs(5) {
            self.refresh_anchor(&ctx);
        }
        self.check_tool(&ctx);
        // ENCAJE_NOTCH_VISTA=ajustes: tocar ⚙ al rato de abrir (para probar).
        static VISTA_PRUEBA: AtomicBool = AtomicBool::new(false);
        if self.started.elapsed() > Duration::from_millis(1500)
            && std::env::var("ENCAJE_NOTCH_VISTA").as_deref() == Ok("ajustes")
            && !VISTA_PRUEBA.swap(true, Ordering::SeqCst)
        {
            self.view = View::Settings { qr: false };
        }
        if self.popup {
            // Como un menú: clic fuera (pierde el foco) y se cierra.
            // Solo cuenta un foco que duró: al soltar el clic en la barra,
            // GNOME se lo devuelve un instante al panel, y eso no es «fuera».
            match ctx.input(|i| i.viewport().focused) {
                Some(true) => {
                    let at = *self.focus_at.get_or_insert_with(Instant::now);
                    if at.elapsed() > Duration::from_millis(400) {
                        self.had_focus = true;
                    }
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
                Some(false) if self.had_focus && self.started.elapsed() > Duration::from_millis(800) => {
                    let _ = std::fs::write(cuadro_closed_file(), now_ms().to_string());
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                _ => self.focus_at = None,
            }
            // Pedir el foco pocas veces y nunca otra vez después de tenerlo:
            // pedirlo sin parar le quita los clics a las demás ventanas.
            let due = [150u64, 600, 1200].get(usize::from(self.asked_focus)).copied();
            if self.focus_at.is_none() && !self.had_focus {
                if let Some(ms) = due {
                    if self.started.elapsed() >= Duration::from_millis(ms) {
                        self.asked_focus += 1;
                        activate(frame);
                    }
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
            }
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            match self.view {
                View::Open => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                _ => self.view = View::Open,
            }
        }

        let full = ui.max_rect();
        ui.painter().rect_filled(full, 28, BLACK);
        ui.painter().rect_stroke(full.shrink(0.5), 28, egui::Stroke::new(1.0, egui::Color32::from_white_alpha(22)), egui::StrokeKind::Inside);
        let area = full.shrink2(egui::vec2(28.0, 22.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area).layout(egui::Layout::top_down(egui::Align::Min)));
        match self.view {
            View::Open => self.cuadro_open(&mut child),
            _ => {
                // Configuración y apps: la misma columna del panel, al centro.
                let column = egui::Rect::from_min_size(
                    egui::pos2(area.center().x - (W_OPEN - 40.0) / 2.0, area.top()),
                    egui::vec2(W_OPEN - 40.0, area.height()),
                );
                let mut col = child.new_child(egui::UiBuilder::new().max_rect(column).layout(egui::Layout::top_down(egui::Align::Min)));
                if matches!(self.view, View::Apps { .. }) {
                    col.set_min_height(H_APPS - 40.0);
                    self.show_apps(&mut col);
                } else {
                    self.show_settings(&mut col);
                }
                let used = col.min_rect();
                child.allocate_rect(used, egui::Sense::hover());
            }
        }
        let used = child.min_rect();
        let window = ctx.input(|i| i.viewport().outer_rect);
        let screen = estilo::screen_of(&self.pantallas, &self.lugar, window).cloned();
        let max_h = screen.as_ref().map_or(1000.0, |p| p.usable_height() - 16.0);
        let size = egui::vec2(CUADRO_W, (used.bottom() - full.top() + 24.0).clamp(260.0, max_h).round());
        if (size - self.size).length() >= 1.0 {
            self.size = size;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            // Barra abajo: crece hacia arriba, la línea de abajo no se mueve.
            let at = match (self.bottom_anchor, window) {
                (Some((x, bottom)), _) => Some(egui::pos2(x, bottom - size.y)),
                (None, Some(w)) => Some(w.min),
                (None, None) => None,
            };
            // Siempre entera en su pantalla (si no, GNOME la mueve a su gusto).
            if let (Some(at), Some(screen)) = (at, &screen) {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(estilo::keep_inside(screen, at, size)));
            }
        }
    }

    fn cuadro_open(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let inner = CUADRO_W - 56.0;
        ui.spacing_mut().item_spacing = egui::vec2(12.0, 16.0);
        let devices = self.devices.lock().unwrap().clone();
        let servers = self.servers.lock().unwrap().clone();
        let monitor_on = servers.iter().any(|(_, k)| *k == Proc::Monitor);
        let input_on = servers.iter().any(|(_, k)| *k == Proc::Input);

        // Encabezado: se arrastra la ventana desde aquí (los botones encima).
        let head = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(inner, 52.0));
        let drag = ui.interact(head, egui::Id::new("cuadro-arrastre"), egui::Sense::click_and_drag());
        if drag.drag_started() {
            self.bottom_anchor = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        ui.allocate_ui_with_layout(head.size(), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_width(inner);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(egui::RichText::new("Encaje").size(22.0).strong().color(egui::Color32::WHITE));
                let status = match devices.as_deref() {
                    None => "Buscando tus aparatos…".to_owned(),
                    Some([]) => "Sin aparatos conectados".to_owned(),
                    Some([d]) => format!("{} · {}", d.name, if d.wifi { "por WiFi" } else { "por cable" }),
                    Some(list) => format!("{} aparatos conectados", list.len()),
                };
                ui.label(egui::RichText::new(status).size(12.5).color(SUB));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if Self::round(ui, "🗙", false).on_hover_text("Cerrar (Esc)").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if Self::round(ui, "⚙", false).on_hover_text("Configuración").clicked() {
                    self.view = View::Settings { qr: false };
                }
            });
        });

        // Las dos grandes, como en el Encaje original.
        let w = (inner - 14.0) / 2.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            if Self::hero(ui, "🖵", "Monitor", "La tablet como segundo monitor", monitor_on, w).clicked() {
                self.message = Some(toggle_server(Proc::Monitor, &servers));
            }
            if Self::hero(ui, "✋", "Controlar", "Maneja la tablet con tu ratón y teclado", input_on, w).clicked() {
                self.message = Some(toggle_server(Proc::Input, &servers));
            }
        });
        if let Some(msg) = &self.message {
            ui.add(egui::Label::new(egui::RichText::new(msg).size(12.5).color(TEXT)).wrap());
        }

        Self::section(ui, "Tus aparatos");
        match &devices {
            None => {
                ui.label(egui::RichText::new("Buscando…").size(13.0).color(SUB));
            }
            Some(list) if list.is_empty() => {
                egui::Frame::new().fill(CARD).corner_radius(18).inner_margin(16).show(ui, |ui| {
                    ui.set_width(inner - 32.0);
                    ui.label(egui::RichText::new("No hay ningún celular ni tablet conectado.").size(14.0).color(egui::Color32::WHITE));
                    ui.label(egui::RichText::new("Abre Encaje en la tablet o conéctala por cable.").size(12.5).color(SUB));
                });
            }
            Some(list) => {
                self.device_cards(ui, list, inner);
            }
        }
        if self.main_device().is_some() {
            Self::section(ui, "Herramientas");
            ui.spacing_mut().item_spacing.x = 10.0;
            self.tool_row(ui, inner);
        }
        if self.music.lock().unwrap().is_some() {
            Self::section(ui, "Sonando");
            self.music_card(ui, inner);
        }
    }

    fn section(ui: &mut egui::Ui, title: &str) {
        ui.add_space(-6.0);
        ui.label(egui::RichText::new(title).size(12.5).strong().color(SUB));
        ui.add_space(-8.0);
    }

    /// Una tarjeta grande: ícono, nombre, qué hace y si está encendida.
    fn hero(ui: &mut egui::Ui, icon: &str, title: &str, sub: &str, on: bool, width: f32) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 150.0), egui::Sense::click());
        let hover = resp.hovered();
        let (bg, fg, faint) = match (on, hover) {
            (true, false) => (ACCENT, ON_ACCENT, ON_ACCENT.gamma_multiply(0.75)),
            (true, true) => (ACCENT_HOVER, ON_ACCENT, ON_ACCENT.gamma_multiply(0.75)),
            (false, false) => (CARD, egui::Color32::WHITE, SUB),
            (false, true) => (BUTTON, egui::Color32::WHITE, SUB),
        };
        let p = ui.painter();
        p.rect_filled(rect, 22, bg);
        p.text(rect.left_top() + egui::vec2(22.0, 22.0), egui::Align2::LEFT_TOP, icon, egui::FontId::proportional(34.0), fg);
        p.text(rect.left_bottom() + egui::vec2(22.0, -48.0), egui::Align2::LEFT_BOTTOM, title, egui::FontId::proportional(20.0), fg);
        p.text(rect.left_bottom() + egui::vec2(22.0, -24.0), egui::Align2::LEFT_BOTTOM, sub, egui::FontId::proportional(12.5), faint);
        // La pastilla del estado, arriba a la derecha.
        let label = if on { "Encendido" } else { "Apagado" };
        let g = p.layout_no_wrap(label.to_owned(), egui::FontId::proportional(11.5), fg);
        let pill = egui::Rect::from_min_size(egui::pos2(rect.right() - 22.0 - g.size().x - 20.0, rect.top() + 22.0), egui::vec2(g.size().x + 20.0, 24.0));
        p.rect_filled(pill, 12, if on { egui::Color32::from_black_alpha(40) } else { HOVER });
        p.galley(pill.center() - g.size() / 2.0, g, fg);
        if hover {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        resp
    }

    fn load_apps(&mut self, ctx: &egui::Context, serial: String) {
        if self.apps.lock().unwrap().as_ref().is_some_and(|(s, _)| *s == serial) {
            return;
        }
        *self.apps.lock().unwrap() = None;
        let (apps, ctx) = (self.apps.clone(), ctx.clone());
        std::thread::spawn(move || {
            let icons = crate::app_window::icons(&serial);
            let list = crate::app_window::list(&serial).unwrap_or_default();
            let list = list
                .into_iter()
                .filter(|a| a.package != "dev.encaje")
                .map(|a| {
                    let icon = icons.as_ref().map(|d| d.join(format!("{}.png", a.package))).and_then(|p| {
                        let img = image::open(p).ok()?.resize(96, 96, image::imageops::FilterType::Triangle).to_rgba8();
                        let size = [img.width() as usize, img.height() as usize];
                        Some(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
                    });
                    AppEntry { package: a.package, label: a.label, icon }
                })
                .collect();
            *apps.lock().unwrap() = Some((serial, list));
            ctx.request_repaint();
        });
    }

    fn texture(&mut self, ctx: &egui::Context, a: &AppEntry) -> Option<egui::TextureHandle> {
        self.textures
            .entry(a.package.clone())
            .or_insert_with(|| Some(ctx.load_texture(&a.package, a.icon.clone()?, egui::TextureOptions::LINEAR)))
            .clone()
    }

    fn show_apps(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let View::Apps { serial, name, search } = &mut self.view else { return };
        let (serial, name) = (serial.clone(), name.clone());
        let mut back = false;
        ui.spacing_mut().item_spacing.y = 12.0;
        ui.horizontal(|ui| {
            if Self::round(ui, "⏴", false).on_hover_text("Atrás").clicked() {
                back = true;
            }
            ui.label(egui::RichText::new(format!("Apps de {name}")).size(15.0).strong().color(egui::Color32::WHITE));
        });
        let edit = egui::TextEdit::singleline(search)
            .hint_text("Buscar una app…")
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(12, 8))
            .font(egui::FontId::proportional(14.0));
        let resp = ui.add(edit);
        if !resp.has_focus() && !resp.lost_focus() {
            resp.request_focus();
        }
        let filter = search.trim().to_lowercase();
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

        let apps = self.apps.clone();
        let guard = apps.lock().unwrap();
        let mut open: Option<(String, String)> = None;
        match guard.as_ref().filter(|(s, _)| *s == serial) {
            None => {
                ui.label(egui::RichText::new("Buscando las apps…").size(13.0).color(SUB));
            }
            Some((_, list)) => {
                let shown: Vec<&AppEntry> = list
                    .iter()
                    .filter(|a| filter.is_empty() || a.label.to_lowercase().contains(&filter) || a.package.contains(&filter))
                    .collect();
                if shown.is_empty() {
                    let t = if list.is_empty() { "No se pudo leer la lista de apps." } else { "Ninguna app con ese nombre." };
                    ui.label(egui::RichText::new(t).size(13.0).color(SUB));
                }
                if enter && let Some(a) = shown.first() {
                    open = Some((a.package.clone(), a.label.clone()));
                }
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    let cell = egui::vec2(96.0, 92.0);
                    for row in shown.chunks(4) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            for a in row {
                                let (rect, r) = ui.allocate_exact_size(cell, egui::Sense::click());
                                if r.hovered() {
                                    ui.painter().rect_filled(rect, 14, egui::Color32::from_rgb(0x1f, 0x1f, 0x1f));
                                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                let icon = egui::Rect::from_center_size(rect.center_top() + egui::vec2(0.0, 34.0), egui::vec2(48.0, 48.0));
                                match self.texture(&ctx, a) {
                                    Some(t) => {
                                        ui.painter().image(t.id(), icon, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                                    }
                                    None => {
                                        ui.painter().rect_filled(icon, 14, egui::Color32::from_rgb(0x2f, 0x3b, 0x3a));
                                        let letter: String = a.label.chars().take(1).collect::<String>().to_uppercase();
                                        ui.painter().text(icon.center(), egui::Align2::CENTER_CENTER, letter, egui::FontId::proportional(20.0), egui::Color32::WHITE);
                                    }
                                }
                                let label: String = if a.label.chars().count() > 13 {
                                    a.label.chars().take(12).collect::<String>() + "…"
                                } else {
                                    a.label.clone()
                                };
                                ui.painter().text(rect.center_bottom() - egui::vec2(0.0, 12.0), egui::Align2::CENTER_CENTER, label,
                                    egui::FontId::proportional(11.5), TEXT);
                                if r.on_hover_text(&a.label).clicked() {
                                    open = Some((a.package.clone(), a.label.clone()));
                                }
                            }
                        });
                    }
                });
            }
        }
        drop(guard);
        if let Some((package, _)) = open {
            launch(&["--app", &package], Some(&serial));
            Self::close(&ctx);
        }
        if back {
            self.view = View::Open;
        }
    }

    fn toggle_tool(&mut self, d: &Device, tool: Tool, running: Option<i32>) {
        let pidfile = runtime_file(tool.pidfile());
        if let Some(pid) = running {
            // SIGTERM: suelta la cámara o el audio del aparato en orden.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let _ = std::fs::remove_file(pidfile);
            self.message = None;
            return;
        }
        use std::os::unix::process::CommandExt;
        let log = runtime_file(tool.log());
        let err = std::fs::File::create(&log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
        let mut cmd = child_command();
        cmd.arg(tool.arg());
        if matches!(tool, Tool::Camera) && prefs()["frontal"].as_bool().unwrap_or(false) {
            cmd.arg("--frontal");
        }
        let child = cmd
            .env("ANDROID_SERIAL", &d.serial)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(err)
            .process_group(0)
            .spawn();
        match child {
            Ok(c) => {
                let _ = std::fs::write(pidfile, c.id().to_string());
                self.message = Some(match tool {
                    Tool::Camera => format!("Cámara de {} encendida: elige «Cámara de Encaje» en Meet, Zoom o Discord.", d.name),
                    Tool::Mic => format!("Micrófono de {} encendido: ya es el micrófono del PC.", d.name),
                    Tool::Speaker => format!("El sonido del PC ahora sale por {}.", d.name),
                });
                self.tool_check = Some((tool, Instant::now()));
            }
            Err(e) => self.message = Some(format!("No se pudo encender: {e}")),
        }
    }

    /// Si la cámara o el audio se caen al arrancar, decir por qué.
    fn check_tool(&mut self, ctx: &egui::Context) {
        let Some((tool, t)) = self.tool_check else { return };
        if t.elapsed() < Duration::from_millis(3000) {
            ctx.request_repaint_after(Duration::from_millis(300));
            return;
        }
        self.tool_check = None;
        if alive(tool.pidfile(), tool.arg()).is_none() {
            let err = std::fs::read_to_string(runtime_file(tool.log())).unwrap_or_default();
            self.message = Some(if err.contains("v4l2loopback") || err.contains("cámara virtual") {
                "Falta la cámara virtual: corre «encaje --preparar-camara» una vez.".into()
            } else if err.contains("pactl") || err.contains("parec") {
                "Falta pactl (paquete pulseaudio-utils) para el audio.".into()
            } else {
                let last = err.lines().rev().find(|l| l.contains("Error") || l.contains("error")).unwrap_or("").trim().to_owned();
                if last.is_empty() { "Se detuvo al arrancar.".into() } else { format!("Se detuvo: {last}") }
            });
        }
    }
}

#[derive(Clone, Copy)]
enum Tool {
    Camera,
    Mic,
    Speaker,
}

impl Tool {
    fn arg(self) -> &'static str {
        match self {
            Tool::Camera => "--camara",
            Tool::Mic => "--microfono",
            Tool::Speaker => "--parlante",
        }
    }
    fn pidfile(self) -> &'static str {
        match self {
            Tool::Camera => "encaje-camara.pid",
            Tool::Mic => "encaje-microfono.pid",
            Tool::Speaker => "encaje-parlante.pid",
        }
    }
    fn log(self) -> &'static str {
        match self {
            Tool::Camera => "encaje-camara.log",
            Tool::Mic => "encaje-microfono.log",
            Tool::Speaker => "encaje-parlante.log",
        }
    }
}

impl eframe::App for Notch {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        if std::env::var_os("ENCAJE_PRUEBA_FONDO").is_some() {
            return [0.4, 0.4, 0.4, 1.0];
        }
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.heartbeat.store(self.started.elapsed().as_millis() as u64, Ordering::Relaxed);
        // Mutter ignora el pedido si la ventana aún no está mostrada (y a
        // veces lo pierde después): se revisa cada 2 s y se repite si falta.
        // También el cuadro: fuera de la barra de tareas, como el borde. Al
        // abrirse se pide seguido (cada 100 ms los primeros 3 s) para que no
        // se alcance a ver en la barra; lo que se pone antes de mostrarla no
        // sirve, al mostrarla se reescribe.
        let every = if self.cuadro && self.started.elapsed() < Duration::from_secs(3) {
            Duration::from_millis(100)
        } else {
            Duration::from_secs(2)
        };
        if self.started.elapsed() > Duration::from_millis(150) && self.above_at.is_none_or(|t| t.elapsed() > every) {
            self.above_at = Some(Instant::now());
            above(frame, !self.cuadro);
        }
        if self.cuadro {
            ctx.request_repaint_after(every);
            self.ui_cuadro(ui, frame);
            return;
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        if self.anchor_at.elapsed() > Duration::from_secs(5) {
            self.refresh_anchor(&ctx);
        }
        self.watch_devices();
        self.check_tool(&ctx);
        if self.toast.as_ref().is_some_and(Toast::done) {
            self.toast = None;
        }
        if self.toast.is_none() && !self.open {
            if let Some(mut t) = self.notes.lock().unwrap().pop_front() {
                t.at = Instant::now();
                self.toast = Some(t);
            }
        }

        let fijo = std::env::var_os("ENCAJE_NOTCH_FIJO").is_some();
        let inside = ctx.input(|i| i.pointer.has_pointer());
        let _ = CTX.set(ctx.clone());
        if self.estilo == Estilo::Cuadro {
            // Con el estilo Cuadro, el atajo y el menú abren la ventana grande.
            if TOGGLE_REQUEST.swap(false, Ordering::SeqCst) {
                toggle_cuadro();
            }
            if OPEN_REQUEST.swap(false, Ordering::SeqCst) {
                FROM_KEYS.store(false, Ordering::SeqCst);
                open_cuadro();
            }
        }
        if TOGGLE_REQUEST.swap(false, Ordering::SeqCst) {
            if self.open {
                self.open = false;
                self.hover_since = None;
                self.held_until = None;
            } else {
                // Con el teclado el ratón puede estar en cualquier lado: se
                // queda abierto hasta Esc, el atajo otra vez, o que el ratón
                // entre y salga.
                OPEN_REQUEST.store(true, Ordering::SeqCst);
                FROM_KEYS.store(true, Ordering::SeqCst);
            }
        }
        if OPEN_REQUEST.swap(false, Ordering::SeqCst) {
            // Desde el menú: desplegar y esperar al ratón un rato antes de plegar.
            self.toast = None;
            self.hover_since = None;
            self.pointer_out = None;
            let hold = if FROM_KEYS.swap(false, Ordering::SeqCst) { HELD_FROM_KEYS } else { HELD_FROM_MENU };
            self.held_until = Some(Instant::now() + hold);
            activate(frame);
            if !self.open {
                self.open = true;
                if self.morph[1] < 0.01 {
                    let size = self.open_size;
                    self.fit(&ctx, size);
                }
            }
        }
        if inside {
            self.held_until = None;
        }
        let held = self.held_until.is_some_and(|t| Instant::now() < t);
        if held {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        if self.start_apps && let Some(p) = self.main_device().filter(|p| !p.app_only) {
            self.start_apps = false;
            self.open = true;
            self.view = View::Apps { serial: p.serial.clone(), name: p.name.clone(), search: String::new() };
            self.load_apps(&ctx, p.serial);
        }
        if fijo && !self.open {
            self.open = true;
            let vista = std::env::var("ENCAJE_NOTCH_VISTA").unwrap_or_default();
            if vista == "ajustes" || vista == "abrir-con" {
                self.view = View::Settings { qr: false };
            }
            if vista == "abrir-con" {
                self.choosing = Some("com.whatsapp".into());
            }
        }
        let on_toast = inside && self.toast.as_ref().is_some_and(Toast::rich);
        if self.moving {
            // Moviéndolo: nada de desplegarse.
            self.open = false;
            self.hover_since = None;
            self.held_until = None;
        } else if on_toast {
            // Encima de una notificación: se queda quieta (tocarla abre la app).
            if let Some(t) = self.toast.as_mut() {
                if t.at.elapsed() > GROW {
                    t.at = Instant::now() - GROW;
                }
            }
            self.hover_since = None;
        } else if !self.open {
            // La rayita: abrir si el ratón se queda un momento en ella.
            if inside {
                let since = *self.hover_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= DWELL && self.estilo == Estilo::Cuadro {
                    // Una vez por visita: si se cierra el cuadro con el ratón
                    // aquí, no se vuelve a abrir hasta salir y entrar.
                    if self.cuadro_armed {
                        self.cuadro_armed = false;
                        open_cuadro();
                    }
                } else if since.elapsed() >= DWELL {
                    self.open = true;
                    self.pointer_out = None;
                    self.toast = None;
                    // Al tamaño de la última vez de una: sin cuadros a medias.
                    if self.morph[1] < 0.01 {
                        let size = self.open_size;
                        self.fit(&ctx, size);
                    }
                } else {
                    ctx.request_repaint_after(Duration::from_millis(30));
                }
            } else {
                self.hover_since = None;
                self.cuadro_armed = true;
            }
        } else if !fijo {
            // Desplegado: plegar al sacar el ratón, con Esc o al usar un botón.
            let typing = ctx.memory(|m| m.focused().is_some());
            let mut fold = ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::new("encaje-plegar"))).unwrap_or(false);
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                match self.view {
                    View::Apps { .. } | View::Settings { .. } => self.view = View::Open,
                    View::Open => fold = true,
                }
            }
            if inside || held {
                self.pointer_out = None;
            } else {
                let out = *self.pointer_out.get_or_insert_with(Instant::now);
                if out.elapsed() > if typing { TYPING_GRACE } else { HOVER_GRACE } {
                    fold = true;
                }
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            if fold {
                self.open = false;
                self.hover_since = None;
                ctx.memory_mut(|m| m.surrender_focus(m.focused().unwrap_or(egui::Id::NULL)));
            }
        }

        let full = ui.max_rect();
        self.step_morph(&ctx);
        let shown = self.open || self.morph[1] > 0.004;
        if !shown && self.morph != [0.0; 2] {
            // Terminó de cerrarse.
            self.morph = [0.0; 2];
            self.morph_v = [0.0; 2];
            self.view = View::Open;
        }
        if !shown && self.moving {
            self.draw_moving(ui, &ctx, full);
            return;
        }
        if !shown {
            match self.toast.take() {
                Some(mut t) => {
                    self.draw_toast(ui, &ctx, &mut t, full);
                    self.toast = Some(t);
                }
                None => self.draw_folded(ui, &ctx, full),
            }
            return;
        }

        // Desplegado (o a medio camino): la muesca crece hasta el panel, que
        // cuelga de la barra (arriba recto, abajo redondeado). La ventana ya
        // tiene el tamaño final y es transparente: solo crece el dibujo.
        let [pw, ph] = [self.morph[0].clamp(0.0, 1.0), self.morph[1].clamp(0.0, 1.0)];
        let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
        let folded = self.folded_size();
        let w = lerp(folded.x, full.width(), pw);
        let h = lerp(folded.y, full.height(), ph);
        let shape = estilo::attach(full, self.lugar.borde, egui::vec2(w, h));
        if !self.estilo.floats() {
            let bump = self.bump_color();
            let ink = (ph * 5.0).min(1.0);
            if ink < 1.0 && self.estilo == Estilo::Muesca {
                estilo::draw_bump(ui.painter(), full, self.lugar.borde, BUMP_W, BUMP_FLARE, LINE_H, bump.gamma_multiply(1.0 - ink));
            }
            let r = lerp(2.0, RADIUS as f32, ph).min(h / 2.0) as u8;
            ui.painter().rect_filled(shape, self.corners(r), bump.lerp_to_gamma(BLACK, ink));
        } else {
            // La isla ya es negra: solo crece, de píldora a panel.
            let r = lerp(folded.y / 2.0, RADIUS as f32, ph).min(h / 2.0) as u8;
            ui.painter().rect_filled(shape, self.corners(r), BLACK);
        }
        let width = if matches!(self.view, View::Apps { .. }) { W_APPS } else { W_OPEN };
        let content = egui::Rect::from_min_max(full.min + egui::vec2(20.0, TOP), egui::pos2(full.min.x + width - 20.0, full.max.y - 18.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(content).layout(egui::Layout::top_down(egui::Align::Min)));
        // El contenido aparece cuando el panel ya casi llegó (y se va primero).
        child.set_opacity(((ph - 0.55) / 0.4).clamp(0.0, 1.0));
        child.set_clip_rect(shape.shrink(1.0));
        match self.view {
            View::Open => self.show_open(&mut child),
            View::Apps { .. } => self.show_apps(&mut child),
            View::Settings { .. } => self.show_settings(&mut child),
        }
        let used = child.min_rect();
        let size = match self.view {
            View::Apps { .. } => egui::vec2(W_APPS, H_APPS),
            _ => egui::vec2(W_OPEN, (used.bottom() - full.top() + 20.0).max(120.0)),
        };
        if matches!(self.view, View::Open) {
            self.open_size = size;
        }
        self.fit(&ctx, size);
    }
}

// ---- Configuración ----

fn prefs_file() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
        .join("encaje")
        .join("borde.json")
}

fn prefs() -> serde_json::Value {
    std::fs::read(prefs_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| serde_json::json!({}))
}

pub fn pref_pub(key: &str) -> Option<serde_json::Value> {
    prefs().get(key).cloned()
}

pub fn set_pref_pub(key: &str, value: serde_json::Value) {
    set_pref(key, value)
}

fn set_pref(key: &str, value: serde_json::Value) {
    let mut p = prefs();
    p[key] = value;
    let path = prefs_file();
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let _ = std::fs::write(path, p.to_string());
}

fn autostart_file() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
        .join("autostart")
        .join("encaje-borde.desktop")
}

/// Arrancar (o no) el borde con la sesión.
fn set_autostart(on: bool) -> std::io::Result<()> {
    let path = autostart_file();
    if !on {
        return std::fs::remove_file(path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) });
    }
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(
        path,
        format!(
            "[Desktop Entry]\nType=Application\nName=Encaje\nComment=Tus aparatos al pasar el ratón bajo la barra\nExec=\"{}\" --borde\nIcon=phone\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
            program().display()
        ),
    )
}

impl Notch {
    /// Un interruptor con texto a la izquierda. Devuelve true si cambió.
    fn switch(ui: &mut egui::Ui, title: &str, sub: &str, on: &mut bool, width: f32) -> bool {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 48.0), egui::Sense::click());
        let p = ui.painter();
        p.text(rect.left_top() + egui::vec2(0.0, 6.0), egui::Align2::LEFT_TOP, title, egui::FontId::proportional(13.5), egui::Color32::WHITE);
        p.text(rect.left_top() + egui::vec2(0.0, 26.0), egui::Align2::LEFT_TOP, sub, egui::FontId::proportional(11.5), SUB);
        let track = egui::Rect::from_center_size(egui::pos2(rect.right() - 22.0, rect.center().y), egui::vec2(40.0, 22.0));
        p.rect_filled(track, 11, if *on { ACCENT } else { HOVER });
        let x = if *on { track.right() - 11.0 } else { track.left() + 11.0 };
        p.circle_filled(egui::pos2(x, track.center().y), 8.0, if *on { ON_ACCENT } else { egui::Color32::WHITE });
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            *on = !*on;
            return true;
        }
        false
    }

    /// «Al tocar una notificación»: con qué se abre cada app del celular.
    fn show_open_with(&mut self, ui: &mut egui::Ui, inner: f32) {
        let apps = prefs()["apps_avisos"].as_object().cloned().unwrap_or_default();
        let mut apps: Vec<(String, String)> = apps.into_iter().map(|(k, v)| (k, v.as_str().unwrap_or_default().to_owned())).collect();
        if let Some(p) = &self.choosing {
            if !apps.iter().any(|(k, _)| k == p) {
                apps.push((p.clone(), short_name(p)));
            }
        }
        if apps.is_empty() {
            return;
        }
        apps.sort_by_key(|(_, l)| l.to_lowercase());
        let w = inner - 28.0;
        egui::Frame::new().fill(CARD).corner_radius(16).inner_margin(14).show(ui, |ui| {
            ui.set_width(w);
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(egui::RichText::new("Al tocar una notificación").size(13.5).color(egui::Color32::WHITE));
            ui.label(egui::RichText::new("Automático: la app del PC si hay una; si no, la del celular.").size(11.5).color(SUB));
            ui.add_space(4.0);
            egui::ScrollArea::vertical().id_salt("abrir-con").max_height(if self.choosing.is_some() { 260.0 } else { 150.0 }).show(ui, |ui| {
                for (package, label) in &apps {
                    let choice = open_choice(package);
                    let guess = self
                        .pc_guess
                        .entry(package.clone())
                        .or_insert_with(|| crate::pc_apps::find(label, package).and_then(|d| Some((d.clone(), crate::pc_apps::name_of(&d)?))))
                        .clone();
                    let shown = match choice.as_str() {
                        "auto" => match &guess {
                            Some((_, n)) => format!("Automático ({n})"),
                            None => "Automático (celular)".into(),
                        },
                        "celular" => "El celular".into(),
                        path => self
                            .pc_list
                            .get_or_insert_with(crate::pc_apps::all)
                            .iter()
                            .find(|(_, p)| p.to_string_lossy() == path)
                            .map(|(n, _)| n.clone())
                            .unwrap_or_else(|| "Automático".into()),
                    };
                    let open = self.choosing.as_deref() == Some(package.as_str());
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 34.0), egui::Sense::click());
                    if resp.hovered() || open {
                        ui.painter().rect_filled(rect, 10, BUTTON);
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let p = ui.painter();
                    p.text(rect.left_center() + egui::vec2(10.0, 0.0), egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(13.0), egui::Color32::WHITE);
                    p.text(rect.right_center() - egui::vec2(10.0, 0.0), egui::Align2::RIGHT_CENTER, format!("{shown}  {}", if open { "⏶" } else { "⏷" }), egui::FontId::proportional(12.0), if choice == "auto" { SUB } else { ACCENT });
                    if resp.clicked() {
                        self.choosing = if open { None } else { Some(package.clone()) };
                        self.pc_search.clear();
                    }
                    if !open {
                        continue;
                    }
                    // Las opciones, debajo de la fila.
                    let list = self.pc_list.get_or_insert_with(crate::pc_apps::all).clone();
                    let mut pick: Option<String> = None;
                    ui.indent("opciones", |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        let row = |ui: &mut egui::Ui, text: &str, on: bool| {
                            let (r, resp) = ui.allocate_exact_size(egui::vec2(w - 30.0, 26.0), egui::Sense::click());
                            if resp.hovered() {
                                ui.painter().rect_filled(r, 8, HOVER);
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            let dot = r.left_center() + egui::vec2(14.0, 0.0);
                            let color = if on { ACCENT } else { TEXT };
                            ui.painter().circle_stroke(dot, 5.5, egui::Stroke::new(1.5, color));
                            if on {
                                ui.painter().circle_filled(dot, 3.0, color);
                            }
                            ui.painter().text(r.left_center() + egui::vec2(28.0, 0.0), egui::Align2::LEFT_CENTER, text,
                                egui::FontId::proportional(12.5), color);
                            resp.clicked()
                        };
                        if row(ui, "Automático", choice == "auto") {
                            pick = Some("auto".into());
                        }
                        if row(ui, "El celular (en una ventana)", choice == "celular") {
                            pick = Some("celular".into());
                        }
                        ui.add_space(4.0);
                        let edit = egui::TextEdit::singleline(&mut self.pc_search)
                            .hint_text("Buscar una app del PC…")
                            .desired_width(w - 30.0)
                            .margin(egui::Margin::symmetric(10, 6))
                            .font(egui::FontId::proportional(12.5));
                        ui.add(edit);
                        let q = self.pc_search.trim().to_lowercase();
                        // Primero las que más se parecen.
                        let suggested = guess.as_ref().map(|(p, _)| p.clone());
                        let mut shown_apps: Vec<&(String, PathBuf)> =
                            list.iter().filter(|(n, _)| q.is_empty() || n.to_lowercase().contains(&q)).collect();
                        if let Some(s) = &suggested {
                            shown_apps.sort_by_key(|(_, p)| p != s);
                        }
                        for (name, path) in shown_apps.into_iter().take(40) {
                            let path_s = path.to_string_lossy();
                            if row(ui, name, choice == path_s) {
                                pick = Some(path_s.into_owned());
                            }
                        }
                    });
                    if let Some(c) = pick {
                        set_open_choice(package, &c);
                        self.choosing = None;
                    }
                }
            });
        });
    }

    fn show_settings(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let inner = W_OPEN - 40.0;
        let View::Settings { qr } = self.view else { return };
        let mut back = false;
        ui.spacing_mut().item_spacing.y = 10.0;
        ui.allocate_ui_with_layout(egui::vec2(inner, 38.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            if Self::round(ui, "⏴", false).on_hover_text("Atrás").clicked() {
                back = true;
            }
            ui.label(egui::RichText::new("Configuración").size(15.0).strong().color(egui::Color32::WHITE));
        });

        // Si no cabe en la pantalla (monitor bajo o borde abajo), se desplaza.
        let limit = Pantalla::pick(&self.pantallas, &self.lugar).map_or(800.0, |p| p.usable_height() - 150.0).max(300.0);
        egui::ScrollArea::vertical().max_height(limit).min_scrolled_height(limit).auto_shrink([false, true]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.set_width(inner);
            self.settings_body(ui, &ctx, inner, qr);
        });
        if let Some(msg) = &self.message {
            ui.add(egui::Label::new(egui::RichText::new(msg).size(12.0).color(TEXT)).wrap());
        }
        if back {
            self.view = View::Open;
        }
    }

    fn settings_body(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, inner: f32, qr: bool) {
        let ctx = ctx.clone();
        // La forma del borde.
        egui::Frame::new().fill(CARD).corner_radius(16).inner_margin(14).show(ui, |ui| {
            ui.set_width(inner - 28.0);
            ui.label(egui::RichText::new("Estilo del borde").size(13.5).color(egui::Color32::WHITE));
            ui.label(egui::RichText::new(self.estilo.hint()).size(11.5).color(SUB));
            ui.add_space(4.0);
            let n = Estilo::ALL.len() as f32;
            let w = (inner - 28.0 - 10.0 * (n - 1.0)) / n;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                for e in Estilo::ALL {
                    if Self::action(ui, e.icon(), e.label(), e == self.estilo, w).on_hover_text(e.hint()).clicked() {
                        self.set_estilo(&ctx, e);
                        // La pestaña es para un lado: si estaba arriba, a la derecha.
                        if e == Estilo::Pestana && !self.lugar.borde.vertical() {
                            self.lugar.borde = Borde::Derecha;
                            self.lugar.pos = 0.5;
                            self.size = egui::Vec2::ZERO;
                        }
                        self.save_aspecto();
                    }
                }
            });
        });

        // Dónde: borde, monitor, punto del borde, o arrastrarlo.
        egui::Frame::new().fill(CARD).corner_radius(16).inner_margin(14).show(ui, |ui| {
            ui.set_width(inner - 28.0);
            ui.label(egui::RichText::new("Dónde va").size(13.5).color(egui::Color32::WHITE));
            ui.label(egui::RichText::new("En cualquier borde y en cualquier monitor").size(11.5).color(SUB));
            ui.add_space(4.0);
            let w = (inner - 28.0 - 10.0 * 3.0) / 4.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                for b in Borde::ALL {
                    if Self::action(ui, b.icon(), b.label(), b == self.lugar.borde, w).clicked() {
                        let lugar = Lugar { borde: b, ..self.lugar.clone() };
                        self.set_lugar(&ctx, lugar);
                    }
                }
            });
            // Con más de un monitor: elegir en cuál.
            if self.pantallas.len() > 1 {
                ui.add_space(6.0);
                let list: Vec<Pantalla> = self.pantallas.iter().take(4).cloned().collect();
                let n = list.len() as f32;
                let w = (inner - 28.0 - 10.0 * (n - 1.0)) / n;
                let current = Pantalla::pick(&self.pantallas, &self.lugar).map(|p| p.name.clone());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    for p in &list {
                        let label = if p.primary { format!("{} ★", p.name) } else { p.name.clone() };
                        let size = format!("{}×{}", p.rect.width() as i32, p.rect.height() as i32);
                        if Self::action(ui, "🖵", &label, current.as_deref() == Some(p.name.as_str()), w).on_hover_text(size).clicked() {
                            let lugar = Lugar { monitor: (!p.primary).then(|| p.name.clone()), ..self.lugar.clone() };
                            self.set_lugar(&ctx, lugar);
                        }
                    }
                });
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let (a, b) = if self.lugar.borde.vertical() { ("Arriba", "Abajo") } else { ("Izquierda", "Derecha") };
                ui.label(egui::RichText::new(a).size(11.5).color(SUB));
                let mut pct = self.lugar.pos * 100.0;
                ui.spacing_mut().slider_width = inner - 28.0 - 190.0;
                let r = ui.add(egui::Slider::new(&mut pct, 0.0..=100.0).show_value(false));
                ui.label(egui::RichText::new(b).size(11.5).color(SUB));
                if r.changed() {
                    self.lugar.pos = pct / 100.0;
                    self.size = egui::Vec2::ZERO;
                }
                if r.drag_stopped() || (r.changed() && !r.dragged()) {
                    self.save_aspecto();
                }
            });
            ui.add_space(6.0);
            if !self.cuadro && Self::action(ui, "✋", "Moverlo arrastrando", false, inner - 28.0).on_hover_text("Arrástralo a cualquier borde de cualquier monitor").clicked() {
                self.moving = true;
                self.view = View::Open;
                self.open = false;
                self.size = egui::Vec2::ZERO;
            }
        });

        egui::Frame::new().fill(CARD).corner_radius(16).inner_margin(egui::Margin::symmetric(14, 6)).show(ui, |ui| {
            ui.set_width(inner - 28.0);
            let mut auto = autostart_file().exists();
            if Self::switch(ui, "Abrir al iniciar sesión", "La rayita de Encaje bajo la barra, siempre lista", &mut auto, inner - 28.0) {
                if let Err(e) = set_autostart(auto) {
                    self.message = Some(format!("No se pudo cambiar: {e}"));
                }
                set_pref("autostart_elegido", serde_json::json!(true));
            }
            let mut front = prefs()["frontal"].as_bool().unwrap_or(false);
            if Self::switch(ui, "Cámara de adelante", "La de las selfies, en vez de la de atrás", &mut front, inner - 28.0) {
                set_pref("frontal", serde_json::Value::Bool(front));
            }
            let mut wireless = prefs()["inalambrico"].as_bool().unwrap_or(true);
            if Self::switch(ui, "Sin cable", "Al desenchufarlo, el celular sigue conectado por WiFi", &mut wireless, inner - 28.0) {
                set_pref("inalambrico", serde_json::Value::Bool(wireless));
            }
            let mut notes = prefs()["notificaciones"].as_bool().unwrap_or(true);
            if Self::switch(ui, "Notificaciones del celular", "Mensajes y llamadas bajan del borde", &mut notes, inner - 28.0) {
                set_pref("notificaciones", serde_json::Value::Bool(notes));
            }
        });
        // Atajo de teclado y primeros pasos.
        egui::Frame::new().fill(CARD).corner_radius(16).inner_margin(14).show(ui, |ui| {
            ui.set_width(inner - 28.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(inner - 28.0 - 200.0);
                    ui.label(egui::RichText::new("Atajo de teclado").size(13.5).color(egui::Color32::WHITE));
                    let now = prefs().get("atajo").and_then(|v| v.as_str().map(str::to_owned));
                    let sub = match now {
                        Some(t) => format!("{t} abre y cierra Encaje"),
                        None => "Sin atajo todavía".to_owned(),
                    };
                    ui.label(egui::RichText::new(sub).size(11.5).color(SUB));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if Self::action(ui, "👋", "Primeros pasos", false, 96.0).clicked() {
                        let _ = launch(&["--primeros-pasos"], None);
                        ctx.data_mut(|d| d.insert_temp(egui::Id::new("encaje-plegar"), true));
                    }
                    if Self::action(ui, "⌨", "Cambiar", false, 86.0).clicked() {
                        set_pref("atajo_pedido", serde_json::json!(true));
                        std::thread::spawn(|| {
                            if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                                let _ = rt.block_on(crate::shortcut::configure());
                            }
                        });
                        ctx.data_mut(|d| d.insert_temp(egui::Id::new("encaje-plegar"), true));
                    }
                });
            });
        });
        self.show_open_with(ui, inner);

        // Conectar por WiFi: el QR de siempre, aquí.
        egui::Frame::new().fill(CARD).corner_radius(16).inner_margin(14).show(ui, |ui| {
            ui.set_width(inner - 28.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(inner - 28.0 - 150.0);
                    ui.label(egui::RichText::new("Conectar por WiFi").size(13.5).color(egui::Color32::WHITE));
                    ui.label(egui::RichText::new("Escanea el QR con la app de Encaje en la tablet. El monitor aparece cuando la tablet entra.").size(11.5).color(SUB));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !qr {
                        if Self::action(ui, "📶", "Mostrar QR", false, 120.0).clicked() {
                            self.view = View::Settings { qr: true };
                            let servers = self.servers.lock().unwrap().clone();
                            if !servers.iter().any(|(_, k)| *k == Proc::Monitor) {
                                self.message = Some(toggle_server(Proc::Monitor, &servers));
                            }
                        }
                    }
                });
            });
            if qr {
                let port = crate::gui::config_port();
                match crate::lan::qr_link(port) {
                    Some(link) => {
                        if self.qr.as_ref().is_none_or(|(l, _)| *l != link) {
                            if let Some(img) = qr_image(&link) {
                                self.qr = Some((link.clone(), ctx.load_texture("encaje-qr", img, egui::TextureOptions::NEAREST)));
                            }
                        }
                        if let Some((_, tex)) = &self.qr {
                            ui.vertical_centered(|ui| {
                                ui.add(egui::Image::new(tex).fit_to_exact_size(egui::vec2(180.0, 180.0)));
                                let ip = crate::lan::addresses_best_first().first().map(|ip| format!("{ip}:{port}")).unwrap_or_default();
                                ui.label(egui::RichText::new(format!("O escribe {ip} en la tablet")).size(12.0).color(SUB));
                            });
                        }
                    }
                    None => {
                        ui.label(egui::RichText::new("Este PC no está en ninguna red WiFi.").size(12.0).color(LOW));
                    }
                }
            }
        });

        ui.horizontal(|ui| {
            if Self::action(ui, "🐞", "Reportar un problema", false, inner / 2.0 - 5.0).on_hover_text("Guarda un informe y abre la página para enviarlo").clicked() {
                std::thread::spawn(|| {
                    if let Ok(path) = crate::diagnose::write_report() {
                        let text = std::fs::read_to_string(&path).unwrap_or_default();
                        let _ = Command::new("xdg-open").arg(&path).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
                        let _ = Command::new("xdg-open").arg(crate::diagnose::issue_url(&text)).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
                    }
                });
                self.message = Some("Preparando el informe…".into());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(format!("Encaje {}", env!("CARGO_PKG_VERSION"))).size(11.5).color(SUB));
            });
        });
    }
}

/// El QR en blanco y negro, con su margen, como imagen.
fn qr_image(link: &str) -> Option<egui::ColorImage> {
    let code = qrcode::QrCode::with_error_correction_level(link.as_bytes(), qrcode::EcLevel::M).ok()?;
    let n = code.width();
    let quiet = 2;
    let side = n + quiet * 2;
    let colors = code.to_colors();
    let mut px = vec![egui::Color32::WHITE; side * side];
    for y in 0..n {
        for x in 0..n {
            if colors[y * n + x] == qrcode::Color::Dark {
                px[(y + quiet) * side + x + quiet] = egui::Color32::BLACK;
            }
        }
    }
    Some(egui::ColorImage::new([side, side], px))
}

/// Los monitores, en píxeles de X11, con su nombre (eDP-1, HDMI-1…). Lo
/// usable de arriba sale de _NET_WORKAREA (Mutter lo publica): la barra de
/// GNOME solo está en el principal.
fn pantallas() -> Option<Vec<Pantalla>> {
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let monitors = conn.randr_get_monitors(root, true).ok()?.reply().ok()?.monitors;
    let atom = conn.intern_atom(false, b"_NET_WORKAREA").ok()?.reply().ok()?.atom;
    let work = conn.get_property(false, root, atom, AtomEnum::CARDINAL, 0, 4).ok()?.reply().ok()?;
    let work: Vec<u32> = work.value32().map(|v| v.collect()).unwrap_or_default();
    let (work_top, work_bottom) = match work[..] {
        [_, y, _, h, ..] => (y as f32, (y + h) as f32),
        _ => (0.0, f32::MAX),
    };
    // GNOME publica lo usable de cada monitor (_GTK_WORKAREAS_D0: x, y, ancho,
    // alto, uno tras otro); _NET_WORKAREA es uno solo para todos juntos.
    let per_monitor: Vec<egui::Rect> = conn
        .intern_atom(false, b"_GTK_WORKAREAS_D0")
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|a| conn.get_property(false, root, a.atom, AtomEnum::CARDINAL, 0, 256).ok()?.reply().ok())
        .and_then(|r| r.value32().map(|v| v.collect::<Vec<u32>>()))
        .unwrap_or_default()
        .chunks_exact(4)
        .map(|c| egui::Rect::from_min_size(egui::pos2(c[0] as f32, c[1] as f32), egui::vec2(c[2] as f32, c[3] as f32)))
        .collect();
    let out: Vec<Pantalla> = monitors
        .iter()
        .map(|m| {
            let name = conn
                .get_atom_name(m.name)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| String::from_utf8_lossy(&r.name).into_owned())
                .unwrap_or_default();
            let rect = egui::Rect::from_min_size(egui::pos2(f32::from(m.x), f32::from(m.y)), egui::vec2(f32::from(m.width), f32::from(m.height)));
            let (top, bottom) = match per_monitor.iter().find(|w| rect.contains(w.center())) {
                Some(w) => (w.top().max(rect.top()), w.bottom().min(rect.bottom())),
                None if m.primary => (work_top.max(rect.top()), work_bottom.min(rect.bottom())),
                None => (rect.top(), rect.bottom()),
            };
            Pantalla { name, rect, primary: m.primary, top, bottom }
        })
        .collect();
    (!out.is_empty()).then_some(out)
}

/// Pide al gestor de ventanas «siempre encima» y fuera de la barra de
/// tareas. Tiene que ir con la ventana ya mostrada: lo que winit pone antes,
/// Mutter lo ignora. `sticky_too`: además en todos los escritorios (el
/// borde); el cuadro solo se saca de la barra y de Actividades.
fn above(frame: &eframe::Frame, sticky_too: bool) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt, EventMask};
    let Ok(handle) = frame.window_handle() else { return };
    let window = match handle.as_raw() {
        RawWindowHandle::Xlib(h) => h.window as u32,
        RawWindowHandle::Xcb(h) => h.window.get(),
        _ => return,
    };
    let Ok((conn, screen)) = x11rb::connect(None) else { return };
    let root = conn.setup().roots[screen].root;
    let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|r| r.atom);
    let (Some(state), Some(skip_tb), Some(skip_pager), Some(sticky)) = (
        atom("_NET_WM_STATE"),
        atom("_NET_WM_STATE_SKIP_TASKBAR"),
        atom("_NET_WM_STATE_SKIP_PAGER"),
        atom("_NET_WM_STATE_STICKY"),
    ) else {
        return;
    };
    // Ya está encima: nada que pedir.
    let current = conn
        .get_property(false, window, state, x11rb::protocol::xproto::AtomEnum::ATOM, 0, 32)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|r| r.value32().map(|v| v.collect::<Vec<u32>>()))
        .unwrap_or_default();
    if current.contains(if sticky_too { &sticky } else { &skip_tb }) {
        return;
    }
    // Fuera de la barra de tareas y de Actividades, en todos los escritorios
    // (encima de las ventanas ya lo deja el tipo «dock»; ABOVE no, porque
    // taparía los videos en pantalla completa).
    let pedidos: &[(u32, u32)] = if sticky_too { &[(sticky, 0), (skip_tb, skip_pager)] } else { &[(skip_tb, skip_pager)] };
    for &(a, b) in pedidos {
        // 1 = _NET_WM_STATE_ADD; 1 al final = pedido por una app normal.
        let ev = ClientMessageEvent::new(32, window, state, [1, a, b, 1, 0]);
        let _ = conn.send_event(false, root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev);
    }
    let _ = conn.flush();
}

/// Pide el foco para la ventana (para que Esc y el teclado lleguen al
/// abrirla con el atajo). Fuente 2 = pedido del usuario: KWin y Mutter no lo
/// frenan con la prevención de robo de foco.
fn activate(frame: &eframe::Frame) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt, EventMask};
    let Ok(handle) = frame.window_handle() else { return };
    let window = match handle.as_raw() {
        RawWindowHandle::Xlib(h) => h.window as u32,
        RawWindowHandle::Xcb(h) => h.window.get(),
        _ => return,
    };
    let Ok((conn, screen)) = x11rb::connect(None) else { return };
    let root = conn.setup().roots[screen].root;
    let Some(active) = conn.intern_atom(false, b"_NET_ACTIVE_WINDOW").ok().and_then(|c| c.reply().ok()).map(|r| r.atom) else {
        return;
    };
    let ev = ClientMessageEvent::new(32, window, active, [2, 0, 0, 0, 0]);
    let _ = conn.send_event(false, root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev);
    let _ = conn.flush();
}

/// Enciende o apaga el monitor o el modo de ratón y teclado, sin abrir la
/// ventana vieja. Los dos modos no van a la vez (pelean por la tablet), y si
/// la ventana de configuración estaba vigilando un servidor se cierra, para
/// que no lo vuelva a lanzar.
fn toggle_server(kind: Proc, running: &[(i32, Proc)]) -> String {
    let on = running.iter().any(|(_, k)| *k == kind);
    // Un servidor que cambia de modo en caliente: se le pide el cambio y el
    // monitor virtual se queda donde está (ver mode.rs).
    let switchable = running
        .iter()
        .find(|(p, k)| *k != kind && *k != Proc::Gui && crate::mode::of(*p as u32).is_some())
        .map(|(p, _)| *p);
    if let (false, Some(pid)) = (on, switchable) {
        for (p, k) in running {
            if *k == Proc::Gui {
                unsafe { libc::kill(*p, libc::SIGINT) };
            }
        }
        let sig = if kind == Proc::Input { libc::SIGUSR1 } else { libc::SIGUSR2 };
        crate::gui::set_wanted_server(Some(kind));
        unsafe { libc::kill(pid, sig) };
        return if kind == Proc::Input {
            "Control: la tablet recibe el ratón y el teclado.".into()
        } else {
            "Monitor: la tablet vuelve a ser una pantalla.".into()
        };
    }
    let to_stop: Vec<i32> = running
        .iter()
        .filter(|(_, k)| *k == Proc::Gui || on && *k == kind || !on && *k != kind)
        .map(|(p, _)| *p)
        .collect();
    // Lo que queda encendido lo lanza (y relanza si se cae) el vigilante.
    // Se guarda antes de cerrar los viejos: así no relanza lo que se apagó.
    crate::gui::set_wanted_server(if on { None } else { Some(kind) });
    std::thread::spawn(move || {
        for &pid in &to_stop {
            // SIGINT: el servidor cierra en orden y devuelve el puntero.
            unsafe { libc::kill(pid, libc::SIGINT) };
        }
        // Los servidores que lanzó este proceso quedan zombis al salir (nadie
        // los espera) y su /proc sigue ahí: recogerlos y contar los zombis
        // como muertos, o se esperaba el tope entero (6 s) en cada cambio.
        let alive = |pid: &i32| {
            unsafe { libc::waitpid(*pid, std::ptr::null_mut(), libc::WNOHANG) };
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|s| s.rsplit_once(')').map(|(_, rest)| rest.trim_start().starts_with('Z')))
                .is_some_and(|zombie| !zombie)
        };
        let deadline = Instant::now() + Duration::from_secs(6);
        while to_stop.iter().any(alive) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        for pid in to_stop.iter().filter(|p| alive(p)) {
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        KEEPER_KICK.store(true, Ordering::Relaxed);
    });
    match (kind, on) {
        (Proc::Monitor, false) => "Monitor encendido: abre Encaje en la tablet (por cable entra sola).".into(),
        (Proc::Monitor, true) => "Monitor apagado.".into(),
        (_, false) => "Control encendido: la tablet recibe el ratón y el teclado (va por cable).".into(),
        (_, true) => "Control apagado.".into(),
    }
}

// ---- Vigilante del servidor ----

/// Pide al vigilante que mire ya (sin esperar su vuelta).
static KEEPER_KICK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Lo que hacía la ventana vieja de Encaje y el borde no: mantener encendido
/// el modo que el usuario dejó elegido. Al abrir la sesión lo arranca (sin
/// monitor virtual hasta que entre una tablet, ver server::lobby) y, si el
/// servidor se cae —GNOME cerró el monitor, se desenchufó algo—, lo vuelve a
/// lanzar, más despacio si falla al arrancar. Si se detuvo por falta de
/// memoria (memguard) no insiste. Si la ventana vieja está abierta, la deja
/// vigilar a ella.
fn keeper_thread() {
    std::thread::spawn(|| {
        let mut child: Option<(std::process::Child, Instant, Proc)> = None;
        let mut failures = 0u32;
        let mut next_at = Instant::now();
        loop {
            for _ in 0..10 {
                if KEEPER_KICK.swap(false, Ordering::Relaxed) {
                    next_at = Instant::now();
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let wanted = crate::gui::wanted_server();
            if let Some((c, started, _)) = child.as_mut() {
                match c.try_wait() {
                    Ok(None) => continue,
                    Ok(Some(status)) => {
                        let quick = started.elapsed() < Duration::from_secs(5);
                        child = None;
                        if status.code() == Some(crate::memguard::EXIT_CODE) {
                            eprintln!("borde: el servidor se detuvo por falta de memoria; no se relanza");
                            crate::gui::set_wanted_server(None);
                            continue;
                        }
                        if wanted.is_some() {
                            failures = if quick { failures + 1 } else { 0 };
                            let delay = Duration::from_millis(800 * (1 << failures.min(4)) as u64);
                            eprintln!("borde: el servidor terminó ({status}); se relanza en {delay:?}");
                            next_at = Instant::now() + delay;
                        }
                    }
                    Err(_) => child = None,
                }
            }
            let Some(kind) = wanted else { continue };
            if Instant::now() < next_at {
                continue;
            }
            // Ya hay uno (de antes de abrir el borde, o la ventana vieja).
            let procs = crate::gui::encaje_processes();
            if procs.iter().any(|(_, k)| matches!(k, Proc::Gui | Proc::Monitor | Proc::Input)) {
                continue;
            }
            use std::os::unix::process::CommandExt;
            let name = if kind == Proc::Input { "control" } else { "monitor" };
            let mut c = child_command();
            c.args(crate::gui::config_args()).arg("--events");
            if kind == Proc::Input {
                c.args(["--modo", "control"]);
            }
            let log = runtime_file(&format!("encaje-{name}.log"));
            let err = std::fs::File::create(log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
            match c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(err).process_group(0).spawn() {
                Ok(ch) => child = Some((ch, Instant::now(), kind)),
                Err(e) => {
                    eprintln!("borde: no se pudo lanzar el servidor: {e}");
                    next_at = Instant::now() + Duration::from_secs(5);
                }
            }
        }
    });
}

/// `encaje --notch [--en X,Y]`: abre el notch (o lo cierra si ya estaba).
/// X,Y es el centro de arriba de la pastilla, en píxeles de la pantalla.
/// winit carga libxkbcommon-x11 con dlopen y, si falta, entra en pánico.
/// Casi todos los escritorios la traen (la piden Qt, Chrome y Electron), pero
/// una instalación mínima puede no tenerla. No se puede incluir en el AppImage:
/// usa partes internas de libxkbcommon y tiene que ser de la misma versión que
/// la del sistema (la de Ubuntu 22.04 revienta en Fedora 45).
fn ensure_xkb_x11() -> Result<()> {
    let name = c"libxkbcommon-x11.so.0";
    // SAFETY: dlopen con una cadena C válida; la biblioteca queda cargada a propósito.
    if unsafe { !libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL).is_null() } {
        return Ok(());
    }
    let how = match crate::webcam::distro_family() {
        Some("debian") => "sudo apt install libxkbcommon-x11-0",
        Some("fedora") => "sudo dnf install libxkbcommon-x11",
        Some("arch") => "sudo pacman -S libxkbcommon-x11",
        Some("suse") => "sudo zypper install libxkbcommon-x11-0",
        _ => "instala el paquete libxkbcommon-x11 de tu distro",
    };
    let msg = format!("Al borde de Encaje le falta libxkbcommon-x11. Instálala con: {how}");
    let _ = Command::new("notify-send").args(["-a", "Encaje", "-i", "dialog-warning", "Encaje", &msg]).spawn();
    anyhow::bail!("{msg}")
}

/// Pedido de desplegar el borde (entrada del menú): lo pone la señal SIGUSR1
/// o `--abrir` al arrancar, y lo atiende `update`.
static FROM_KEYS: AtomicBool = AtomicBool::new(false);
static OPEN_REQUEST: AtomicBool = AtomicBool::new(false);
/// Se pulsó el atajo de teclado: abrir, o cerrar si ya está abierto.
static TOGGLE_REQUEST: AtomicBool = AtomicBool::new(false);

/// Tiene el atajo de teclado mientras viva el borde. Sólo si el usuario ya
/// lo eligió (en los primeros pasos): así el diálogo del escritorio nunca
/// sale por sorpresa al iniciar sesión.
fn shortcut_thread() {
    if prefs().get("atajo_pedido").is_none() {
        return;
    }
    std::thread::spawn(|| {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        for attempt in 0..5u32 {
            let r = rt.block_on(async {
                let (s, trigger) = crate::shortcut::Shortcuts::bind().await?;
                crate::shortcut::remember(trigger.as_deref());
                eprintln!("borde: atajo {}", trigger.as_deref().unwrap_or("?"));
                s.listen(|| {
                    TOGGLE_REQUEST.store(true, Ordering::SeqCst);
                    if let Some(ctx) = CTX.get() {
                        ctx.request_repaint();
                    }
                })
                .await
            });
            if let Err(e) = r {
                eprintln!("borde: sin atajo de teclado: {e:#}");
            }
            // El portal se reinició o no estaba listo al iniciar sesión.
            std::thread::sleep(Duration::from_secs(3 << attempt));
        }
    });
}
static CTX: std::sync::OnceLock<egui::Context> = std::sync::OnceLock::new();

static OPEN_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

extern "C" fn on_open_signal(_: libc::c_int) {
    OPEN_REQUEST.store(true, Ordering::SeqCst);
    let fd = OPEN_PIPE.load(Ordering::SeqCst);
    if fd >= 0 {
        // SAFETY: write es async-signal-safe; un byte para despertar al hilo.
        unsafe { libc::write(fd, [1u8].as_ptr().cast(), 1) };
    }
}

/// SIGUSR1 = «despliégate». El manejador solo marca y escribe en una tubería
/// (llegue a cualquier hilo); un hilo la lee y despierta la ventana.
fn listen_open_signal() {
    let mut fds = [0; 2];
    // SAFETY: pipe2 sobre un arreglo de dos enteros; sigaction con un manejador async-signal-safe.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return;
        }
        OPEN_PIPE.store(fds[1], Ordering::SeqCst);
        let mut sa = std::mem::zeroed::<libc::sigaction>();
        sa.sa_sigaction = on_open_signal as *const () as usize;
        sa.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(libc::SIGUSR1, &sa, std::ptr::null_mut());
    }
    let rd = fds[0];
    std::thread::spawn(move || {
        let mut b = [0u8; 16];
        // SAFETY: lectura bloqueante de nuestra propia tubería.
        while unsafe { libc::read(rd, b.as_mut_ptr().cast(), b.len()) } > 0 {
            if let Some(ctx) = CTX.get() {
                ctx.request_repaint();
            }
        }
    });
}

pub fn run(open: bool) -> Result<()> {
    // La primera vez, en vez del borde, la ventana de primeros pasos (que
    // al terminar vuelve a lanzar `--borde --abrir`). También si ya hay un
    // borde de antes corriendo.
    if open && !crate::setup::done() {
        return crate::setup::run();
    }
    // Uno solo por sesión: si ya hay uno, se le pide que se despliegue.
    if let Some(pid) = alive("encaje-borde.pid", "--borde").or_else(|| alive("encaje-borde.pid", "--notch")) {
        if open {
            // SAFETY: kill a un PID que acabamos de comprobar que es un borde.
            unsafe { libc::kill(pid, libc::SIGUSR1) };
        }
        return Ok(());
    }
    if !claim("encaje-borde.lock") {
        if let Some(pid) = wait_alive("encaje-borde.pid", "--borde").filter(|_| open) {
            // SAFETY: kill a un PID que acabamos de comprobar que es un borde.
            unsafe { libc::kill(pid, libc::SIGUSR1) };
        }
        return Ok(());
    }
    ensure_xkb_x11()?;
    listen_open_signal();
    shortcut_thread();
    if open {
        OPEN_REQUEST.store(true, Ordering::SeqCst);
        // La primera vez que se abre desde el menú, queda para cada sesión
        // (se puede quitar en ajustes; esa elección se respeta).
        if prefs().get("autostart_elegido").is_none() {
            if set_autostart(true).is_ok() {
                set_pref("autostart_elegido", serde_json::json!(true));
            }
        }
    }
    run_window(false, None)
}

/// `encaje --cuadro`: la ventana grande. Una sola: si ya está, se trae al frente.
pub fn run_cuadro(cerca: Option<(i32, i32)>) -> Result<()> {
    if let Some(pid) = alive("encaje-cuadro.pid", "--cuadro") {
        // SAFETY: kill a un PID que acabamos de comprobar que es el cuadro.
        unsafe { libc::kill(pid, libc::SIGUSR1) };
        return Ok(());
    }
    if !claim("encaje-cuadro.lock") {
        if let Some(pid) = wait_alive("encaje-cuadro.pid", "--cuadro") {
            // SAFETY: es el cuadro (comprobado por su línea de órdenes).
            unsafe { libc::kill(pid, libc::SIGUSR1) };
        }
        return Ok(());
    }
    listen_open_signal();
    run_window(true, cerca)
}

/// Cuándo se cerró el cuadro de la bandeja por un clic fuera: si ese clic
/// fue en el ícono, la bandeja no lo debe volver a abrir.
fn cuadro_closed_file() -> PathBuf {
    runtime_file("encaje-cuadro.cerrado")
}

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()
}

/// Clic en el ícono de la bandeja: abrir el cuadro junto a él, o cerrarlo.
fn tray_click(x: i32, y: i32) {
    let closed_ms = std::fs::read_to_string(cuadro_closed_file()).ok().and_then(|t| t.trim().parse::<u128>().ok());
    if closed_ms.is_some_and(|t| now_ms().saturating_sub(t) < 600) {
        return;
    }
    match alive("encaje-cuadro.pid", "--cuadro") {
        // SAFETY: es el cuadro (comprobado por su línea de órdenes).
        Some(pid) => unsafe {
            libc::kill(pid, libc::SIGTERM);
        },
        None => {
            if let Some(mut c) = launch(&["--cuadro", "--cerca", &format!("{x},{y}")], None) {
                std::thread::spawn(move || c.wait());
            }
        }
    }
}

/// Abre el cuadro grande (o lo trae al frente si ya está).
fn open_cuadro() {
    match alive("encaje-cuadro.pid", "--cuadro") {
        // SAFETY: es el cuadro (comprobado por su línea de órdenes).
        Some(pid) => unsafe {
            libc::kill(pid, libc::SIGUSR1);
        },
        None => {
            if let Some(mut c) = launch(&["--cuadro"], None) {
                std::thread::spawn(move || c.wait());
            }
        }
    }
}

/// El atajo con el estilo Cuadro: abrir o cerrar.
fn toggle_cuadro() {
    match alive("encaje-cuadro.pid", "--cuadro") {
        // SAFETY: es el cuadro (comprobado por su línea de órdenes).
        Some(pid) => unsafe {
            libc::kill(pid, libc::SIGTERM);
        },
        None => open_cuadro(),
    }
}

/// La ventana: el borde (`cuadro = false`) o el cuadro grande.
fn run_window(cuadro: bool, cerca: Option<(i32, i32)>) -> Result<()> {
    let pidfile = runtime_file(if cuadro { "encaje-cuadro.pid" } else { "encaje-borde.pid" });
    std::fs::write(&pidfile, std::process::id().to_string())?;

    let pantallas = pantallas().unwrap_or_default();
    let lugar = Lugar::from_prefs(&prefs());
    let estilo_inicial = Estilo::from_prefs(&prefs());
    // X11 (XWayland): «siempre encima» y posición exacta, también en GNOME.
    WAYLAND.get_or_init(|| std::env::var_os("WAYLAND_DISPLAY"));
    // SAFETY: todavía no hay otros hilos.
    unsafe { std::env::remove_var("WAYLAND_DISPLAY") };

    let size = if cuadro { egui::vec2(CUADRO_W, 560.0) } else { egui::vec2(EDGE_W, EDGE_H) };
    // Desde la bandeja: junto al ícono. Si no, al centro del monitor del borde.
    let (cuadro_at, bottom) = match cerca {
        Some((x, y)) => estilo::popup_place(&pantallas, &lugar, Some(egui::pos2(x as f32, y as f32)), size),
        None => {
            let center = Pantalla::pick(&pantallas, &lugar).map_or(egui::pos2(960.0, 540.0), |p| egui::pos2(p.rect.center().x, (p.top + p.usable_bottom()) / 2.0));
            (egui::pos2(center.x - size.x / 2.0, center.y - size.y / 2.0), None)
        }
    };
    let bottom_anchor = bottom.map(|b| (cuadro_at.x, b));
    let options = if cuadro {
        // Una ventana normal (se puede tapar), pero fuera de la barra de
        // tareas como el borde: eso lo pide `above` ya mostrada, porque
        // `with_taskbar` de egui solo sirve en Windows. Sin marco: el marco
        // es el dibujo.
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("Encaje")
                .with_app_id("encaje-cuadro")
                .with_decorations(false)
                .with_transparent(true)
                .with_resizable(false)
                .with_inner_size(size)
                .with_position(cuadro_at),
            ..Default::default()
        }
    } else {
        eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Encaje")
            .with_app_id("encaje-notch")
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_taskbar(false)
            // Tipo «dock» y SIN «siempre encima»: Mutter lo deja sobre las
            // ventanas normales, pero lo baja solo cuando algo está en
            // pantalla completa en ese monitor (videos, juegos), también con
            // apps de Wayland. Con ABOVE se quedaba estorbando encima.
            .with_window_type(egui::X11WindowType::Dock)
            .with_inner_size(size)
            .with_position(match Pantalla::pick(&pantallas, &lugar) {
                Some(p) => estilo::place(p, &lugar, size, estilo_inicial.gap()),
                None => egui::pos2(960.0 - size.x / 2.0, 32.0),
            }),
        ..Default::default()
        }
    };
    let result = eframe::run_native(
        "encaje-notch",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = egui::Color32::TRANSPARENT;
            visuals.extreme_bg_color = CARD;
            visuals.selection.bg_fill = ACCENT;
            visuals.selection.stroke.color = ACCENT;
            visuals.widgets.inactive.corner_radius = 12.into();
            ctx.set_visuals(visuals);

            let devs = Arc::new(Mutex::new(None));
            let servers = Arc::new(Mutex::new(crate::gui::encaje_processes()));
            // El ícono de la bandeja es del borde (el cuadro no pone otro).
            let tray_state = Arc::new(Mutex::new(crate::tray::Estado::default()));
            if !cuadro && prefs()["bandeja"].as_bool().unwrap_or(true) {
                crate::tray::spawn(tray_state.clone(), tray_click);
            }
            {
                let (devs, servers, ctx) = (devs.clone(), servers.clone(), ctx.clone());
                std::thread::spawn(move || loop {
                    let now = devices();
                    let conectado = !now.is_empty();
                    *devs.lock().unwrap() = Some(now);
                    for _ in 0..3 {
                        let procs = crate::gui::encaje_processes();
                        let en_uso = procs.iter().any(|(_, k)| matches!(k, Proc::Monitor | Proc::Input));
                        *tray_state.lock().unwrap() = crate::tray::Estado { conectado, en_uso };
                        *servers.lock().unwrap() = procs;
                        ctx.request_repaint();
                        std::thread::sleep(Duration::from_secs(1));
                    }
                });
            }
            // Vigilante: si la ventana deja de dibujarse (se colgó), el
            // proceso se cierra solo en vez de quedarse encima de todo.
            let heartbeat = Arc::new(AtomicU64::new(0));
            if !cuadro {
                let (hb, started) = (heartbeat.clone(), Instant::now());
                std::thread::spawn(move || loop {
                    std::thread::sleep(Duration::from_secs(1));
                    let now = started.elapsed().as_millis() as u64;
                    if now > 8000 && now.saturating_sub(hb.load(Ordering::Relaxed)) > 6000 {
                        eprintln!("borde: la ventana dejó de responder; se vuelve a abrir");
                        let _ = std::fs::remove_file(runtime_file("encaje-borde.pid"));
                        let _ = launch(&["--borde"], None);
                        std::process::exit(3);
                    }
                });
            }
            let music = Arc::new(Mutex::new(None));
            let music_tx = music_thread(music.clone(), ctx.clone());
            let notes = Arc::new(Mutex::new(std::collections::VecDeque::new()));
            // Avisos, vigilante y «sin cable» son del borde: el cuadro no los repite.
            if !cuadro {
                notes_thread(devs.clone(), notes.clone(), ctx.clone());
                keeper_thread();
                crate::wireless::keeper(|| prefs()["inalambrico"].as_bool().unwrap_or(true));
            }
            Ok(Box::new(Notch {
                devices: devs,
                servers,
                heartbeat,
                music,
                music_tx,
                apps: Arc::new(Mutex::new(None)),
                textures: HashMap::new(),
                view: View::Open,
                chosen: prefs()["aparato"].as_str().map(str::to_owned),
                pantallas,
                lugar,
                moving: false,
                drag: None,
                size,
                started: Instant::now(),
                message: None,
                tool_check: None,
                above_at: None,
                open: false,
                hover_since: None,
                held_until: None,
                pointer_out: None,
                toast: None,
                notes,
                choosing: None,
                pc_list: None,
                pc_search: String::new(),
                pc_guess: HashMap::new(),
                known: None,
                integrated: Default::default(),
                anchor_at: Instant::now(),
                qr: None,
                open_size: egui::vec2(W_OPEN, 340.0),
                morph: [0.0; 2],
                morph_v: [0.0; 2],
                start_apps: std::env::var("ENCAJE_NOTCH_VISTA").is_ok_and(|v| v == "apps"),
                estilo: Estilo::from_prefs(&prefs()),
                actividad: (Instant::now() - Duration::from_secs(5), Actividad::default()),
                cuadro,
                cuadro_armed: true,
                popup: cerca.is_some(),
                had_focus: false,
                focus_at: None,
                asked_focus: 0,
                bottom_anchor,
            }))
        }),
    );
    let _ = std::fs::remove_file(pidfile);
    result.map_err(|e| anyhow::anyhow!("no se pudo abrir el notch: {e}"))
}
