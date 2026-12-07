//! Servidor HTTP: visor estático, señalización WebRTC y WebSockets.
//!
//! * `POST /offer`      – WebRTC (LAN, el navegador no necesita contexto seguro).
//! * `GET  /ws/video`   – H.264 Annex-B crudo por WebSocket para decodificar con
//!   WebCodecs. Funciona sobre TCP, así que pasa por `adb reverse` (USB).
//! * `GET  /ws/input`   – eventos de ratón/táctil/teclado en JSON.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use bytes::{BufMut, BytesMut};
use serde_json::json;
use tokio::sync::{broadcast, mpsc, watch};
use webrtc::peer_connection::RTCSessionDescription;

use crate::capture::Capture;
use crate::backend::{InputEvent, VirtualDisplay};
use crate::encoder::{BitrateControl, ClientRate, EncodedFrame, KeyframeRequest};
use crate::extras::Extras;
use crate::viewers::{Claim, Link, Owner, Viewers};

const INDEX_HTML: &str = include_str!("../web/index.html");

#[derive(Clone)]
pub struct AppState {
    pub frames: broadcast::Sender<EncodedFrame>,
    pub keyreq: KeyframeRequest,
    pub rate: Arc<BitrateControl>,
    pub input: mpsc::UnboundedSender<InputEvent>,
    pub capture: Arc<Capture>,
    pub display: Arc<dyn VirtualDisplay>,
    /// La resolución sigue a los visores (si no se fijó con --width/--height).
    pub auto_size: bool,
    /// La frecuencia sigue a la pantalla del visor (si no se fijó con --fps),
    /// hasta este máximo.
    pub auto_fps: Option<u32>,
    /// Quién usa el monitor.
    pub viewers: Arc<Viewers>,
    /// Los monitores extra que cuelgan de este.
    pub extras: Arc<Extras>,
}

/// Quién se conecta (`?client=…&name=…&mode=ask`). El navegador y las apps
/// antiguas no lo dicen: ver `viewers.rs`.
#[derive(serde::Deserialize)]
struct ViewerQuery {
    client: Option<String>,
    name: Option<String>,
    mode: Option<String>,
    /// El puesto lo ocupa esta conexión de entrada y no la de vídeo: así lo
    /// hace el visor web, que por WebRTC no tiene una conexión de vídeo.
    seat: Option<String>,
    /// `PUERTO.TOKEN` donde la app atiende cámara, micrófono y parlante sin
    /// adb (ver `media_link.rs`).
    media: Option<String>,
    /// `1` si es una tablet.
    tablet: Option<String>,
}

impl ViewerQuery {
    /// Deja anotada la tablet para la cámara y el audio sin adb.
    fn register_media(&self, peer: SocketAddr) -> Option<crate::media_link::Registration> {
        let (client, media) = (self.client.as_deref()?, self.media.as_deref()?);
        let name = self.name.clone().unwrap_or_else(|| peer.ip().to_string());
        crate::media_link::register(client, &name, peer, media, self.tablet.as_deref() == Some("1"))
    }

    /// Pide el monitor; si lo usa otro, se lo dice al visor y da `Err`.
    async fn claim(&self, s: &AppState, peer: SocketAddr, socket: &mut WebSocket) -> Result<Option<Seat>, ()> {
        let Some(client) = self.client.clone() else { return Ok(None) };
        if self.wants_extra() {
            send_to_extra(&s.extras, &client, socket).await;
            return Err(());
        }
        // Por `adb reverse` el visor llega desde este mismo equipo.
        let link = if peer.ip().is_loopback() { Link::Usb } else { Link::Wifi };
        let name = self.name.clone().unwrap_or_else(|| peer.ip().to_string());
        match s.viewers.claim(&client, &name, link, Claim::parse(self.mode.as_deref())) {
            Ok(session) => Ok(Some(Seat { client, session })),
            Err(by) => {
                tracing::info!("{name} espera: el monitor lo usa {by}");
                let _ = socket.send(notice("busy", &by, s.extras.supported())).await;
                Err(())
            }
        }
    }
}

