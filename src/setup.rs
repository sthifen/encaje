//! Primeros pasos: una ventana en el centro de la pantalla, la primera vez
//! que se abre Encaje. No es un asistente de muchas páginas: son tres filas
//! que se marcan solas en cuanto se cumplen.
//!
//! 1. El atajo de teclado que abre Encaje (diálogo del escritorio, por el
//!    portal; ver `shortcut.rs`).
//! 2. La tablet conectada por adb (los pasos de `guide.rs`, que avanzan solos
//!    con `adb devices`).
//! 3. La app Encaje en la tablet: si el PC trae la APK, se instala sola.
//!
//! Con la tablet ya preparada es un solo clic: elegir el atajo y «Empezar».

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;

use crate::guide::{self, Adb, Next};

const W: f32 = 560.0;
const H: f32 = 520.0;

const BG: egui::Color32 = egui::Color32::from_rgb(0x0b, 0x0b, 0x0b);
const CARD: egui::Color32 = egui::Color32::from_rgb(0x17, 0x17, 0x17);
const BUTTON: egui::Color32 = egui::Color32::from_rgb(0x26, 0x26, 0x26);
const HOVER: egui::Color32 = egui::Color32::from_rgb(0x33, 0x33, 0x33);
const ACCENT: egui::Color32 = egui::Color32::from_rgb(0x2d, 0xd4, 0xbf);
const ACCENT_HOVER: egui::Color32 = egui::Color32::from_rgb(0x5e, 0xea, 0xd4);
const ON_ACCENT: egui::Color32 = egui::Color32::from_rgb(0x04, 0x20, 0x1d);
const SUB: egui::Color32 = egui::Color32::from_rgb(0x9b, 0x9a, 0x97);
const TEXT: egui::Color32 = egui::Color32::from_rgb(0xe3, 0xe2, 0xe0);
const WARN: egui::Color32 = egui::Color32::from_rgb(0xe0, 0xa4, 0x3a);

/// Paquete de la app en la tablet.
const APP: &str = "dev.encaje";

#[derive(Clone, PartialEq)]
enum Keys {
    /// Todavía no se pidió.
    Idle,
    /// El diálogo del escritorio está abierto.
    Asking,
    Done(Option<String>),
    /// El escritorio no tiene el portal (X11, escritorios viejos).
    Unsupported(String),
}

#[derive(Clone, PartialEq)]
enum AppState {
    Unknown,
    Installed,
    Installing,
    /// No está y no hay APK que instalar.
    Missing,
    Failed(String),
}

#[derive(Clone)]
struct Tablet {
    serial: String,
    name: String,
    wifi: bool,
}

#[derive(Clone)]
struct Watch {
    adb: Adb,
    tablet: Option<Tablet>,
    app: AppState,
}

