//! `encaje --notch`: el notch abierto, una ventana normal de Encaje.
//!
//! En GNOME la pastilla negra de arriba la dibuja una extensión mínima que no
//! agarra el ratón ni el teclado; al hacerle clic lanza esta ventana. Así lo
//! que cambia seguido vive aquí: se reinicia como cualquier programa, sin
//! cerrar sesión, y si falla se cierra sola sin llevarse el escritorio.
//!
//! Va por X11 (XWayland en GNOME) porque ahí una ventana sí puede pedir
//! «siempre encima» y una posición exacta. Se cierra al perder el foco, con
//! Esc o al volver a pulsar la pastilla (una segunda llamada cierra la
//! primera).

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::gui::Proc;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;

const W_OPEN: f32 = 480.0;
const W_APPS: f32 = 560.0;
const H_APPS: f32 = 470.0;
/// Margen de arriba: la ventana sale justo debajo de la barra de GNOME.
const TOP: f32 = 16.0;
const RADIUS: u8 = 24;
/// Si nadie lo usa en este tiempo, se cierra solo.
const IDLE_CLOSE: Duration = Duration::from_secs(90);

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

fn program() -> PathBuf {
    std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok()).unwrap_or_else(|| "encaje".into())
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
            wifi: v["via"].as_str() == Some("wifi"),
        })
        .collect()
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
    icon: Option<PathBuf>,
}

enum View {
    Open,
    Apps { serial: String, name: String, search: String },
}

struct Notch {
    devices: Arc<Mutex<Option<Vec<Device>>>>,
    /// Servidores de Encaje abiertos (monitor / ratón y teclado) y la interfaz.
    servers: Arc<Mutex<Vec<(i32, Proc)>>>,
    /// Milisegundos desde `started` del último cuadro (para el vigilante).
    heartbeat: Arc<AtomicU64>,
    last_input: Instant,
    music: Arc<Mutex<Option<Song>>>,
    music_tx: std::sync::mpsc::Sender<MusicCmd>,
    apps: Arc<Mutex<Option<(String, Vec<AppEntry>)>>>,
    textures: HashMap<String, Option<egui::TextureHandle>>,
    view: View,
    /// Centro de la pastilla (x) y su borde de arriba (y), en píxeles de X11.
    anchor: (f32, f32),
    size: egui::Vec2,
    focused_once: bool,
    started: Instant,
    message: Option<String>,
    tool_check: Option<(Tool, Instant)>,
    above: bool,
    focus_asked: u8,
    /// ENCAJE_NOTCH_VISTA=apps: abrir directo en las apps (para probar).
    start_apps: bool,
}

