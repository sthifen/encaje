//! Encaje: monitor virtual para GNOME y KDE Plasma (Wayland) transmitido a
//! un navegador o a la app Android, por WiFi (WebRTC) o por cable USB (ADB).
//!
//! Flujo: compositor (monitor virtual, ver `backend`) → PipeWire → H.264 (NVENC/VA-API/OpenH264) →
//! broadcast → { WebRTC | WebSocket+WebCodecs } → visor.
//!
//! Con `--input-only` no se transmite nada: la tablet sigue con su Android y
//! recibe el ratón y el teclado del PC (ver `input_only.rs`).

mod adb;
mod app_window;
mod audio;
mod backend;
mod borde_estilo;
mod capture;
mod clipboard;
mod diagnose;
mod encoder;
mod events;
mod extras;
mod firewall;
mod grab_window;
mod gui;
mod guide;
mod h264;
mod input_only;
mod integrate;
mod lan;
mod media_link;
mod memguard;
mod mode;
mod notch;
mod setup;
mod shortcut;
mod tray;
mod pc_apps;
mod phone_notes;
mod overlay;
mod rtc_peer;
mod server;
mod viewers;
mod webcam;
mod wireless;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use tokio::sync::{broadcast, mpsc};

#[derive(Parser)]
#[command(version, about = "Encaje: la tablet como segundo monitor o con el ratón y el teclado del PC (GNOME o KDE Plasma, Wayland)")]
struct Args {
    /// Ancho fijo del monitor virtual. Sin --width/--height la resolución
    /// se adapta a la pantalla de cada visor (y a su escala de rendimiento).
    #[arg(long, requires = "height")]
    width: Option<u32>,
    /// Alto fijo del monitor virtual
    #[arg(long, requires = "width")]
    height: Option<u32>,
    /// Fotogramas por segundo fijos. Sin --fps se usa la frecuencia de la
    /// pantalla del visor (60, 90, 120 Hz…), hasta --max-fps
    #[arg(long)]
    fps: Option<u32>,
    /// Máximo de fotogramas por segundo cuando siguen al visor
    #[arg(long, default_value_t = 120)]
    max_fps: u32,
    /// Bitrate máximo en kbit/s (baja solo si la red no da para más). Sin
    /// él, se calcula según la resolución y los fps (8–40 Mbit/s)
    #[arg(long)]
    bitrate: Option<u32>,
    /// Codificador H.264
    #[arg(long, value_enum, default_value_t = encoder::EncoderKind::Auto)]
    encoder: encoder::EncoderKind,
    /// Dirección de escucha
    #[arg(long, default_value = "0.0.0.0")]
    bind: IpAddr,
    /// Puerto HTTP
    #[arg(long, default_value_t = 8787)]
    port: u16,
    /// No configurar `adb reverse` automáticamente para móviles por USB
    #[arg(long)]
    no_usb: bool,
    /// No transmitir la pantalla: la tablet (por USB) sigue mostrando Android
    /// y el ratón y el teclado pasan a ella al entrar en el monitor virtual
    #[arg(long, visible_alias = "solo-entrada")]
    input_only: bool,
    /// Modo con el que arranca el servidor normal: `monitor` (por defecto) o
    /// `control`. Se cambia en caliente con SIGUSR1 (Control) y SIGUSR2
    /// (Monitor) sin quitar el monitor virtual.
    #[arg(long, value_parser = ["monitor", "control"])]
    modo: Option<String>,
    /// Ventana para elegir el modo (la usa el acceso directo del menú)
    #[arg(long)]
    gui: bool,
    /// Escribe un informe para reportar un fallo (sistema, escritorio,
    /// codificadores, registro) y muestra el enlace para enviarlo
    #[arg(long, visible_alias = "diagnose")]
    diagnostico: bool,

