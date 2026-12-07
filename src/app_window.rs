//! Una app del celular en una ventana del PC (`encaje --app PAQUETE`).
//!
//! En el celular, `AppServer` (en el mismo jar que el servidor de entrada)
//! crea una pantalla virtual, abre ahí la app y manda esa pantalla en H.264
//! Baseline. Aquí se decodifica con OpenH264 (sin GPU: sirve en cualquier
//! PC), se dibuja con egui y el ratón y el teclado vuelven a esa pantalla
//! virtual. La pantalla del celular no se toca: puede seguir apagada.
//!
//! El protocolo está descrito en `android/server/dev/encaje/AppServer.java`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use eframe::egui;
use openh264::formats::YUVSource;

const SERVER_CLASS: &str = "dev.encaje.AppServer";

const OUT_INFO: u8 = 1;
const OUT_VIDEO: u8 = 2;
const OUT_GONE: u8 = 3;
const OUT_ROTATION: u8 = 4;
const IN_TOUCH: u8 = 1;
const IN_SCROLL: u8 = 2;
const IN_KEY: u8 = 3;
const IN_TEXT: u8 = 4;
const IN_RESIZE: u8 = 5;

// android.view.KeyEvent
const KEYCODE_BACK: i32 = 4;
const KEYCODE_C: i32 = 31;
const KEYCODE_X: i32 = 52;
const KEYCODE_A: i32 = 29;
const META_CTRL: i32 = 0x1000 | 0x2000; // META_CTRL_ON | META_CTRL_LEFT_ON

/// Tamaño de la pantalla virtual: la de un celular, en vertical.
const WIDTH: u32 = 720;
const HEIGHT: u32 = 1520;
const DPI: u32 = 300;
/// Puntos de la ventana por píxel de la pantalla virtual: la app se ve al
/// tamaño de un celular de verdad. Al cambiar la ventana, la pantalla virtual
/// cambia en la misma proporción y la app se reacomoda.
const SCALE: f32 = 0.55;
/// Alto de la barra de la ventana.
const BAR: f32 = 40.0;
/// Ancho del borde por el que se agarra la ventana para cambiarla de tamaño.
const EDGE: f32 = 6.0;

/// Una app que se puede abrir: paquete y nombre.
#[derive(Debug, Clone)]
pub struct App {
    pub package: String,
    pub label: String,
}

/// Las apps del celular con icono en el cajón.
pub fn list(serial: &str) -> Result<Vec<App>> {
    push_server(serial)?;
    let out = adb(serial, &["shell", &format!("CLASSPATH={} app_process / {SERVER_CLASS} --list", crate::input_only::REMOTE_JAR)])?;
    let mut apps: Vec<App> = out
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(p, n)| App { package: p.trim().to_owned(), label: n.trim().to_owned() })
        .collect();
    apps.sort_by_key(|a| a.label.to_lowercase());
    Ok(apps)
}

/// `encaje --apps`: imprime las apps del celular conectado, una por línea:
/// paquete, nombre y la ruta de su icono (vacía si no hay), separados por
/// tabuladores. Lo usa el notch.
pub fn print_list() -> Result<()> {
    let serial = device()?;
    let icons = icons(&serial);
    for a in list(&serial)? {
        let icon = icons.as_ref().map(|d| d.join(format!("{}.png", a.package))).filter(|p| p.exists());
        println!("{}\t{}\t{}", a.package, a.label, icon.map(|p| p.display().to_string()).unwrap_or_default());
    }
    Ok(())
}