/// La APK que viene con Encaje: en el AppImage va en usr/share/encaje, en el
/// .tar.gz junto al binario, y al compilar sale de android/.
pub fn bundled_apk() -> Option<PathBuf> {
    let exe = crate::self_exe().ok()?;
    let dir = exe.parent()?;
    [
        dir.join("../share/encaje/encaje.apk"),
        dir.join("encaje.apk"),
        PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/android/encaje.apk")),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

fn adb(serial: &str, args: &[&str]) -> Option<String> {
    let out = Command::new("adb").arg("-s").arg(serial).args(args).stdin(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn app_installed(serial: &str) -> Option<bool> {
    adb(serial, &["shell", "pm", "path", APP]).map(|o| o.contains("package:"))
}

/// Mira adb cada segundo e instala la app si falta (una vez por aparato).
fn watch_thread(out: Arc<Mutex<Watch>>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let mut tried: Vec<String> = Vec::new();
        loop {
            let adb_state = guide::adb_state();
            let tablet = if adb_state == Adb::Ready {
                crate::app_window::status().unwrap_or_default().into_iter().next().map(|v| Tablet {
                    serial: v["serial"].as_str().unwrap_or_default().to_owned(),
                    name: v["name"].as_str().unwrap_or("Tablet").to_owned(),
                    wifi: v["via"].as_str() == Some("wifi"),
                })
            } else {
                None
            };
            let mut app = AppState::Unknown;
            if let Some(t) = &tablet {
                app = match app_installed(&t.serial) {
                    Some(true) => AppState::Installed,
                    Some(false) => match bundled_apk() {
                        Some(apk) if !tried.contains(&t.serial) => {
                            tried.push(t.serial.clone());
                            out.lock().unwrap().app = AppState::Installing;
                            ctx.request_repaint();
                            let r = Command::new("adb")
                                .arg("-s")
                                .arg(&t.serial)
                                .args(["install", "-r"])
                                .arg(&apk)
                                .stdin(Stdio::null())
                                .output();
                            match r {
                                Ok(o) if o.status.success() => AppState::Installed,
                                Ok(o) => AppState::Failed(
                                    String::from_utf8_lossy(&o.stdout).lines().last().unwrap_or("falló").trim().to_owned(),
                                ),
                                Err(e) => AppState::Failed(e.to_string()),
                            }
                        }
                        Some(_) => out.lock().unwrap().app.clone(),
                        None => AppState::Missing,
                    },
                    None => AppState::Unknown,
                };
            }
            *out.lock().unwrap() = Watch { adb: adb_state, tablet, app };
            ctx.request_repaint();
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

struct Setup {
    watch: Arc<Mutex<Watch>>,
    keys: Arc<Mutex<Keys>>,
    /// Paso manual de la guía (el primero no se puede detectar).
    manual: usize,
    install_cmd: String,
    copied: Option<Instant>,
    wayland: Option<std::ffi::OsString>,
    height: f32,
}

impl Setup {
    fn ask_keys(&self, ctx: &egui::Context) {
        *self.keys.lock().unwrap() = Keys::Asking;
        let (keys, ctx) = (self.keys.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(anyhow::Error::from)
                .and_then(|rt| rt.block_on(crate::shortcut::Shortcuts::bind()));
            *keys.lock().unwrap() = match r {
                Ok((_, trigger)) => {
                    crate::shortcut::remember(trigger.as_deref());
                    crate::notch::set_pref_pub("atajo_pedido", serde_json::json!(true));
                    Keys::Done(trigger)
                }
                Err(e) if e.to_string().contains("cancelado") => Keys::Idle,
                Err(e) => Keys::Unsupported(format!("{e:#}")),
            };
            ctx.request_repaint();
        });
    }

    fn finish(&self) {
        crate::notch::set_pref_pub("primeros_pasos", serde_json::json!(true));
        use std::os::unix::process::CommandExt;
        let mut c = Command::new(crate::notch::program_pub());
        if let Some(w) = &self.wayland {
            c.env("WAYLAND_DISPLAY", w);
        }
        let _ = c.args(["--borde", "--abrir"]).stdin(Stdio::null()).stdout(Stdio::null()).process_group(0).spawn();
    }
}

fn button(ui: &mut egui::Ui, text: &str, main: bool, enabled: bool) -> egui::Response {
    let font = egui::FontId::proportional(14.0);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE);
    let size = egui::vec2(galley.size().x + 32.0, 38.0);
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let hover = enabled && resp.hovered();
    let (bg, fg) = match (main, hover, enabled) {
        (_, _, false) => (BUTTON, SUB),
        (true, false, _) => (ACCENT, ON_ACCENT),
        (true, true, _) => (ACCENT_HOVER, ON_ACCENT),
        (false, false, _) => (BUTTON, egui::Color32::WHITE),
        (false, true, _) => (HOVER, egui::Color32::WHITE),
    };
    ui.painter().rect_filled(rect, 19, bg);
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, font, fg);
    if hover {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Una fila: marca (hecho / pendiente / aviso), título, texto y lo que haga
/// falta a la derecha o debajo.
fn row(ui: &mut egui::Ui, n: usize, done: Option<bool>, title: &str, body: &str, extra: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(CARD).corner_radius(18).inner_margin(16).show(ui, |ui| {
        ui.set_width(W - 48.0 - 32.0);
        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
            let p = ui.painter();
            match done {
                Some(true) => {
                    p.circle_filled(rect.center(), 14.0, ACCENT);
                    p.text(rect.center(), egui::Align2::CENTER_CENTER, "✔", egui::FontId::proportional(14.0), ON_ACCENT);
                }
                Some(false) => {
                    p.circle_filled(rect.center(), 14.0, WARN);
                    p.text(rect.center(), egui::Align2::CENTER_CENTER, "!", egui::FontId::proportional(15.0), BG);
                }
                None => {
                    p.circle_stroke(rect.center(), 13.0, egui::Stroke::new(1.5, SUB));
                    p.text(rect.center(), egui::Align2::CENTER_CENTER, n.to_string(), egui::FontId::proportional(13.0), TEXT);
                }
            }
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.label(egui::RichText::new(title).size(15.0).strong().color(egui::Color32::WHITE));
                if !body.is_empty() {
                    ui.label(egui::RichText::new(body).size(13.0).color(SUB));
                }
                extra(ui);
            });
        });
    });
}

impl eframe::App for Setup {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let watch = self.watch.lock().unwrap().clone();
        let keys = self.keys.lock().unwrap().clone();
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        let shown = egui::Frame::new().inner_margin(egui::Margin::symmetric(24, 22)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 12.0;
            ui.label(egui::RichText::new("Encaje").size(26.0).strong().color(egui::Color32::WHITE));
            ui.label(
                egui::RichText::new("Tu tablet o tu celular como otra pantalla del PC. Esto se hace una sola vez.")
                    .size(14.0)
                    .color(TEXT),
            );
            ui.add_space(4.0);

            // 1. Atajo
            let (done, body) = match &keys {
                Keys::Idle => (None, "Para abrir Encaje desde cualquier lado. Te proponemos Ctrl+Alt+E; puedes cambiarlo.".to_owned()),
                Keys::Asking => (None, "Acepta (o cambia la combinación) en la ventana que abrió tu escritorio.".to_owned()),
                Keys::Done(Some(t)) => (Some(true), format!("Abre Encaje con {t}.")),
                Keys::Done(None) => (Some(true), "Listo. Lo puedes cambiar en los ajustes de atajos del sistema.".to_owned()),
                Keys::Unsupported(_) => (
                    Some(false),
                    "Tu escritorio no deja poner atajos a las apps. Abre Encaje desde el menú o dejando el ratón arriba al centro."
                        .to_owned(),
                ),
            };
            let mut ask = false;
            row(ui, 1, done, "Atajo de teclado", &body, |ui| {
                if matches!(keys, Keys::Idle) && button(ui, "Elegir atajo", true, true).clicked() {
                    ask = true;
                }
            });
            if ask {
                self.ask_keys(&ctx);
            }

            // 2. Tablet
            let step = guide::step(self.manual, Some(watch.adb), &self.install_cmd);
            let ready = watch.adb == Adb::Ready;
            let title = match (&watch.tablet, ready) {
                (Some(t), true) => format!("{} conectada{}", t.name, if t.wifi { " por WiFi" } else { "" }),
                _ => format!("Conecta la tablet · {}", step.title.to_lowercase()),
            };
            let body = if ready { String::new() } else { format!("{}\n{}", step.body, step.hint) };
            let mut next = false;
            let mut copy = None;
            row(ui, 2, ready.then_some(true), &title, &body, |ui| {
                if let Some(cmd) = &step.cmd {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(cmd).monospace().size(13.0).color(egui::Color32::WHITE));
                        let label = if self.copied.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) { "Copiado" } else { "Copiar" };
                        if button(ui, label, false, true).clicked() {
                            copy = Some(cmd.clone());
                        }
                    });
                }
                if !ready && step.next == Next::Go && button(ui, "Ya lo hice", false, true).clicked() {
                    next = true;
                }
            });
            if next {
                self.manual += 1;
            }
            if let Some(c) = copy {
                ctx.copy_text(c);
                self.copied = Some(Instant::now());
            }

            // 3. App en la tablet
            let (done, body) = match (&watch.app, ready) {
                (_, false) => (None, "Se instala sola cuando conectes la tablet.".to_owned()),
                (AppState::Installed, _) => (Some(true), "Lista. Ábrela en la tablet y toca este PC.".to_owned()),
                (AppState::Installing, _) => (None, "Instalando…".to_owned()),
                (AppState::Unknown, _) => (None, "Revisando…".to_owned()),
                (AppState::Missing, _) => (
                    Some(false),
                    "Instálala desde github.com/sthifen/encaje/releases (archivo encaje.apk).".to_owned(),
                ),
                (AppState::Failed(e), _) => (Some(false), format!("No se pudo instalar: {e}")),
            };
            row(ui, 3, done, "App Encaje en la tablet", &body, |_| {});

            ui.add_space(6.0);
            let all = matches!(keys, Keys::Done(_) | Keys::Unsupported(_)) && ready && watch.app == AppState::Installed;
            ui.horizontal(|ui| {
                if button(ui, if all { "Empezar" } else { "Seguir después" }, all, true).clicked() {
                    self.finish();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
        // La ventana mide lo que su contenido (cambia según el paso de la guía).
        let want = shown.response.rect.height().ceil();
        if (want - self.height).abs() > 1.0 {
            self.height = want;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(W, want)));
        }
    }
}