    /// Abre una app del celular (por su paquete, p. ej. com.whatsapp) en una
    /// ventana del PC. El celular va por cable con la depuración USB activada.
    #[arg(long, value_name = "PAQUETE")]
    app: Option<String>,

    /// Lista las apps del celular conectado (paquete, nombre e icono).
    #[arg(long)]
    apps: bool,

    /// Celulares y tablets conectados, con su batería, en JSON (para el notch).
    #[arg(long)]
    estado: bool,

    /// Pone las apps de los celulares conectados en el menú de aplicaciones
    /// (y en una carpeta en GNOME), para abrirlas y fijarlas en el dock.
    #[arg(long)]
    integrar: bool,

    /// Quita del menú todo lo que puso --integrar.
    #[arg(long)]
    desintegrar: bool,

    /// Usa la cámara del celular como webcam del PC (aparece como «Cámara de
    /// Encaje» en Meet, Zoom, Discord…). Necesita v4l2loopback.
    #[arg(long)]
    camara: bool,

    /// El micrófono del celular o la tablet como micrófono del PC
    /// («Micrófono de …» en Meet, Zoom, Discord…).
    #[arg(long)]
    microfono: bool,

    /// El parlante del celular o la tablet como salida de audio del PC.
    #[arg(long)]
    parlante: bool,

    /// Con --camara: la cámara de adelante (la de las selfies).
    #[arg(long)]
    frontal: bool,

    /// Prepara la cámara virtual (carga v4l2loopback; pide la contraseña).
    #[arg(long)]
    preparar_camara: bool,

    /// El borde de Encaje: una rayita bajo la barra de arriba que, al pasar
    /// el ratón, despliega tus aparatos, sus apps, la cámara, el audio… Se
    /// queda abierto (arranca con la sesión).
    #[arg(long, visible_alias = "notch")]
    borde: bool,
    /// El cuadro grande de Encaje: una ventana con todo (monitor, control,
    /// aparatos, cámara, audio, música), como la del Encaje original.
    #[arg(long)]
    cuadro: bool,
    /// Con --cuadro: desplegarlo junto a este punto (X,Y: donde está el ícono
    /// de la bandeja) y cerrarlo al hacer clic fuera, como un menú.
    #[arg(long, requires = "cuadro", value_name = "X,Y")]
    cerca: Option<String>,
    /// Con --borde: desplegarlo al abrir (o desplegar el que ya está
    /// corriendo). Es lo que hace la entrada del menú.
    #[arg(long, requires = "borde")]
    abrir: bool,
    /// La ventana de primeros pasos (atajo, tablet y app)
    #[arg(long)]
    primeros_pasos: bool,
    /// Pedir al escritorio el atajo de teclado que abre Encaje
    #[arg(long, hide = true)]
    atajo: bool,

    /// Sin escritorio: transmite una imagen sintética (pruebas de estrés y
    /// de rendimiento en contenedores)
    #[arg(long, visible_alias = "test-source", hide = true)]
    fuente_prueba: bool,
    /// Este proceso es un monitor extra de otro (uso interno); el número
    /// distingue su posición guardada
    #[arg(long, hide = true)]
    extra_monitor: Option<u8>,
    /// Escribir eventos en JSON para la interfaz (líneas que empiezan por @)
    #[arg(long, hide = true)]
    events: bool,
    /// Animación de conexión (uso interno de la interfaz)
    #[arg(long, hide = true)]
    overlay: Option<String>,
}

/// Un monitor extra sobra cuando su tablet deja de usarlo.
async fn abandoned(viewers: &viewers::Viewers, extra: bool) {
    if !extra {
        return std::future::pending().await;
    }
    viewers.wait_idle(EXTRA_MONITOR_GRACE).await;
}

/// Lo que espera un monitor extra a que vuelva su tablet.
const EXTRA_MONITOR_GRACE: std::time::Duration = std::time::Duration::from_secs(20);