/// Los iconos de las apps, en `~/.cache/encaje/iconos/SERIE/`. Los exporta
/// la app Encaje del celular (como shell no cargan); se renuevan una vez al
/// día. `None` si la app no está instalada o no respondió.
pub fn icons(serial: &str) -> Option<std::path::PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))?
        .join("encaje/iconos")
        .join(crate::wireless::usb_of(serial).replace(['/', ':'], "_"));
    let fresh = std::fs::metadata(cache.join(".listo"))
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(24 * 3600));
    if fresh {
        return Some(cache);
    }
    const REMOTE: &str = "/sdcard/Android/data/dev.encaje/files/icons";
    // FLAG_RECEIVER_FOREGROUND | FLAG_INCLUDE_STOPPED_PACKAGES: llega aunque la app esté cerrada.
    adb(serial, &["shell", &format!("rm -f {REMOTE}/.listo; am broadcast -n dev.encaje/.IconExport -f 0x10000020")]).ok()?;
    let ready = (0..40).any(|_| {
        std::thread::sleep(Duration::from_millis(250));
        adb(serial, &["shell", &format!("test -e {REMOTE}/.listo && echo si")]).is_ok_and(|o| o.trim() == "si")
    });
    if !ready {
        tracing::warn!("la app Encaje del celular no exportó los iconos (¿está instalada?)");
        return cache.exists().then_some(cache);
    }
    let _ = std::fs::remove_dir_all(&cache);
    std::fs::create_dir_all(&cache).ok()?;
    adb(serial, &["pull", &format!("{REMOTE}/."), &cache.to_string_lossy()]).ok()?;
    Some(cache)
}

/// `encaje --estado`: los celulares y tablets conectados por adb, en JSON,
/// con modelo, batería y si es tablet. Lo usa el notch cada pocos segundos.
pub fn print_status() -> Result<()> {
    println!("{}", serde_json::Value::Array(status()?));
    Ok(())
}

/// Lo de `--estado`, sin imprimir (lo usa también la ventana del notch).
pub fn status() -> Result<Vec<serde_json::Value>> {
    // Sin adb instalado también vale: quedan las tablets con la app abierta.
    let out = Command::new("adb").args(["devices", "-l"]).output().map(|o| o.stdout).unwrap_or_default();
    let mut list = Vec::new();
    for line in String::from_utf8_lossy(&out).lines().skip(1) {
        let mut f = line.split_whitespace();
        let (Some(serial), Some("device")) = (f.next(), f.next()) else { continue };
        let model = f.find_map(|x| x.strip_prefix("model:")).unwrap_or(serial).replace('_', " ");
        let info = adb(serial, &["shell", "dumpsys battery; getprop ro.build.characteristics; echo name: $(settings get global device_name); echo serialno: $(getprop ro.serialno)"])
            .unwrap_or_default();
        let field = |name: &str| info.lines().find_map(|l| l.trim().strip_prefix(name).map(|v| v.trim().to_owned()));
        let wifi = crate::wireless::is_wifi_serial(serial);
        // El mismo aparato por cable y por WiFi a la vez: vale el cable.
        if wifi && field("serialno:").is_some_and(|hw| usb_listed(&out, &hw)) {
            continue;
        }
        let level: Option<u8> = field("level:").and_then(|v| v.parse().ok());
        let charging = ["AC powered:", "USB powered:", "Wireless powered:"].iter().any(|k| field(k).as_deref() == Some("true"));
        list.push(serde_json::json!({
            "serial": serial,
            "model": model,
            // El nombre que le puso la persona (Ajustes → Acerca de); si no, el modelo.
            "name": field("name:").filter(|n| !n.is_empty() && n != "null").unwrap_or_else(|| model.clone()),
            "tablet": info.lines().any(|l| l.contains("tablet")),
            "battery": level,
            "charging": charging,
            "via": if wifi { "wifi" } else { "usb" },
        }));
    }
    // Las que tienen el visor abierto y no están ya por adb.
    for e in crate::media_link::list() {
        let by_adb = list.iter().any(|d| {
            d["model"].as_str().is_some_and(|m| crate::media_link::same_model(m, &e.name))
                || d["serial"].as_str().is_some_and(|s| s.split(':').next() == Some(e.ip.as_str()))
        });
        if by_adb || list.iter().any(|d| d["serial"].as_str() == Some(e.serial().as_str())) {
            continue;
        }
        list.push(serde_json::json!({
            "serial": e.serial(),
            "model": e.name,
            "name": e.name,
            "tablet": e.tablet,
            "battery": null,
            "charging": false,
            "via": "app",
        }));
    }
    Ok(list)
}