/// Centro del monitor principal, en X11.
fn primary_center() -> Option<(f32, f32)> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::randr::ConnectionExt as _;
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let monitors = conn.randr_get_monitors(root, true).ok()?.reply().ok()?.monitors;
    let m = monitors.iter().find(|m| m.primary).or(monitors.first())?;
    Some((m.x as f32 + m.width as f32 / 2.0, m.y as f32 + m.height as f32 / 2.0))
}

/// Ya se pasó por los primeros pasos (o se saltaron).
pub fn done() -> bool {
    crate::notch::pref_pub("primeros_pasos").is_some()
}

/// `encaje --primeros-pasos`.
pub fn run() -> Result<()> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY");
    // Por X11, como el borde: así se puede centrar en la pantalla principal
    // (en Wayland la app no elige dónde sale su ventana).
    // SAFETY: todavía no hay otros hilos.
    unsafe { std::env::remove_var("WAYLAND_DISPLAY") };
    let center = primary_center().unwrap_or((960.0, 540.0));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Encaje · Primeros pasos")
            .with_app_id("encaje")
            .with_resizable(false)
            .with_inner_size(egui::vec2(W, H))
            .with_position(egui::pos2(center.0 - W / 2.0, center.1 - H / 2.0)),
        ..Default::default()
    };
    eframe::run_native(
        "encaje-primeros-pasos",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = BG;
            ctx.set_visuals(visuals);
            let watch = Arc::new(Mutex::new(Watch { adb: Adb::NoDevice, tablet: None, app: AppState::Unknown }));
            watch_thread(watch.clone(), ctx.clone());
            let keys = match crate::notch::pref_pub("atajo") {
                Some(t) => Keys::Done(t.as_str().map(str::to_owned)),
                None => Keys::Idle,
            };
            Ok(Box::new(Setup {
                watch,
                keys: Arc::new(Mutex::new(keys)),
                manual: 0,
                install_cmd: guide::install_cmd(),
                copied: None,
                wayland,
                height: H,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("no se pudo abrir los primeros pasos: {e}"))
}