/// Ruta de este ejecutable para lanzar hijos. Si se recompiló mientras corría,
/// Linux la da con " (deleted)" al final y lanzar falla con ENOENT; en ese caso
/// se usa el archivo nuevo que quedó en la misma ruta.
pub fn self_exe() -> std::io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    if exe.exists() {
        return Ok(exe);
    }
    let s = exe.to_string_lossy();
    match s.strip_suffix(" (deleted)") {
        Some(orig) if std::path::Path::new(orig).exists() => Ok(orig.into()),
        _ => Ok(exe),
    }
}

/// Que los descriptores heredados (del 3 en adelante) no pasen a los hijos.
/// El AppImage deja abierto el fd 1023 hacia su punto de montaje: sin esto,
/// cada Encaje relanzado (y el servidor de adb) lo heredaba, el montaje
/// viejo quedaba ocupado y su proceso del AppImage no se cerraba nunca: se
/// iban juntando `encaje.appimage --borde` sueltos con cada reinicio.
fn no_heredar_fds() {
    let Ok(dir) = std::fs::read_dir("/proc/self/fd") else { return };
    let fds: Vec<i32> = dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).filter(|&fd| fd > 2).collect();
    for fd in fds {
        // SAFETY: solo se marca FD_CLOEXEC; si el fd ya no existe (el de
        // read_dir, ya cerrado) fcntl devuelve error y no pasa nada.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
}

fn main() -> Result<()> {
    no_heredar_fds();
    // RUST_LOG permite más detalle, p. ej. RUST_LOG=debug. El registro va a
    // stderr: stdout queda para los eventos de la interfaz.
    //
    // Además, todo se añade a ~/.local/state/encaje/encaje.log: desde el menú
    // de aplicaciones nadie ve stderr, y es lo que lleva `--diagnostico`.
    let args = Args::parse();
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "error,encaje=info".into());
    // Las pruebas (`--fuente-prueba`) no ensucian el registro de verdad.
    let file = (!args.fuente_prueba).then(diagnose::open_log).flatten().map(|f| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_thread_names(true)
            .with_writer(std::sync::Mutex::new(f))
    });
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_target(false).with_writer(std::io::stderr))
        .with(file)
        .init();
    diagnose::install_panic_hook();
    if args.diagnostico {
        return diagnose::run_cli();
    }
    if args.primeros_pasos {
        return setup::run();
    }
    if args.atajo {
        return shortcut::run_cli();
    }
    if args.cuadro {
        let cerca = args.cerca.as_deref().and_then(|c| {
            let (x, y) = c.split_once(',')?;
            Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
        });
        return notch::run_cuadro(cerca);
    }
    if args.borde {
        return notch::run(args.abrir);
    }
    if args.camara {
        return webcam::run(args.frontal);
    }
    if args.preparar_camara {
        return webcam::prepare();
    }
    if args.microfono {
        return audio::run(audio::Kind::Mic);
    }
    if args.parlante {
        return audio::run(audio::Kind::Speaker);
    }
    if args.integrar {
        return integrate::run();
    }
    if args.desintegrar {
        return integrate::remove_all();
    }
    if args.estado {
        return app_window::print_status();
    }
    if args.apps {
        return app_window::print_list();
    }
    if let Some(package) = &args.app {
        return app_window::run(package);
    }
    tracing::info!(
        "Encaje {} ({}) pid {}",
        env!("CARGO_PKG_VERSION"),
        std::env::args().skip(1).collect::<Vec<_>>().join(" "),
        std::process::id()
    );
    // La interfaz y la animación usan su propio bucle (GTK / X11), sin tokio.
    if args.gui {
        return gui::run();
    }
    if let Some(spec) = &args.overlay {
        return overlay::run(spec);
    }
    let rt = tokio::runtime::Runtime::new()?;
    let result = rt.block_on(serve(args));
    rt.shutdown_timeout(std::time::Duration::from_millis(300));
    // Salir sin los destructores de las bibliotecas: el de NVENC (libnvcuvid)
    // se bloquea si el codificador sigue en marcha y el proceso no terminaría
    // nunca (la interfaz no podría cambiar de modo).
    let code = match &result {
        _ if memguard::tripped() => memguard::EXIT_CODE,
        Ok(()) => 0,
        Err(e) => {
            tracing::error!("{e:#}");
            eprintln!("Error: {e:?}");
            1
        }
    };
    let _ = std::io::Write::flush(&mut std::io::stdout());
    unsafe { libc::_exit(code) }
}