fn usb_listed(devices: &[u8], hw: &str) -> bool {
    String::from_utf8_lossy(devices).lines().skip(1).any(|l| {
        let mut f = l.split_whitespace();
        f.next() == Some(hw) && f.next() == Some("device")
    })
}

/// Las series de los aparatos conectados por adb.
pub fn devices() -> Result<Vec<String>> {
    let out = Command::new("adb").arg("devices").output().context("adb no encontrado: instala android-tools")?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once('\t'))
        .filter(|(_, state)| state.trim() == "device")
        .map(|(s, _)| s.to_owned())
        .collect())
}

/// El nombre que le puso la persona al aparato (o su modelo).
pub fn device_name(serial: &str) -> String {
    if serial.starts_with(crate::media_link::PREFIX) {
        return crate::media_link::find(serial).map(|e| e.name).unwrap_or_else(|| "Tablet".into());
    }
    let name = adb(serial, &["shell", "settings get global device_name"]).unwrap_or_default().trim().to_owned();
    if !name.is_empty() && name != "null" {
        return name;
    }
    let model = adb(serial, &["shell", "getprop ro.product.model"]).unwrap_or_default().trim().to_owned();
    if model.is_empty() { "Celular".into() } else { model }
}

pub fn is_tablet(serial: &str) -> bool {
    adb(serial, &["shell", "getprop ro.build.characteristics"]).is_ok_and(|c| c.contains("tablet"))
}

/// La pastilla de la barra: corta («Tab S8+» de «Steven's Tab S8+»).
fn short_name(name: &str) -> String {
    let n = name.rsplit_once("'s ").map_or(name, |(_, rest)| rest).trim();
    let n = n.strip_prefix("Galaxy ").unwrap_or(n);
    n.chars().take(14).collect()
}

/// Un aviso del sistema (por si no hay ventana que lo muestre).
fn notify(title: &str, body: &str) {
    let _ = Command::new("notify-send").args(["-a", "Encaje", "-i", "phone", title, body]).status();
}

/// `encaje --app PAQUETE`: abre la app en una ventana y vuelve al cerrarla.
pub fn run(package: &str) -> Result<()> {
    let serial = match device() {
        Ok(s) => s,
        Err(e) => {
            // Desde el menú no hay terminal: que se vea por qué no abre.
            notify("No se encontró el celular", "Conéctalo por cable con la depuración USB activada.");
            return Err(e);
        }
    };
    let label = list(&serial)
        .ok()
        .and_then(|apps| apps.into_iter().find(|a| a.package == package).map(|a| a.label))
        .unwrap_or_else(|| package.to_owned());
    let name = device_name(&serial);

    let session = match Session::start(&serial, package) {
        Ok(s) => s,
        Err(e) => {
            notify(&format!("No se pudo abrir {label}"), &format!("{e:#}"));
            return Err(e);
        }
    };
    let shared = Arc::new(Shared::default());
    let writer = session.stream.try_clone()?;
    let reader = session.stream.try_clone()?;

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("{label} · {name}"))
            // El mismo nombre que su acceso directo (`--integrar`): el dock la reconoce.
            .with_app_id(crate::integrate::app_id(&serial, package))
            // La barra la dibuja Encaje (la del arte): igual en todos los escritorios.
            .with_decorations(false)
            .with_inner_size([WIDTH as f32 * SCALE, HEIGHT as f32 * SCALE + BAR])
            .with_min_inner_size([200.0, 300.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "encaje-app",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let shared2 = shared.clone();
            std::thread::Builder::new()
                .name("encaje-app-video".into())
                .spawn(move || {
                    if let Err(e) = receive(reader, &shared2, &ctx) {
                        tracing::info!("vídeo de la app terminado: {e:#}");
                    }
                    *shared2.gone.lock().unwrap() = true;
                    ctx.request_repaint();
                })?;
            Ok(Box::new(Window::new(shared, writer, label, short_name(&name))))
        }),
    );
    drop(session);
    result.map_err(|e| anyhow::anyhow!("ventana: {e}"))
}