impl Notch {
    fn close(ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Cambia el tamaño sin moverse del centro de la pastilla.
    fn fit(&mut self, ctx: &egui::Context, size: egui::Vec2) {
        let size = egui::vec2(size.x.round(), size.y.round());
        if (size - self.size).length() < 1.0 {
            return;
        }
        self.size = size;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(self.anchor.0 - size.x / 2.0, self.anchor.1)));
    }

    fn main_device(&self) -> Option<Device> {
        let d = self.devices.lock().unwrap();
        let d = d.as_ref()?;
        d.iter().find(|d| !d.tablet).or(d.first()).cloned()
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

    fn card(ui: &mut egui::Ui, d: &Device, width: f32) {
        egui::Frame::new().fill(CARD).corner_radius(18).inner_margin(14).show(ui, |ui| ui.vertical(|ui| {
            ui.set_width(width - 28.0);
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
                if Self::round(ui, "⚙", false).on_hover_text("Configuración de Encaje").clicked() {
                    launch(&["--gui"], None);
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
                    ui.label(egui::RichText::new("Conéctalo por cable con la depuración USB activada.").size(12.0).color(SUB));
                });
            }
            Some(list) => {
                let n = list.len().min(3);
                let w = (inner - 12.0 * (n as f32 - 1.0)) / n as f32;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    for d in list.iter().take(3) {
                        Self::card(ui, d, w);
                    }
                });
            }
        }

        let phone = self.main_device();
        let camera = alive("encaje-camara.pid", "--camara");
        let mic = alive("encaje-microfono.pid", "--microfono");
        let speaker = alive("encaje-parlante.pid", "--parlante");
        let servers = self.servers.lock().unwrap().clone();
        let monitor_on = servers.iter().any(|(_, k)| *k == Proc::Monitor);
        let input_on = servers.iter().any(|(_, k)| *k == Proc::Input);
        // Fila 1: lo del aparato (apps, cámara, micrófono, parlante).
        if let Some(p) = &phone {
            let w = (inner - 10.0 * 3.0) / 4.0;
            ui.horizontal(|ui| {
                if Self::action(ui, "☰", "Apps", false, w).on_hover_text(format!("Abrir una app de {} en una ventana", p.name)).clicked() {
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
                    let icon = icons.as_ref().map(|d| d.join(format!("{}.png", a.package))).filter(|p| p.exists());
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
            .or_insert_with(|| {
                let img = image::open(a.icon.as_ref()?).ok()?.resize(96, 96, image::imageops::FilterType::Triangle).to_rgba8();
                let size = [img.width() as usize, img.height() as usize];
                let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
                Some(ctx.load_texture(&a.package, color, egui::TextureOptions::LINEAR))
            })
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
                    for row in shown.chunks(5) {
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
        let child = child_command()
            .arg(tool.arg())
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
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.heartbeat.store(self.started.elapsed().as_millis() as u64, Ordering::Relaxed);
        if !self.above && self.started.elapsed() > Duration::from_millis(150) {
            self.above = true;
            above(frame);
        }
        if ctx.input(|i| !i.events.is_empty() || i.pointer.is_moving()) {
            self.last_input = Instant::now();
        }
        // Nadie lo usa: se cierra solo (no se queda flotando encima de todo).
        if std::env::var_os("ENCAJE_NOTCH_FIJO").is_none() && self.last_input.elapsed() > IDLE_CLOSE {
            Self::close(&ctx);
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        // Cerrar: Esc (en apps, primero vuelve), clic afuera (pierde el foco).
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            match self.view {
                View::Apps { .. } => self.view = View::Open,
                View::Open => Self::close(&ctx),
            }
        }
        // Se cierra al perder el foco, pero solo si alguna vez lo tuvo: si
        // GNOME no se lo da (evita que las ventanas roben el foco), antes se
        // cerraba sola a los 3 s sin que alcanzaras a tocar nada.
        match ctx.input(|i| i.viewport().focused) {
            Some(true) => self.focused_once = true,
            Some(false) if self.focused_once && std::env::var_os("ENCAJE_NOTCH_FIJO").is_none() => Self::close(&ctx),
            _ => {}
        }
        if !self.focused_once && self.focus_asked < 3 && self.started.elapsed() > Duration::from_millis(200 + 300 * self.focus_asked as u64) {
            self.focus_asked += 1;
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            activate(frame);
        }
        self.check_tool(&ctx);
        if self.start_apps && let Some(p) = self.main_device() {
            self.start_apps = false;
            self.view = View::Apps { serial: p.serial.clone(), name: p.name.clone(), search: String::new() };
            self.load_apps(&ctx, p.serial);
        }

        let full = ui.max_rect();
        ui.painter().rect_filled(full, RADIUS, BLACK);
        let width = if matches!(self.view, View::Apps { .. }) { W_APPS } else { W_OPEN };
        let content = egui::Rect::from_min_max(full.min + egui::vec2(20.0, TOP), egui::pos2(full.min.x + width - 20.0, full.max.y - 18.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(content).layout(egui::Layout::top_down(egui::Align::Min)));
        match self.view {
            View::Open => self.show_open(&mut child),
            View::Apps { .. } => self.show_apps(&mut child),
        }
        let used = child.min_rect();
        let size = match self.view {
            View::Apps { .. } => egui::vec2(W_APPS, H_APPS),
            View::Open => egui::vec2(W_OPEN, (used.bottom() - full.top() + 20.0).max(120.0)),
        };
        self.fit(&ctx, size);
    }
}

/// Pide al gestor de ventanas «siempre encima» y fuera de la barra de
/// tareas. Tiene que ir con la ventana ya mostrada: lo que winit pone antes,
/// Mutter lo ignora.
fn above(frame: &eframe::Frame) {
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
    let (Some(state), Some(above), Some(skip_tb), Some(skip_pager)) =
        (atom("_NET_WM_STATE"), atom("_NET_WM_STATE_ABOVE"), atom("_NET_WM_STATE_SKIP_TASKBAR"), atom("_NET_WM_STATE_SKIP_PAGER"))
    else {
        return;
    };
    for (a, b) in [(above, 0), (skip_tb, skip_pager)] {
        // 1 = _NET_WM_STATE_ADD; 1 al final = pedido por una app normal.
        let ev = ClientMessageEvent::new(32, window, state, [1, a, b, 1, 0]);
        let _ = conn.send_event(false, root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev);
    }
    let _ = conn.flush();
}

/// Pide el foco como lo hace un panel (_NET_ACTIVE_WINDOW con fuente 2):
/// Mutter se lo da aunque la ventana la haya lanzado la barra.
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
    let Some(active) = conn.intern_atom(false, b"_NET_ACTIVE_WINDOW").ok().and_then(|c| c.reply().ok()).map(|r| r.atom) else { return };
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
    let to_stop: Vec<i32> = running
        .iter()
        .filter(|(_, k)| *k == Proc::Gui || on && *k == kind || !on && *k != kind)
        .map(|(p, _)| *p)
        .collect();
    let name = if kind == Proc::Monitor { "monitor" } else { "control" };
    std::thread::spawn(move || {
        for &pid in &to_stop {
            // SIGINT: el servidor cierra en orden y devuelve el puntero.
            unsafe { libc::kill(pid, libc::SIGINT) };
        }
        let alive = |pid: &i32| std::path::Path::new(&format!("/proc/{pid}")).exists();
        let deadline = Instant::now() + Duration::from_secs(6);
        while to_stop.iter().any(alive) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        for pid in to_stop.iter().filter(|p| alive(p)) {
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        if !on {
            use std::os::unix::process::CommandExt;
            let mut c = child_command();
            c.args(crate::gui::config_args()).arg("--events");
            if kind == Proc::Input {
                c.arg("--input-only");
            }
            let log = runtime_file(&format!("encaje-{name}.log"));
            let err = std::fs::File::create(log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
            let _ = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(err).process_group(0).spawn();
        }
    });
    match (kind, on) {
        (Proc::Monitor, false) => "Monitor encendido: abre Encaje en la tablet (por cable entra sola).".into(),
        (Proc::Monitor, true) => "Monitor apagado.".into(),
        (_, false) => "Control encendido: la tablet recibe el ratón y el teclado (va por cable).".into(),
        (_, true) => "Control apagado.".into(),
    }
}

/// `encaje --notch [--en X,Y]`: abre el notch (o lo cierra si ya estaba).
/// X,Y es el centro de arriba de la pastilla, en píxeles de la pantalla.
pub fn run(at: Option<&str>) -> Result<()> {
    if let Some(pid) = alive("encaje-notch.pid", "--notch") {
        unsafe { libc::kill(pid, libc::SIGTERM) };
        return Ok(());
    }
    let pidfile = runtime_file("encaje-notch.pid");
    std::fs::write(&pidfile, std::process::id().to_string())?;

    let anchor = at
        .and_then(|s| s.split_once(','))
        .and_then(|(x, y)| Some((x.trim().parse::<f32>().ok()?, y.trim().parse::<f32>().ok()?)))
        .unwrap_or((960.0, 38.0));
    // X11 (XWayland): «siempre encima» y posición exacta, también en GNOME.
    WAYLAND.get_or_init(|| std::env::var_os("WAYLAND_DISPLAY"));
    // SAFETY: todavía no hay otros hilos.
    unsafe { std::env::remove_var("WAYLAND_DISPLAY") };

    let size = egui::vec2(W_OPEN, 200.0);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Encaje")
            .with_app_id("encaje-notch")
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_taskbar(false)
            .with_window_level(egui::WindowLevel::AlwaysOnTop)
            .with_inner_size(size)
            .with_position(egui::pos2(anchor.0 - size.x / 2.0, anchor.1)),
        ..Default::default()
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
            {
                let (devs, servers, ctx) = (devs.clone(), servers.clone(), ctx.clone());
                std::thread::spawn(move || loop {
                    let now = devices();
                    *devs.lock().unwrap() = Some(now);
                    for _ in 0..3 {
                        *servers.lock().unwrap() = crate::gui::encaje_processes();
                        ctx.request_repaint();
                        std::thread::sleep(Duration::from_secs(1));
                    }
                });
            }
            // Vigilante: si la ventana deja de dibujarse (se colgó), el
            // proceso se cierra solo en vez de quedarse encima de todo.
            let heartbeat = Arc::new(AtomicU64::new(0));
            {
                let (hb, started) = (heartbeat.clone(), Instant::now());
                std::thread::spawn(move || loop {
                    std::thread::sleep(Duration::from_secs(1));
                    let now = started.elapsed().as_millis() as u64;
                    if now > 8000 && now.saturating_sub(hb.load(Ordering::Relaxed)) > 6000 {
                        eprintln!("notch: la ventana dejó de responder; se cierra");
                        let _ = std::fs::remove_file(runtime_file("encaje-notch.pid"));
                        std::process::exit(3);
                    }
                });
            }
            let music = Arc::new(Mutex::new(None));
            let music_tx = music_thread(music.clone(), ctx.clone());
            Ok(Box::new(Notch {
                devices: devs,
                servers,
                heartbeat,
                last_input: Instant::now(),
                music,
                music_tx,
                apps: Arc::new(Mutex::new(None)),
                textures: HashMap::new(),
                view: View::Open,
                anchor,
                size,
                focused_once: false,
                started: Instant::now(),
                message: None,
                tool_check: None,
                above: false,
                focus_asked: 0,
                start_apps: std::env::var("ENCAJE_NOTCH_VISTA").is_ok_and(|v| v == "apps"),
            }))
        }),
    );
    let _ = std::fs::remove_file(pidfile);
    result.map_err(|e| anyhow::anyhow!("no se pudo abrir el notch: {e}"))
}