impl ViewerQuery {
    /// «Añadir otro monitor»: no compite por este, se le da uno propio.
    fn wants_extra(&self) -> bool {
        self.client.is_some() && self.mode.as_deref() == Some("extra")
    }
}

/// Crea (o reusa) el monitor extra de `client` y le dice al visor a qué
/// puerto pasarse. El visor no sigue en esta conexión.
async fn send_to_extra(extras: &Extras, client: &str, socket: &mut WebSocket) {
    let reply = match extras.add(client).await {
        Some(port) => json!({ "type": "moved", "port": port }).to_string().into(),
        None => notice_text("full", "", false),
    };
    let _ = socket.send(Message::Text(reply)).await;
}

/// Lo que dice la ventana del PC sobre quién usa los monitores.
fn in_use_label(owner: Option<String>, extras: usize) -> Option<String> {
    match (owner, extras) {
        (None, 0) => None,
        (Some(owner), 0) => Some(owner),
        (owner, 1) => Some(format!("{} y 1 monitor más", owner.unwrap_or_else(|| "ninguna tablet".into()))),
        (owner, n) => Some(format!("{} y {n} monitores más", owner.unwrap_or_else(|| "ninguna tablet".into()))),
    }
}

/// Este visor es el dueño del monitor.
struct Seat {
    client: String,
    session: u64,
}