// ---- adb ----

fn adb(serial: &str, args: &[&str]) -> Result<String> {
    let out = Command::new("adb").arg("-s").arg(serial).args(args).output().context("adb no encontrado")?;
    if !out.status.success() {
        bail!("adb {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// El primer celular o tablet conectado por adb (o `ANDROID_SERIAL`).
pub fn device() -> Result<String> {
    if let Ok(s) = std::env::var("ANDROID_SERIAL") {
        if s.starts_with(crate::media_link::PREFIX) {
            return Ok(s);
        }
        return Ok(crate::wireless::resolve(&s));
    }
    let adb_device = Command::new("adb").arg("devices").output().ok().and_then(|out| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .skip(1)
            .filter_map(|l| l.split_once('\t'))
            .find(|(_, state)| state.trim() == "device")
            .map(|(s, _)| s.to_owned())
    });
    // Sin adb: la tablet que tenga abierto el visor de Encaje.
    adb_device
        .or_else(|| crate::media_link::list().first().map(|e| e.serial()))
        .context("no hay ningún celular ni tablet: abre Encaje en la tablet o conéctala por cable")
}

fn push_server(serial: &str) -> Result<()> {
    let local = std::env::temp_dir().join(format!("encaje-app-{}.jar", std::process::id()));
    std::fs::write(&local, crate::input_only::SERVER_JAR)?;
    let pushed = adb(serial, &["push", &local.to_string_lossy(), crate::input_only::REMOTE_JAR]);
    let _ = std::fs::remove_file(&local);
    pushed.map(|_| ()).context("no se pudo subir el servidor al celular")
}

/// El servidor corriendo en el celular y el socket hacia él.
pub(crate) struct Session {
    serial: String,
    /// Por adb: el servidor en el celular y el `adb forward`. Directo a la
    /// app (`encaje:…`, ver `media_link.rs`): nada de eso.
    child: Option<Child>,
    port: Option<u16>,
    pub(crate) stream: TcpStream,
}

impl Session {
    fn start(serial: &str, package: &str) -> Result<Self> {
        // Cada ventana con su socket: se pueden abrir varias apps a la vez.
        let socket = format!("encaje-app-{}-{}", std::process::id(), package.replace('.', "-"));
        Self::launch(serial, SERVER_CLASS, &socket, &format!("{package} {WIDTH} {HEIGHT} {DPI}"))
    }

    /// Sube el jar, lanza `CLASS SOCKET ARGS` en el celular, espera «listo»
    /// y se conecta a su socket con `adb forward`.
    pub(crate) fn launch(serial: &str, class: &str, socket: &str, args: &str) -> Result<Self> {
        if serial.starts_with(crate::media_link::PREFIX) {
            return Self::direct(serial, class, args);
        }
        push_server(serial)?;
        let cmd = format!("CLASSPATH={} app_process / {class} {socket} {args}", crate::input_only::REMOTE_JAR);
        let mut child = Command::new("adb")
            .args(["-s", serial, "shell", &cmd])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("no se pudo lanzar adb shell")?;
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        loop {
            match lines.next() {
                Some(Ok(l)) if l.trim() == "listo" => break,
                Some(Ok(l)) if l.starts_with("error:") => bail!("{}", l.trim_start_matches("error:").trim()),
                Some(Ok(l)) => tracing::info!("celular: {l}"),
                _ => bail!("el servidor del celular terminó al arrancar"),
            }
        }
        std::thread::spawn(move || {
            for l in lines.map_while(Result::ok) {
                tracing::info!("celular: {l}");
            }
        });
        let port: u16 = adb(serial, &["forward", "tcp:0", &format!("localabstract:{socket}")])?
            .trim()
            .parse()
            .context("adb forward no dio un puerto")?;
        let stream = TcpStream::connect(("127.0.0.1", port)).context("no se pudo conectar con el celular")?;
        let _ = stream.set_nodelay(true);
        Ok(Self { serial: serial.to_owned(), child: Some(child), port: Some(port), stream })
    }

    /// Sin adb: se le pide a la app de Encaje de la tablet, que habla el
    /// mismo protocolo que los servidores que se lanzan por adb.
    fn direct(serial: &str, class: &str, args: &str) -> Result<Self> {
        let what = match class {
            "dev.encaje.CameraServer" => "camera",
            "dev.encaje.AudioServer" => "audio",
            _ => bail!("las apps del celular en ventanas necesitan el cable o adb por WiFi"),
        };
        let entry = crate::media_link::find(serial)
            .with_context(|| "la tablet ya no tiene Encaje abierto (abre el visor en ella)".to_string())?;
        let stream = crate::media_link::connect(&entry, &format!("{what} {args}"))?;
        Ok(Self { serial: serial.to_owned(), child: None, port: None, stream })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Al cerrar el socket el servidor suelta la pantalla virtual y sale.
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        if let Some(port) = self.port {
            let _ = adb(&self.serial, &["forward", "--remove", &format!("tcp:{port}")]);
        }
        if let Some(child) = self.child.as_mut() {
            std::thread::sleep(Duration::from_millis(200));
            let _ = child.kill();
        }
    }
}

// ---- Vídeo ----

#[derive(Default)]
struct Shared {
    /// El último cuadro decodificado (se reemplaza: nunca hay cola).
    frame: Mutex<Option<egui::ColorImage>>,
    gone: Mutex<bool>,
    /// La rotación que pidió la app (0–3), si cambió.
    rotation: Mutex<Option<u8>>,
}

fn receive(stream: TcpStream, shared: &Shared, ctx: &egui::Context) -> Result<()> {
    let mut r = BufReader::with_capacity(1 << 20, stream);
    let mut decoder = openh264::decoder::Decoder::new()?;
    let mut rgba = Vec::new();
    let mut packet = Vec::new();
    loop {
        match read_u8(&mut r)? {
            OUT_INFO => {
                let (w, h) = (read_u32(&mut r)?, read_u32(&mut r)?);
                tracing::info!("pantalla de la app: {w}×{h}");
                // Otro tamaño = otro códec en el celular: decodificador nuevo.
                decoder = openh264::decoder::Decoder::new()?;
            }
            OUT_ROTATION => {
                let rot = read_u8(&mut r)?;
                tracing::info!("la app giró la pantalla: {rot}");
                *shared.rotation.lock().unwrap() = Some(rot);
                ctx.request_repaint();
            }
            OUT_VIDEO => {
                let _config = read_u8(&mut r)?;
                let _pts = read_u64(&mut r)?;
                let len = read_u32(&mut r)? as usize;
                packet.resize(len, 0);
                r.read_exact(&mut packet)?;
                match decoder.decode(&packet) {
                    Ok(Some(yuv)) => {
                        let (w, h) = yuv.dimensions();
                        rgba.resize(w * h * 4, 0);
                        yuv.write_rgba8(&mut rgba);
                        *shared.frame.lock().unwrap() = Some(egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba));
                        ctx.request_repaint();
                    }
                    Ok(None) => {}
                    Err(e) => tracing::debug!("cuadro con error: {e}"),
                }
            }
            OUT_GONE => bail!("la app se cerró en el celular"),
            other => bail!("mensaje desconocido del celular: {other}"),
        }
    }
}

fn read_u8(r: &mut impl Read) -> std::io::Result<u8> {
    let mut b = [0; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}
fn read_u32(r: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}
fn read_u64(r: &mut impl Read) -> std::io::Result<u64> {
    let mut b = [0; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_be_bytes(b))
}

// ---- Ventana ----

struct Window {
    shared: Arc<Shared>,
    out: TcpStream,
    texture: Option<egui::TextureHandle>,
    size: [usize; 2],
    pressed: bool,
    /// El tamaño pedido a la pantalla virtual, y uno nuevo esperando a que
    /// la ventana deje de cambiar.
    display: [u32; 2],
    pending: Option<([u32; 2], std::time::Instant)>,
    /// Lo que dice la barra: la app y la pastilla del aparato.
    label: String,
    device: String,
}

impl Window {
    fn new(shared: Arc<Shared>, out: TcpStream, label: String, device: String) -> Self {
        Self {
            shared,
            out,
            texture: None,
            size: [WIDTH as usize, HEIGHT as usize],
            pressed: false,
            display: [WIDTH, HEIGHT],
            pending: None,
            label,
            device,
        }
    }

    fn send(&mut self, msg: &[u8]) {
        let _ = self.out.write_all(msg);
    }

    fn touch(&mut self, action: u8, p: [f32; 2]) {
        let mut m = vec![IN_TOUCH, action];
        m.extend(p[0].to_be_bytes());
        m.extend(p[1].to_be_bytes());
        self.send(&m);
    }

    fn scroll(&mut self, p: [f32; 2], v: f32, h: f32) {
        let mut m = vec![IN_SCROLL];
        for f in [p[0], p[1], v, h] {
            m.extend(f.to_be_bytes());
        }
        self.send(&m);
    }

    fn key(&mut self, code: i32, meta: i32) {
        for action in [0u8, 1] {
            let mut m = vec![IN_KEY, action];
            m.extend(code.to_be_bytes());
            m.extend(meta.to_be_bytes());
            self.send(&m);
        }
    }

    /// La pantalla virtual sigue a la ventana: espera a que deje de
    /// cambiar (arrastrar el borde manda decenas de tamaños) y pide el nuevo.
    fn follow_window(&mut self, ctx: &egui::Context, rect: egui::Rect) {
        let want = [((rect.width() / SCALE) as u32) & !15, ((rect.height() / SCALE) as u32) & !15];
        let far = |a: u32, b: u32| a.abs_diff(b) >= 32;
        if !far(want[0], self.display[0]) && !far(want[1], self.display[1]) {
            self.pending = None;
            return;
        }
        match self.pending {
            Some((p, since)) if p == want && since.elapsed() >= Duration::from_millis(350) => {
                self.pending = None;
                self.display = want;
                let mut m = vec![IN_RESIZE];
                m.extend(want[0].to_be_bytes());
                m.extend(want[1].to_be_bytes());
                self.send(&m);
                tracing::info!("ventana → pantalla virtual {}×{}", want[0], want[1]);
            }
            Some((p, _)) if p == want => ctx.request_repaint_after(Duration::from_millis(100)),
            _ => {
                self.pending = Some((want, std::time::Instant::now()));
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
    }

    /// Pone la ventana en horizontal o en vertical (Ctrl+R, o la app giró).
    fn turn(ctx: &egui::Context, video: egui::Rect) {
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(video.height(), video.width() + BAR)));
    }

    /// La barra del arte: pastilla del aparato, nombre de la app y los tres
    /// botones. Se arrastra para mover; doble clic, maximizar.
    fn title_bar(&self, ui: &mut egui::Ui, bar: egui::Rect) {
        let ctx = ui.ctx().clone();
        let p = ui.painter();
        p.rect_filled(bar, 0.0, egui::Color32::from_rgb(0xf9, 0xf8, 0xf7));
        p.hline(bar.x_range(), bar.bottom() - 0.5, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xe6, 0xe5, 0xe3)));

        let drag = ui.interact(bar, egui::Id::new("barra"), egui::Sense::click_and_drag());
        if drag.drag_started_by(egui::PointerButton::Primary) {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if drag.double_clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }

        // Pastilla del aparato.
        let font = egui::FontId::proportional(11.5);
        let pill_text = p.layout_no_wrap(self.device.clone(), font, egui::Color32::from_rgb(0x0f, 0x76, 0x6e));
        let pill = egui::Rect::from_min_size(
            egui::pos2(bar.left() + 12.0, bar.center().y - 11.0),
            egui::vec2(pill_text.size().x + 16.0, 22.0),
        );
        p.rect_filled(pill, 6.0, egui::Color32::from_rgb(0xe6, 0xf4, 0xf2));
        p.galley(egui::pos2(pill.left() + 8.0, pill.center().y - pill_text.size().y / 2.0), pill_text, egui::Color32::PLACEHOLDER);

        // Botones: minimizar, maximizar, cerrar (círculos, como en el arte).
        let names = ["Minimizar", "Maximizar", "Cerrar"];
        let mut x = bar.right() - 14.0;
        let mut right_edge = bar.right();
        for (i, name) in names.iter().enumerate().rev() {
            let c = egui::pos2(x - 6.0, bar.center().y);
            let hit = egui::Rect::from_center_size(c, egui::vec2(24.0, 28.0));
            let r = ui.interact(hit, egui::Id::new(*name), egui::Sense::click()).on_hover_text(*name);
            let base = if i == 2 { egui::Color32::from_rgb(0xe5, 0x48, 0x4d) } else { egui::Color32::from_rgb(0xd4, 0xd3, 0xd0) };
            let color = if r.hovered() { base.gamma_multiply(0.8) } else { base };
            p.circle_filled(c, 6.0, color);
            if r.clicked() {
                match i {
                    0 => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                    1 => ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized)),
                    _ => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                }
            }
            right_edge = hit.left();
            x -= 20.0;
        }

        // Nombre de la app, entre la pastilla y los botones.
        let title = p.layout(
            self.label.clone(),
            egui::FontId::new(13.5, egui::FontFamily::Proportional),
            egui::Color32::from_rgb(0x2c, 0x2c, 0x2b),
            (right_edge - pill.right() - 20.0).max(20.0),
        );
        p.galley(egui::pos2(pill.right() + 10.0, bar.center().y - title.size().y / 2.0), title, egui::Color32::PLACEHOLDER);
    }

    /// Sin bordes del sistema, el tamaño se cambia agarrando el borde.
    /// Devuelve true si el puntero está en un borde (y ese clic no es de la app).
    fn edges(&self, ui: &egui::Ui, full: egui::Rect) -> bool {
        use egui::viewport::ResizeDirection as D;
        let ctx = ui.ctx();
        if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
            return false;
        }
        let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else { return false };
        let (l, r) = (pos.x - full.left() < EDGE, full.right() - pos.x < EDGE);
        let (t, b) = (pos.y - full.top() < EDGE, full.bottom() - pos.y < EDGE);
        let dir = match (l, r, t, b) {
            (true, _, true, _) => D::NorthWest,
            (_, true, true, _) => D::NorthEast,
            (true, _, _, true) => D::SouthWest,
            (_, true, _, true) => D::SouthEast,
            (true, ..) => D::West,
            (_, true, ..) => D::East,
            (_, _, true, _) => D::North,
            (.., true) => D::South,
            _ => return false,
        };
        ctx.set_cursor_icon(match dir {
            D::North | D::South => egui::CursorIcon::ResizeVertical,
            D::East | D::West => egui::CursorIcon::ResizeHorizontal,
            D::NorthWest | D::SouthEast => egui::CursorIcon::ResizeNwSe,
            D::NorthEast | D::SouthWest => egui::CursorIcon::ResizeNeSw,
        });
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
        }
        true
    }

    fn text(&mut self, s: &str) {
        for chunk in s.as_bytes().chunks(4000) {
            let mut m = vec![IN_TEXT];
            m.extend((chunk.len() as u16).to_be_bytes());
            m.extend(chunk);
            self.send(&m);
        }
    }

    /// Teclas que no son texto → código de Android.
    fn android_key(key: egui::Key) -> Option<i32> {
        use egui::Key::*;
        Some(match key {
            Enter => 66,
            Backspace => 67,
            Delete => 112,
            Tab => 61,
            Escape => KEYCODE_BACK,
            ArrowUp => 19,
            ArrowDown => 20,
            ArrowLeft => 21,
            ArrowRight => 22,
            Home => 122,
            End => 123,
            PageUp => 92,
            PageDown => 93,
            _ => return None,
        })
    }
}

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if *self.shared.gone.lock().unwrap() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if let Some(img) = self.shared.frame.lock().unwrap().take() {
            self.size = img.size;
            match &mut self.texture {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => self.texture = Some(ctx.load_texture("app", img, egui::TextureOptions::LINEAR)),
            }
        }

        let bg = egui::Color32::from_rgb(0x16, 0x16, 0x16);
        let full = ui.max_rect();
        let on_edge = self.edges(ui, full);
        let bar = egui::Rect::from_min_max(full.min, egui::pos2(full.right(), full.top() + BAR));
        let rect = egui::Rect::from_min_max(egui::pos2(full.left(), bar.bottom()), full.max);
        if let Some(rot) = self.shared.rotation.lock().unwrap().take() {
            // La app quiere horizontal (1, 3) o vertical (0, 2).
            if (rot % 2 == 1) != (rect.width() > rect.height()) {
                Self::turn(&ctx, rect);
            }
        }
        self.follow_window(&ctx, rect);
        ui.painter().rect_filled(rect, 0.0, bg);
        let [w, h] = [self.size[0] as f32, self.size[1] as f32];
        let k = (rect.width() / w).min(rect.height() / h);
        let shown = egui::Rect::from_center_size(rect.center(), egui::vec2(w * k, h * k));
        let response = ui.allocate_rect(rect, egui::Sense::click_and_drag());
        self.title_bar(ui, bar);

        match &self.texture {
            Some(t) => {
                ui.painter().image(t.id(), shown, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
            }
            None => {
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "Abriendo la app en el celular…",
                    egui::FontId::proportional(15.0), egui::Color32::from_gray(170));
            }
        }

        // Puntero → coordenadas de la pantalla virtual.
        let to_app = |p: egui::Pos2| -> [f32; 2] {
            [((p.x - shown.min.x) / k).clamp(0.0, w - 1.0), ((p.y - shown.min.y) / k).clamp(0.0, h - 1.0)]
        };
        let events = ui.input(|i| i.events.clone());
        let hover = response.hover_pos();
        for ev in events {
            match ev {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                    if pressed && shown.contains(pos) && !on_edge {
                        self.pressed = true;
                        self.touch(0, to_app(pos));
                    } else if !pressed && self.pressed {
                        self.pressed = false;
                        self.touch(1, to_app(pos));
                    }
                }
                egui::Event::PointerButton { button: egui::PointerButton::Secondary | egui::PointerButton::Extra1, pressed: true, .. } => {
                    self.key(KEYCODE_BACK, 0);
                }
                egui::Event::PointerMoved(pos) if self.pressed => self.touch(2, to_app(pos)),
                egui::Event::MouseWheel { delta, unit, .. } => {
                    if let Some(p) = hover.filter(|p| shown.contains(*p)) {
                        let per_notch = match unit {
                            egui::MouseWheelUnit::Point => 50.0,
                            egui::MouseWheelUnit::Line => 1.0,
                            egui::MouseWheelUnit::Page => 0.1,
                        };
                        self.scroll(to_app(p), delta.y / per_notch, -delta.x / per_notch);
                    }
                }
                egui::Event::Text(t) => self.text(&t),
                egui::Event::Paste(t) => self.text(&t),
                egui::Event::Copy => self.key(KEYCODE_C, META_CTRL),
                egui::Event::Cut => self.key(KEYCODE_X, META_CTRL),
                egui::Event::Key { key: egui::Key::R, pressed: true, modifiers, .. } if modifiers.command => {
                    Self::turn(&ctx, rect);
                }
                egui::Event::Key { key: egui::Key::A, pressed: true, modifiers, .. } if modifiers.command => {
                    self.key(KEYCODE_A, META_CTRL)
                }
                egui::Event::Key { key, pressed: true, .. } => {
                    if let Some(code) = Self::android_key(key) {
                        self.key(code, 0);
                    }
                }
                _ => {}
            }
        }
    }
}