async fn serve(args: Args) -> Result<()> {
    if args.events {
        events::enable();
    }
    memguard::spawn();
    let fixed = args.width.zip(args.height).map(|(w, h)| (w & !1, h & !1));
    let (width, height) = fixed.unwrap_or((1920, 1080));
    // Hasta que un visor diga su frecuencia, 60.
    let fps = args.fps.unwrap_or(60.min(args.max_fps)).clamp(1, 240);

    if args.input_only {
        let env = backend::Environment::detect();
        return input_only::run(&env, fixed).await;
    }

    // Reservar el puerto antes de crear el monitor virtual.
    let addr = SocketAddr::new(args.bind, args.port);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("no se pudo escuchar en {addr}"))?;

    if args.extra_monitor.is_none() {
        lan::spawn_beacon(args.port);
    }

    let env = backend::Environment::detect();
    tracing::info!("sesión: {} / escritorio: {}", env.session_type, env.desktop);

    let can_extend = args.extra_monitor.is_none()
        && (args.fuente_prueba || env.kind_or_probe().await == Some(backend::Desktop::Gnome));
    if !args.no_usb {
        let extra_ports = if can_extend { extras::ports(args.port).to_vec() } else { Vec::new() };
        tokio::spawn(adb::watch(args.port, extra_ports));
    }

    // El monitor principal no se crea hasta que alguien entra (ver
    // server::lobby). Los extra sí de una vez: los pide una tablet ya conectada.
    if args.extra_monitor.is_none() {
        mode::init(if args.modo.as_deref() == Some("control") { mode::Mode::Control } else { mode::Mode::Monitor });
    }
    // Los monitores extra cuelgan del principal; ya en la sala de espera
    // se pueden pedir (ver server::lobby).
    let extras = Arc::new(extras::Extras::new(args.port, can_extend));
    let listener = if args.extra_monitor.is_none() {
        let std_listener = listener.into_std()?;
        let waiting = tokio::net::TcpListener::from_std(std_listener.try_clone()?)?;
        tokio::select! {
            r = server::lobby(waiting, (width, height), extras.clone()) => r?,
            _ = tokio::signal::ctrl_c() => return Ok(()),
        }
        tokio::net::TcpListener::from_std(std_listener)?
    } else {
        listener
    };
    // Si se entra por Control, el monitor se crea ya a la medida de la tablet.
    let (width, height) = match fixed {
        None if mode::is_control() && !args.fuente_prueba => {
            input_only::tablet_monitor_size().await.unwrap_or((width, height))
        }
        _ => (width, height),
    };

    if let Some(n) = args.extra_monitor {
        backend::layout::set_extra_monitor(n);
    }
    let display: Arc<dyn backend::VirtualDisplay> = if args.fuente_prueba {
        Arc::new(backend::test::TestDisplay::new())
    } else {
        backend::create(&env, width, height).await?.into()
    };
    events::set_monitor(display.placed());

    // Captura → codificador (hilos nativos) → broadcast a clientes (tokio).
    let slot = Arc::new(capture::FrameSlot::default());
    let capture = Arc::new(if args.fuente_prueba {
        capture::spawn_test(width, height, fps, slot.clone())
    } else {
        capture::spawn(display.node_id(), width, height, fps, display.capture_follows_output(), slot.clone(), true)
    });
    let (frames_tx, _) = broadcast::channel(8);
    let keyreq = encoder::KeyframeRequest::default();
    let rate = encoder::BitrateControl::new(args.bitrate);
    encoder::spawn(
        slot,
        frames_tx.clone(),
        keyreq.clone(),
        encoder::EncoderSettings {
            kind: args.encoder,
            fps: capture.fps.clone(),
            bitrate_kbps: rate.max_kbps(),
            rate: rate.clone(),
        },
    );

    // Entrada remota: se procesa en orden en una sola tarea.
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    let d = display.clone();
    let geometry = capture.geometry.clone();
    tokio::spawn(async move {
        // Mutter aborta (y con él toda la sesión de GNOME) si recibe un
        // touch_down en un dedo que ya está abajo; pasa si se pierde un
        // touch_up (reconexión, dos clientes a la vez). Se lleva la cuenta
        // de los dedos abajo y se descarta o se completa lo que no cuadre.
        let mut touching = std::collections::HashSet::new();
        while let Some(ev) = input_rx.recv().await {
            let ev = match ev {
                backend::InputEvent::TouchDown { id, .. } if !touching.insert(id) => {
                    let _ = d.inject(backend::InputEvent::TouchUp { id }, geometry.get()).await;
                    ev
                }
                backend::InputEvent::TouchMove { id, .. } if !touching.contains(&id) => continue,
                backend::InputEvent::TouchUp { id } if !touching.remove(&id) => continue,
                ev => ev,
            };
            if let Err(e) = d.inject(ev, geometry.get()).await {
                tracing::debug!("inyección de entrada falló: {e}");
            }
        }
    });

    let viewers = Arc::new(viewers::Viewers::new());

    let state = server::AppState {
        frames: frames_tx,
        keyreq,
        rate,
        input: input_tx,
        capture,
        display: display.clone(),
        auto_size: fixed.is_none(),
        auto_fps: args.fps.is_none().then_some(args.max_fps),
        viewers: viewers.clone(),
        extras,
    };
    // Control encima del mismo monitor (ver mode.rs).
    if args.extra_monitor.is_none() && !args.no_usb {
        let (d, c) = (display.clone(), state.capture.clone());
        tokio::spawn(async move {
            let mut kit = None;
            loop {
                mode::wait_for(mode::Mode::Control).await;
                if kit.is_none() {
                    match input_only::Kit::new() {
                        Ok(k) => kit = Some(k),
                        Err(e) => {
                            tracing::warn!("Control no disponible: {e:#}");
                            mode::set(mode::Mode::Monitor);
                            continue;
                        }
                    }
                }
                if let Some(kit) = kit.as_mut() {
                    input_only::run_shared(kit, d.clone(), c.clone()).await;
                }
                mode::wait_for(mode::Mode::Monitor).await;
            }
        });
    }
    for ip in lan::addresses() {
        tracing::info!("visor por WiFi en http://{ip}:{}", addr.port());
    }

    let closed = tokio::select! {
        r = server::serve(state, listener) => r.map(|_| false),
        _ = tokio::signal::ctrl_c() => {
            tracing::info!("cerrando…");
            Ok(false)
        }
        _ = display.closed() => Ok(true),
        _ = abandoned(&viewers, args.extra_monitor.is_some()) => {
            tracing::info!("su tablet se fue: se quita este monitor");
            Ok(false)
        }
    };
    // Acotado: si Mutter tarda en contestar, no dejar a la interfaz (o al
    // notch) esperando para cambiar de modo.
    let t = std::time::Instant::now();
    if tokio::time::timeout(std::time::Duration::from_millis(2500), display.stop()).await.is_err() {
        tracing::warn!("el monitor tardó en cerrarse; se sale igual");
    }
    tracing::info!("cerrado en {} ms", t.elapsed().as_millis());
    mode::clear();
    if closed? {
        anyhow::bail!("{}", backend::CLOSED_MESSAGE);
    }
    Ok(())
}