pub async fn serve(state: AppState, listener: tokio::net::TcpListener) -> anyhow::Result<()> {
    let (owners, extras) = (state.viewers.watch(), state.extras.clone());
    tokio::spawn(async move {
        let mut shown = None;
        loop {
            let owner = owners.borrow().as_ref().map(Owner::label);
            let label = in_use_label(owner, extras.count().await);
            if label != shown {
                crate::events::viewer(label.clone());
                shown = label;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    let app = Router::new()
        .route("/", get(index))
        .route("/info", get(info))
        .route("/offer", post(offer))
        .route("/ws/video", get(ws_video))
        .route("/ws/input", get(ws_input))
        .with_state(Arc::new(state));

    // Sin Nagle: los frames P y las confirmaciones son paquetes pequeños que
    // TCP retendría hasta 40 ms esperando juntar más (sobre todo por adb).
    let listener = axum::serve::ListenerExt::tap_io(listener, |tcp| {
        let _ = tcp.set_nodelay(true);
    });
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await?;
    Ok(())
}

/// Sala de espera: el puerto ya escucha pero todavía no hay monitor virtual.
///
/// Crear el monitor hace que el escritorio reacomode todas las pantallas (y
/// redibuje fondos, barras…). En algunos equipos ese golpe basta para tumbar
/// una GPU frágil, y no tiene sentido darlo solo por mostrar el QR o por tener
/// Encaje abierto. Aquí se contesta `/info` igual que siempre, para que el
/// lanzador vea el PC; en cuanto un visor pide vídeo, entrada o WebRTC se
/// responde 503 (los visores reintentan en ~1 s) y se sale para crear el
/// monitor de verdad.
///
/// «Añadir otro monitor» no espera: el monitor extra es otro proceso y se
/// crea ya, sin crear también el principal (que nadie pidió).
pub async fn lobby(listener: tokio::net::TcpListener, size: (u32, u32), extras: Arc<Extras>) -> anyhow::Result<()> {
    let wanted = Arc::new(tokio::sync::Notify::new());
    let info = json!({ "width": size.0, "height": size.1, "fps": 60, "auto_size": true, "name": crate::lan::hostname(), "id": crate::lan::server_id(), "owner": "", "extend": extras.supported() });
    let ws_enter = {
        let wanted = wanted.clone();
        move |ws: WebSocketUpgrade, Query(q): Query<ViewerQuery>| {
            let (wanted, extras) = (wanted.clone(), extras.clone());
            async move {
                if q.wants_extra() {
                    let client = q.client.clone().unwrap_or_default();
                    return ws.on_upgrade(move |mut socket| async move { send_to_extra(&extras, &client, &mut socket).await });
                }
                wanted.notify_one();
                (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "1")], "preparando el monitor").into_response()
            }
        }
    };
    let enter = {
        let wanted = wanted.clone();
        move || {
            let wanted = wanted.clone();
            async move {
                wanted.notify_one();
                (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "1")], "preparando el monitor")
            }
        }
    };
    let app = Router::new()
        .route("/", get(index))
        .route("/info", get(move || {
            let info = info.clone();
            async move { ([(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")], Json(info)) }
        }))
        .route("/offer", post(enter))
        .route("/ws/video", get(ws_enter.clone()))
        .route("/ws/input", get(ws_enter));
    tracing::info!("esperando a una tablet (sin monitor virtual todavía)");
    crate::events::emit("waiting");
    tokio::select! {
        r = axum::serve(listener, app) => r?,
        _ = wanted.notified() => tracing::info!("una tablet quiere entrar: se crea el monitor"),
        _ = crate::mode::wait_for(crate::mode::Mode::Control) => tracing::info!("modo Control: se crea el monitor"),
    }
    Ok(())
}

async fn index() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")],
        INDEX_HTML,
    )
}

async fn info(State(s): State<Arc<AppState>>) -> impl IntoResponse {
    // CORS abierto: el lanzador de la app Android consulta desde file://.
    (
        [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
        Json(json!({ "width": s.capture.geometry.get().0, "height": s.capture.geometry.get().1, "fps": s.capture.fps.load(std::sync::atomic::Ordering::Relaxed), "auto_size": s.auto_size, "name": crate::lan::hostname(), "id": crate::lan::server_id(), "owner": s.viewers.owner_name().unwrap_or_default(), "extend": s.extras.supported() })),
    )
}

async fn offer(
    State(s): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(offer): Json<RTCSessionDescription>,
) -> Response {
    if let Some(r) = in_control() {
        return r;
    }
    tracing::info!("oferta WebRTC de {peer}");
    match crate::rtc_peer::answer(offer, peer.ip(), s.frames.subscribe(), s.keyreq.clone()).await
    {
        Ok(answer) => {
            crate::events::connected();
            Json(answer).into_response()
        }
        Err(e) => {
            tracing::warn!("WebRTC {peer}: {e:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response()
        }
    }
}

/// En modo Control no se atiende a visores (ver `mode.rs`).
fn in_control() -> Option<Response> {
    crate::mode::is_control().then(|| {
        (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "2")], "la tablet está en modo Control").into_response()
    })
}

async fn ws_video(
    ws: WebSocketUpgrade,
    State(s): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<ViewerQuery>,
) -> Response {
    // Otra tablet puede añadir su monitor aunque esta esté en Control.
    if !q.wants_extra() && let Some(r) = in_control() {
        return r;
    }
    ws.on_upgrade(move |mut socket| async move {
        let Ok(seat) = q.claim(&s, peer, &mut socket).await else { return };
        tracing::info!("visor WebSocket conectado: {peer}");
        let media = q.register_media(peer);
        crate::events::connected();
        stream_video(socket, s.clone(), seat.as_ref()).await;
        tracing::info!("visor WebSocket desconectado: {peer}");
        drop(media);
        if let Some(seat) = seat {
            s.viewers.release(seat.session);
        }
        crate::events::emit("disconnected");
    })
}

/// Aviso a un visor de que no le toca: `busy`, `replaced` o `full`. `extra`:
/// puede pedir otro monitor.
fn notice(kind: &str, by: &str, extra: bool) -> Message {
    Message::Text(notice_text(kind, by, extra))
}

fn notice_text(kind: &str, by: &str, extra: bool) -> axum::extract::ws::Utf8Bytes {
    json!({ "type": kind, "by": by, "extra": extra }).to_string().into()
}

/// Espera a que el monitor pase a otro y dice a quién (`None` si fue a otra
/// conexión de este mismo visor). Sin dueño propio, no termina nunca.
async fn lost_seat(owners: &mut watch::Receiver<Option<Owner>>, seat: Option<&Seat>) -> Option<String> {
    let Some(seat) = seat else { return std::future::pending().await };
    loop {
        if let Some(o) = owners.borrow_and_update().as_ref().filter(|o| o.session != seat.session) {
            return (o.client != seat.client).then(|| o.name.clone());
        }
        if owners.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

/// Cada mensaje binario: [flags u8 (bit0 = keyframe)][pts µs u64 BE][Annex-B].
///
/// El visor responde `{"ack": pts}` al recibir cada frame. Con eso se mide lo
/// que de verdad atraviesa el enlace (adb por USB, WiFi…) y se evita encolar:
/// si hay demasiado en vuelo se saltan frames y se baja el bitrate, en lugar
/// de acumular segundos de retraso en búferes de TCP/adb.
async fn stream_video(mut socket: WebSocket, s: Arc<AppState>, seat: Option<&Seat>) {
    let (width, height) = s.capture.geometry.get();
    let hello = json!({ "type": "config", "width": width, "height": height, "fps": s.capture.fps.load(std::sync::atomic::Ordering::Relaxed) });
    if socket.send(Message::Text(hello.to_string().into())).await.is_err() {
        return;
    }
    let mut frames = s.frames.subscribe();
    let mut flow = Flow::new(s.rate.register());
    s.keyreq.request();
    let mut synced = false;
    let mut key_requested = true;
    let mut last_stats = Instant::now() - Duration::from_secs(60);
    let mut owners = s.viewers.watch();
    let mut heartbeat = Heartbeat::new();
    loop {
        tokio::select! {
            _ = crate::mode::wait_for(crate::mode::Mode::Control) => {
                tracing::info!("modo Control: se corta el vídeo");
                return;
            }
            _ = heartbeat.tick() => {
                if heartbeat.dead() || socket.send(Message::Ping(Default::default())).await.is_err() {
                    tracing::info!("visor de vídeo sin responder: se suelta");
                    return;
                }
            }
            by = lost_seat(&mut owners, seat) => {
                if let Some(by) = by {
                    tracing::info!("el monitor pasa a {by}");
                    let _ = socket.send(notice("replaced", &by, s.extras.supported())).await;
                }
                return;
            }
            msg = socket.recv() => match heartbeat.seen(msg) {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(Message::Text(t))) => {
                    if t.as_str() == "keyframe" {
                        tracing::debug!("el visor pide un keyframe (resincronizar)");
                        synced = false;
                        key_requested = true;
                        s.keyreq.request();
                    } else if let Ok(Ack { ack }) = serde_json::from_str::<Ack>(&t) {
                        flow.on_ack(ack);
                    } else if let Ok(ViewerStats { stats }) = serde_json::from_str::<ViewerStats>(&t) {
                        // Lo que mide el visor: decodificar, dibujar, resincronizaciones.
                        // Como mucho cada 2 s y corto: lo manda un cliente cualquiera.
                        let text = stats.to_string();
                        if text.len() < 512 && last_stats.elapsed() > Duration::from_secs(2) {
                            last_stats = Instant::now();
                            tracing::info!("visor: {text}");
                        }
                    }
                }
                _ => {}
            },
            frame = frames.recv() => {
                let frame = match frame {
                    Ok(f) => f,
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::debug!("visor atrasado {n} frames, resincronizando");
                        synced = false;
                        key_requested = false;
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                flow.tick();
                if flow.dead() {
                    tracing::info!("visor sin responder hace {:?}: se suelta", Flow::DEAD_AFTER);
                    return;
                }
                if flow.congested() {
                    // Saltar este frame rompe la cadena de referencias: hará
                    // falta un keyframe, pero sólo cuando se vacíe el enlace.
                    flow.on_skip();
                    synced = false;
                    key_requested = false;
                    continue;
                }
                if !synced && !frame.keyframe {
                    if !key_requested && flow.drained() {
                        s.keyreq.request();
                        key_requested = true;
                    }
                    continue;
                }
                synced = true;
                let mut buf = BytesMut::with_capacity(frame.data.len() + 9);
                buf.put_u8(frame.keyframe as u8);
                buf.put_u64(frame.pts_us);
                buf.extend_from_slice(&frame.data);
                flow.on_send(frame.pts_us, buf.len());
                if socket.send(Message::Binary(buf.freeze())).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// Latido de un WebSocket: ping cada 1,5 s; sin nada del visor en 6 s (ni
/// el pong, que todos los clientes contestan) la conexión está muerta. Pasa
/// al cambiar la tablet de red: sin esto el socket viejo seguía «abierto»
/// minutos, ocupando el monitor y frenando el bitrate.
struct Heartbeat {
    interval: tokio::time::Interval,
    last_rx: Instant,
}

impl Heartbeat {
    const EVERY: Duration = Duration::from_millis(1500);
    const DEAD_AFTER: Duration = Duration::from_secs(6);

    fn new() -> Self {
        let mut interval = tokio::time::interval(Self::EVERY);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self { interval, last_rx: Instant::now() }
    }

    async fn tick(&mut self) {
        self.interval.tick().await;
    }

    fn dead(&self) -> bool {
        self.last_rx.elapsed() > Self::DEAD_AFTER
    }

    fn seen<T>(&mut self, msg: Option<Result<Message, T>>) -> Option<Result<Message, T>> {
        if matches!(msg, Some(Ok(_))) {
            self.last_rx = Instant::now();
        }
        msg
    }
}

#[derive(serde::Deserialize)]
struct Ack {
    ack: u64,
}

#[derive(serde::Deserialize)]
struct ViewerStats {
    stats: serde_json::Value,
}

/// Control de congestión de un visor WebSocket, guiado por el retraso
/// (como el de WebRTC): el retraso envío→ack crece antes de perder nada, así
/// que se baja el bitrate en cuanto sube y sólo se saltan frames si se dispara.
///
/// Por WiFi el retraso tiene picos que no son congestión: la radio del
/// visor se duerme entre frames sueltos (pantalla quieta) y tarda en
/// despertar. Por eso no se mira el retraso a secas sino la *cola*: lo que
/// sobra sobre el mínimo de los últimos segundos, descontado lo que tarda el
/// propio frame en pasar. Y si casi no se está enviando (pantalla quieta) un
/// pico no puede ser enlace lleno: no se baja la calidad por eso.
struct Flow {
    rate: ClientRate,
    max_kbps: u32,
    /// (pts, bytes, enviado) de los frames sin confirmar.
    inflight: VecDeque<(u64, usize, Instant)>,
    inflight_bytes: usize,
    /// Activo desde el primer ack (un visor antiguo sin acks no se limita).
    acks_seen: bool,
    last_ack: Instant,
    cap_kbps: u32,
    delivered: usize,
    window: Instant,
    goodput_kbps: f64,
    skipped_in_window: bool,
    /// Mayor y menor retraso «de red» (sin el tiempo de envío del frame) en
    /// la ventana actual.
    max_excess: Duration,
    min_excess: Duration,
    /// Mínimos de las últimas ventanas: la base sin cola.
    base_history: VecDeque<Duration>,
    /// Ventanas seguidas con cola alta (para no bajar por un solo pico).
    high_windows: u32,
}

impl Flow {
    /// Edad máxima del frame más antiguo sin confirmar antes de saltar frames.
    const MAX_DELAY: Duration = Duration::from_millis(300);
    /// Cola por encima: bajar el bitrate. Por debajo de la mitad: subirlo.
    const TARGET_QUEUE: Duration = Duration::from_millis(60);
    /// Ventanas de 500 ms que recuerda la base (10 s).
    const BASE_WINDOWS: usize = 20;
    /// Sin ningún ack en este tiempo el visor está muerto (cambió de red,
    /// se durmió): se suelta, para que no frene el bitrate de los demás.
    const DEAD_AFTER: Duration = Duration::from_secs(4);

    fn new(rate: ClientRate) -> Self {
        let max_kbps = rate.max_kbps();
        Self {
            rate,
            max_kbps,
            inflight: VecDeque::new(),
            inflight_bytes: 0,
            acks_seen: false,
            last_ack: Instant::now(),
            cap_kbps: max_kbps,
            delivered: 0,
            window: Instant::now(),
            goodput_kbps: 0.0,
            skipped_in_window: false,
            max_excess: Duration::ZERO,
            min_excess: Duration::MAX,
            base_history: VecDeque::new(),
            high_windows: 0,
        }
    }

    fn on_send(&mut self, pts: u64, bytes: usize) {
        self.inflight.push_back((pts, bytes, Instant::now()));
        self.inflight_bytes += bytes;
    }

    /// Lo que tarda un frame de `bytes` en salir a la velocidad máxima. Con
    /// el límite actual no: si está bajo, cualquier frame «tardaría» más de lo
    /// que tardó, la base quedaría en 0 y el retraso fijo del camino (≈70 ms
    /// por WiFi) se contaría como cola para siempre.
    fn send_time(&self, bytes: usize) -> Duration {
        let kbps = self.max_kbps.max(crate::encoder::MIN_KBPS) as f64;
        Duration::from_secs_f64(bytes as f64 * 8.0 / (kbps * 1000.0))
    }

    fn on_ack(&mut self, pts: u64) {
        self.acks_seen = true;
        self.last_ack = Instant::now();
        while let Some(&(p, bytes, _)) = self.inflight.front() {
            if p > pts {
                break;
            }
            if let Some((_, _, sent)) = self.inflight.pop_front() {
                let excess = sent.elapsed().saturating_sub(self.send_time(bytes));
                self.max_excess = self.max_excess.max(excess);
                self.min_excess = self.min_excess.min(excess);
            }
            self.inflight_bytes -= bytes;
            self.delivered += bytes;
        }
    }

    /// Bytes que caben en vuelo: lo que el enlace entrega en MAX_DELAY.
    fn budget(&self) -> usize {
        let kbps = self.cap_kbps.max(crate::encoder::MIN_KBPS) as f64;
        ((kbps * 1000.0 / 8.0 * Self::MAX_DELAY.as_secs_f64()) as usize).max(96 * 1024)
    }

    fn congested(&self) -> bool {
        self.acks_seen
            && (self.inflight_bytes > self.budget()
                || self.inflight.front().is_some_and(|f| f.2.elapsed() > Self::MAX_DELAY))
    }

    fn dead(&self) -> bool {
        self.acks_seen && !self.inflight.is_empty() && self.last_ack.elapsed() > Self::DEAD_AFTER
    }

    fn drained(&self) -> bool {
        !self.acks_seen || self.inflight_bytes < self.budget() / 2
    }

    /// Salto de frames = congestión fuerte: bajar a lo que de verdad se
    /// entrega (si se midió) y como mucho al 75 %.
    fn on_skip(&mut self) {
        if self.skipped_in_window {
            return; // una reducción por ventana
        }
        self.skipped_in_window = true;
        let cap = self.cap_kbps as f64;
        let new = (self.goodput_kbps * 0.85).max(cap * 0.6).min(cap * 0.75);
        self.set_cap(new as u32);
    }

    /// Cada 500 ms: medir lo entregado y ajustar según la cola.
    fn tick(&mut self) {
        let dt = self.window.elapsed().as_secs_f64();
        if dt < 0.5 {
            return;
        }
        // El máximo sigue a la resolución y los fps del codificador.
        let max = self.rate.max_kbps();
        if max != self.max_kbps {
            if self.cap_kbps >= self.max_kbps {
                self.cap_kbps = max; // estaba al tope: sigue al tope
            }
            self.max_kbps = max;
            self.set_cap(self.cap_kbps);
        }
        let measured = self.delivered as f64 * 8.0 / dt / 1000.0;
        self.goodput_kbps = if self.goodput_kbps == 0.0 {
            measured
        } else {
            0.6 * self.goodput_kbps + 0.4 * measured
        };
        if self.min_excess != Duration::MAX {
            self.base_history.push_back(self.min_excess);
            if self.base_history.len() > Self::BASE_WINDOWS {
                self.base_history.pop_front();
            }
        }
        let base = self.base_history.iter().min().copied().unwrap_or_default();
        let queue = self.max_excess.saturating_sub(base);
        // Enviando menos de un tercio del límite el enlace no está lleno:
        // un retraso alto ahí es la WiFi despertando, no cola.
        let app_limited = measured < self.cap_kbps as f64 / 3.0;
        if self.acks_seen && !self.skipped_in_window {
            if queue > Self::TARGET_QUEUE && !app_limited {
                self.high_windows += 1;
                if self.high_windows >= 2 {
                    self.set_cap(self.cap_kbps * 85 / 100);
                }
            } else {
                self.high_windows = 0;
                if queue < Self::TARGET_QUEUE / 2 && self.cap_kbps < self.max_kbps {
                    // Sin carga se vuelve rápido a la calidad máxima.
                    let step = if app_limited { self.cap_kbps / 4 } else { self.cap_kbps / 10 };
                    self.set_cap(self.cap_kbps + step.max(250));
                }
            }
        }
        tracing::debug!(
            "visor: entregado {measured:.0} kbit/s, límite {} kbit/s, cola {:?} (base {:?}), en vuelo {} KB",
            self.cap_kbps,
            queue,
            base,
            self.inflight_bytes / 1024
        );
        self.delivered = 0;
        self.max_excess = Duration::ZERO;
        self.min_excess = Duration::MAX;
        self.window = Instant::now();
        self.skipped_in_window = false;
    }

    fn set_cap(&mut self, kbps: u32) {
        let kbps = kbps.clamp(crate::encoder::MIN_KBPS, self.max_kbps);
        if kbps != self.cap_kbps {
            tracing::debug!("visor: límite {kbps} kbit/s (entregado {:.0})", self.goodput_kbps);
        }
        self.cap_kbps = kbps;
        self.rate.set(kbps);
    }
}

async fn ws_input(
    ws: WebSocketUpgrade,
    State(s): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<ViewerQuery>,
) -> Response {
    if !q.wants_extra() && let Some(r) = in_control() {
        return r;
    }
    ws.on_upgrade(move |mut socket| async move {
        let mut seat = None;
        if q.seat.is_some() {
            let Ok(claimed) = q.claim(&s, peer, &mut socket).await else { return };
            seat = claimed;
            let _ = socket.send(Message::Text(json!({ "type": "seated" }).to_string().into())).await;
        }
        let mut owners = s.viewers.watch();
        let mut heartbeat = Heartbeat::new();
        loop {
            tokio::select! {
                _ = crate::mode::wait_for(crate::mode::Mode::Control) => break,
                _ = heartbeat.tick() => {
                    if heartbeat.dead() || socket.send(Message::Ping(Default::default())).await.is_err() {
                        tracing::info!("visor de entrada sin responder: se suelta el monitor");
                        break;
                    }
                }
                by = lost_seat(&mut owners, seat.as_ref()) => {
                    if let Some(by) = by {
                        tracing::info!("el monitor pasa a {by}");
                        let _ = socket.send(notice("replaced", &by, s.extras.supported())).await;
                    }
                    break;
                }
                msg = socket.recv() => match heartbeat.seen(msg) {
                    Some(Ok(Message::Text(t))) => on_input(&s, q.client.as_deref(), &t),
                    Some(Ok(_)) => {}
                    _ => break,
                },
            }
        }
        if let Some(seat) = seat {
            s.viewers.release(seat.session);
        }
    })
}

fn on_input(s: &AppState, client: Option<&str>, text: &str) {
    if !s.viewers.may_control(client) {
        return;
    }
    if let Ok(Resize { w, h, hz }) = serde_json::from_str::<Resize>(text) {
        request_size(s, w, h);
        if let Some(hz) = hz {
            request_fps(s, hz);
        }
        return;
    }
    match serde_json::from_str::<InputEvent>(text) {
        Ok(ev) => {
            let _ = s.input.send(ev);
        }
        Err(e) => tracing::debug!("evento de entrada inválido {text}: {e}"),
    }
}

/// `{"t":"resize","w":…,"h":…}`: el visor pide un monitor de ese tamaño (su
/// pantalla en píxeles físicos × la escala de rendimiento elegida).
#[derive(serde::Deserialize)]
#[serde(tag = "t", rename = "resize")]
struct Resize {
    w: u32,
    h: u32,
    /// Frecuencia de la pantalla del visor, medida con requestAnimationFrame.
    #[serde(default)]
    hz: Option<f64>,
}

/// Frecuencias habituales de pantallas: la medida (con ruido) se lleva a la
/// más cercana, para no recrear el codificador por 59 vs. 60.
const REFRESH_RATES: [u32; 7] = [30, 48, 60, 75, 90, 120, 144];

fn request_fps(s: &AppState, hz: f64) {
    let Some(max) = s.auto_fps else { return };
    if !hz.is_finite() || hz <= 0.0 {
        return;
    }
    let near = REFRESH_RATES
        .iter()
        .copied()
        .min_by(|a, b| (*a as f64 - hz).abs().total_cmp(&(*b as f64 - hz).abs()))
        .unwrap_or(60);
    let fps = near.min(max);
    // Cambiar de frecuencia recrea el codificador (un keyframe): como mucho
    // cada 2 s, aunque un visor mande medidas que bailan. Lo que llega antes
    // no se pierde: se aplica la última petición al vencer el plazo.
    let mut p = FPS_PACING.lock().unwrap_or_else(|e| e.into_inner());
    let wait = p.last.map_or(Duration::ZERO, |t| Duration::from_secs(2).saturating_sub(t.elapsed()));
    if wait.is_zero() {
        p.queued = None;
        apply_fps(&mut p, &s.capture, fps);
        return;
    }
    if p.queued.replace(fps).is_none() {
        let capture = s.capture.clone();
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let mut p = FPS_PACING.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(fps) = p.queued.take() {
                apply_fps(&mut p, &capture, fps);
            }
        });
    }
}

struct FpsPacing {
    /// Último cambio aplicado.
    last: Option<Instant>,
    /// Petición esperando a que pase el plazo.
    queued: Option<u32>,
}

static FPS_PACING: std::sync::Mutex<FpsPacing> = std::sync::Mutex::new(FpsPacing { last: None, queued: None });

fn apply_fps(p: &mut FpsPacing, capture: &Capture, fps: u32) {
    if capture.fps.load(std::sync::atomic::Ordering::Relaxed) != fps {
        p.last = Some(Instant::now());
        tracing::info!("el visor pide {fps} fps (su pantalla o lo que decodifica)");
        capture.set_fps(fps);
    }
}

/// Límites de NVENC H.264 y un mínimo usable.
const MAX_SIDE: u32 = 4096;
const MIN_SIDE: u32 = 320;

fn request_size(s: &AppState, w: u32, h: u32) {
    if !s.auto_size {
        tracing::debug!("resolución fija: se ignora la petición {w}x{h}");
        return;
    }
    // Escalar (manteniendo la proporción) si excede el máximo; tamaños pares.
    let k = (MAX_SIDE as f64 / w.max(h) as f64).min(1.0);
    let even = |v: f64| ((v as u32).clamp(MIN_SIDE, MAX_SIDE)) & !1;
    let (w, h) = (even(w as f64 * k), even(h as f64 * k));
    if s.capture.geometry.get() != (w, h) {
        let (display, capture) = (s.display.clone(), s.capture.clone());
        tokio::spawn(async move { display.resize(w, h, &capture).await });
    }
}

