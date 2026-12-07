//! Captura del monitor virtual a través de PipeWire.
//!
//! Corre en su propio hilo (los objetos de PipeWire no son `Send`). Cada búfer
//! recibido (memoria compartida, BGRx/RGBx) se copia empaquetado (sin padding)
//! a un [`FrameSlot`] que sólo guarda el frame más reciente: si el codificador
//! va atrasado, los frames viejos se descartan en lugar de acumular latencia.
//! La conversión de color la hace cada codificador (GPU en NVENC).

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use bytes::Bytes;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use pipewire as pw;
use pw::spa;
use pw::spa::param::video::VideoFormat;
use pw::spa::pod::Pod;

/// El compositor manda el cursor aparte (metadatos de PipeWire) y la captura
/// lo dibuja en cada frame. Lo activa el backend de KDE: KWin 6.8 no incrusta
/// el cursor en el stream de un monitor virtual aunque se le pida.
static CURSOR_META: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn draw_cursor_from_metadata() {
    CURSOR_META.store(true, Ordering::Relaxed);
}

/// Tamaño lógico del monitor (ancho << 32 | alto). KWin da la posición del
/// cursor en esas coordenadas aunque el frame tenga otro tamaño (no cambia
/// el del stream al cambiar el modo del monitor: lo escala).
static CURSOR_SPACE: AtomicU64 = AtomicU64::new(0);

pub fn set_cursor_space(w: u32, h: u32) {
    CURSOR_SPACE.store((w as u64) << 32 | h as u64, Ordering::Relaxed);
}

/// `spa_meta_cursor`, para leerlo con `Buffer::find_meta`.
#[repr(transparent)]
struct MetaCursor(spa::sys::spa_meta_cursor);

impl spa::buffer::meta::Metadata for MetaCursor {
    const META_TYPE: u32 = spa::sys::SPA_META_Cursor;
}

/// Lo que se sabe del cursor: su imagen (RGBA) se manda sólo cuando cambia.
#[derive(Default)]
struct CursorState {
    /// Posición en el frame (ya restado el punto activo), si está en este monitor.
    at: Option<(i32, i32)>,
    hotspot: (i32, i32),
    /// Ancho, alto y píxeles RGBA sin premultiplicar.
    image: Option<(usize, usize, Vec<u8>)>,
    /// Último frame sin cursor, para redibujar cuando sólo se mueve el cursor.
    last: Option<(usize, usize, PixelOrder, Bytes)>,
}

/// Bytes que KWin reserva para el cursor (hasta 256×256 RGBA).
const CURSOR_META_SIZE: i32 =
    (std::mem::size_of::<spa::sys::spa_meta_cursor>() + std::mem::size_of::<spa::sys::spa_meta_bitmap>() + 256 * 256 * 4) as i32;

fn cursor_meta_param() -> Option<Vec<u8>> {
    use pw::spa::pod::{Object, Property, PropertyFlags, Value};
    let obj = Object {
        type_: spa::sys::SPA_TYPE_OBJECT_ParamMeta,
        id: spa::sys::SPA_PARAM_Meta,
        properties: vec![
            Property { key: spa::sys::SPA_PARAM_META_type, flags: PropertyFlags::empty(), value: Value::Id(spa::utils::Id(spa::sys::SPA_META_Cursor)) },
            Property { key: spa::sys::SPA_PARAM_META_size, flags: PropertyFlags::empty(), value: Value::Int(CURSOR_META_SIZE) },
        ],
    };
    pw::spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .ok()
        .map(|(c, _)| c.into_inner())
}

impl CursorState {
    /// Lee los metadatos del búfer. Devuelve si algo cambió.
    fn update(&mut self, meta: &MetaCursor) -> bool {
        let m = &meta.0;
        if m.id == 0 {
            return self.at.take().is_some();
        }
        let before = (self.at, self.hotspot);
        self.hotspot = (m.hotspot.x, m.hotspot.y);
        self.at = Some((m.position.x - m.hotspot.x, m.position.y - m.hotspot.y));
        let mut changed = before != (self.at, self.hotspot);
        if changed && std::env::var_os("ENCAJE_DEBUG_CURSOR").is_some() {
            tracing::info!("cursor: pos {:?} hotspot {:?} bitmap_offset {}", (m.position.x, m.position.y), self.hotspot, m.bitmap_offset);
        }
        let cursor_size = std::mem::size_of::<spa::sys::spa_meta_cursor>() as u32;
        if m.bitmap_offset >= cursor_size {
            // SAFETY: KWin escribe el bitmap dentro del bloque de metadatos que
            // reservamos (CURSOR_META_SIZE), a `bitmap_offset` del cursor.
            unsafe {
                let base = (m as *const spa::sys::spa_meta_cursor).cast::<u8>();
                let bmp = &*(base.add(m.bitmap_offset as usize).cast::<spa::sys::spa_meta_bitmap>());
                let (w, h) = (bmp.size.width as usize, bmp.size.height as usize);
                let bmp_size = std::mem::size_of::<spa::sys::spa_meta_bitmap>() as u32;
                let rgba = bmp.format == spa::sys::SPA_VIDEO_FORMAT_RGBA;
                let bgra = bmp.format == spa::sys::SPA_VIDEO_FORMAT_BGRA;
                let stride = bmp.stride.max(0) as usize;
                if (rgba || bgra) && bmp.offset >= bmp_size && w > 0 && h > 0 && w <= 256 && h <= 256 && stride >= w * 4
                    && m.bitmap_offset as usize + bmp.offset as usize + stride * h <= CURSOR_META_SIZE as usize
                {
                    let px = (bmp as *const spa::sys::spa_meta_bitmap).cast::<u8>().add(bmp.offset as usize);
                    let mut out = Vec::with_capacity(w * h * 4);
                    for y in 0..h {
                        let row = std::slice::from_raw_parts(px.add(y * stride), w * 4);
                        if bgra {
                            for p in row.chunks_exact(4) {
                                out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
                            }
                        } else {
                            out.extend_from_slice(row);
                        }
                    }
                    self.image = Some((w, h, out));
                    changed = true;
                } else if bmp.format != 0 && bmp.offset == 0 {
                    // Cursor invisible (p. ej. una app lo escondió).
                    self.image = None;
                    changed = true;
                }
            }
        }
        changed
    }

    /// El frame con el cursor encima (copia), o el mismo si no hay cursor.
    fn compose(&self, w: usize, h: usize, order: PixelOrder, data: &Bytes) -> Bytes {
        let (Some((px, py)), Some((iw, ih, img))) = (self.at, self.image.as_ref()) else { return data.clone() };
        let space = CURSOR_SPACE.load(Ordering::Relaxed);
        let (sw, sh) = ((space >> 32) as i64, (space & 0xffff_ffff) as i64);
        let (cx, cy) = if sw > 0 && sh > 0 {
            let (hx, hy) = (self.hotspot.0 as i64, self.hotspot.1 as i64);
            (
                (((px as i64 + hx) * w as i64 / sw) - hx) as i32,
                (((py as i64 + hy) * h as i64 / sh) - hy) as i32,
            )
        } else {
            (px, py)
        };
        if cx >= w as i32 || cy >= h as i32 || cx + *iw as i32 <= 0 || cy + *ih as i32 <= 0 {
            return data.clone();
        }
        let mut out = data.to_vec();
        let (ri, gi, bi) = order.rgb_indices();
        for y in 0..*ih {
            let fy = cy + y as i32;
            if fy < 0 || fy >= h as i32 {
                continue;
            }
            for x in 0..*iw {
                let fx = cx + x as i32;
                if fx < 0 || fx >= w as i32 {
                    continue;
                }
                let s = &img[(y * iw + x) * 4..(y * iw + x) * 4 + 4];
                let a = s[3] as u32;
                if a == 0 {
                    continue;
                }
                let d = (fy as usize * w + fx as usize) * 4;
                // KWin pinta el bitmap con QPainter sobre RGBA8888 (no premultiplicado).
                for (c, i) in [(s[0], ri), (s[1], gi), (s[2], bi)] {
                    let dst = out[d + i] as u32;
                    out[d + i] = ((c as u32 * a + dst * (255 - a)) / 255) as u8;
                }
            }
        }
        out.into()
    }
}

/// Frames recibidos de PipeWire (para estadísticas).
pub static CAPTURED: AtomicU64 = AtomicU64::new(0);
/// De ese tiempo, lo que se esperó a que el compositor terminara de dibujar
/// el búfer (el resto es la copia en sí), en microsegundos.
pub static SYNC_US: AtomicU64 = AtomicU64::new(0);
/// Tiempo acumulado copiando búferes de PipeWire, en microsegundos.
pub static COPY_US: AtomicU64 = AtomicU64::new(0);

/// Orden de canales de un píxel de 32 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelOrder {
    Bgrx,
    Rgbx,
}

impl PixelOrder {
    /// Índices (r, g, b) dentro del píxel.
    pub fn rgb_indices(self) -> (usize, usize, usize) {
        match self {
            PixelOrder::Bgrx => (2, 1, 0),
            PixelOrder::Rgbx => (0, 1, 2),
        }
    }

    pub fn gst_format(self) -> &'static str {
        match self {
            PixelOrder::Bgrx => "BGRx",
            PixelOrder::Rgbx => "RGBx",
        }
    }
}

/// Frame de 32 bits por píxel, filas contiguas (stride = width * 4).
pub struct RawFrame {
    pub width: usize,
    pub height: usize,
    pub order: PixelOrder,
    /// `Bytes`: el codificador de GStreamer lo toma sin copiar los ~10 MB.
    pub data: Bytes,
    pub captured: Instant,
}

/// Frame en formato I420 (planos Y, U y V contiguos, sin padding).
pub struct YuvFrame {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

impl YuvFrame {
    pub fn planes(&self) -> (&[u8], &[u8], &[u8]) {
        let y = self.width * self.height;
        let c = y / 4;
        (
            &self.data[..y],
            &self.data[y..y + c],
            &self.data[y + c..y + 2 * c],
        )
    }
}

/// Buzón de un solo elemento: el productor sobrescribe, el consumidor espera.
#[derive(Default)]
pub struct FrameSlot {
    frame: Mutex<Option<RawFrame>>,
    ready: Condvar,
}

impl FrameSlot {
    pub fn put(&self, f: RawFrame) {
        *self.frame.lock().unwrap() = Some(f);
        self.ready.notify_one();
    }

    pub fn take_timeout(&self, timeout: Duration) -> Option<RawFrame> {
        let guard = self.frame.lock().unwrap();
        let (mut guard, _) = self
            .ready
            .wait_timeout_while(guard, timeout, |f| f.is_none())
            .unwrap();
        guard.take()
    }
}

/// Tamaño actual del monitor virtual (el negociado con Mutter). Lo leen la
/// inyección de entrada y `/info`.
#[derive(Default)]
pub struct Geometry {
    width: AtomicU32,
    height: AtomicU32,
}

impl Geometry {
    pub fn get(&self) -> (u32, u32) {
        (self.width.load(Ordering::Relaxed), self.height.load(Ordering::Relaxed))
    }

    fn set(&self, w: u32, h: u32) {
        self.width.store(w, Ordering::Relaxed);
        self.height.store(h, Ordering::Relaxed);
    }
}

/// Cambios de formato pedidos desde fuera del hilo de captura.
#[derive(Clone, Copy, Debug)]
enum Renegotiate {
    Size(u32, u32),
    Fps(u32),
}

#[derive(Clone)]
enum Control {
    PipeWire(pw::channel::Sender<Renegotiate>),
    /// Fuente sintética (`--fuente-prueba`): basta con cambiar `geometry`/`fps`.
    Test,
}

/// Permite pedir otra resolución o frecuencia desde fuera del hilo de PipeWire.
#[derive(Clone)]
pub struct Capture {
    ctl: Control,
    pub geometry: Arc<Geometry>,
    /// Frecuencia máxima pedida al compositor; la lee también el codificador.
    pub fps: Arc<AtomicU32>,
}

impl Capture {
    /// Renegocia el formato con el nuevo tamaño; Mutter cambia el modo del
    /// monitor virtual en caliente (como hace gnome-remote-desktop).
    pub fn resize(&self, width: u32, height: u32) {
        match &self.ctl {
            Control::PipeWire(tx) => {
                let _ = tx.send(Renegotiate::Size(width, height));
            }
            Control::Test => self.geometry.set(width, height),
        }
    }

    /// Cambia la frecuencia máxima (p. ej. a los 90 Hz de la tablet). Mutter
    /// crea el monitor virtual con la frecuencia máxima del formato.
    pub fn set_fps(&self, fps: u32) {
        if self.fps.swap(fps, Ordering::Relaxed) == fps {
            return;
        }
        if let Control::PipeWire(tx) = &self.ctl {
            let _ = tx.send(Renegotiate::Fps(fps));
        }
    }
}

struct StreamState {
    format: spa::param::video::VideoInfoRaw,
    slot: Arc<FrameSlot>,
    geometry: Arc<Geometry>,
    /// Búferes DMA-BUF mapeados (PipeWire sólo mapea los de memoria compartida).
    dmabufs: DmaBufMaps,
    /// Frames seguidos en que no se pudo mapear el DMA-BUF.
    map_failures: u32,
    cursor: CursorState,
}

/// Fallos seguidos de mmap tolerados antes de renunciar al DMA-BUF. Un EAGAIN
/// suelto (Mutter rehaciendo los búferes) no basta: la memoria compartida
/// pierde memoria en Mutter 50, así que sólo se pasa a ella si no hay otra.
const MAX_MAP_FAILURES: u32 = 30;

/// Mapeos de los DMA-BUF del compositor, por descriptor. Se rehacen al
/// renegociar el formato (los búferes cambian).
#[derive(Default)]
struct DmaBufMaps(std::collections::HashMap<i32, (*mut libc::c_void, usize)>);

impl DmaBufMaps {
    fn get(&mut self, fd: i32, len: usize) -> std::io::Result<&[u8]> {
        if !self.0.get(&fd).is_some_and(|&(_, l)| l == len) {
            self.remove(fd);
            let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, fd, 0) };
            if ptr == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error());
            }
            self.0.insert(fd, (ptr, len));
        }
        let &(ptr, len) = &self.0[&fd];
        Ok(unsafe { std::slice::from_raw_parts(ptr as *const u8, len) })
    }

    fn remove(&mut self, fd: i32) {
        if let Some((ptr, len)) = self.0.remove(&fd) {
            unsafe { libc::munmap(ptr, len) };
        }
    }

    fn clear(&mut self) {
        for fd in self.0.keys().copied().collect::<Vec<_>>() {
            self.remove(fd);
        }
    }
}

impl Drop for DmaBufMaps {
    fn drop(&mut self) {
        self.clear();
    }
}

/// DMA_BUF_IOCTL_SYNC (linux/dma-buf.h): coherencia de la lectura desde la CPU.
fn dmabuf_sync(fd: i32, end: bool) {
    const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;
    const READ: u64 = 1;
    const END: u64 = 4;
    let flags: u64 = READ | if end { END } else { 0 };
    unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC, &flags) };
}

/// Lanza el hilo de captura conectado al nodo `node_id`. Si el flujo falla
/// (p. ej. Mutter cerró la sesión) termina el proceso, salvo con
/// `exit_on_error = false`, para quien vigila `VirtualDisplay::closed`.
///
/// Con `follow = false` se pide exactamente `width`x`height` y el compositor
/// pone el monitor a ese tamaño (Mutter). Con `follow = true` se acepta el
/// tamaño que ofrezca, que sigue al modo del monitor (KWin).
pub fn spawn(node_id: u32, width: u32, height: u32, fps: u32, follow: bool, slot: Arc<FrameSlot>, exit_on_error: bool) -> Capture {
    let (resize_tx, resize_rx) = pw::channel::channel();
    let geometry = Arc::new(Geometry::default());
    geometry.set(width, height);
    let geo = geometry.clone();
    let fps_target = Arc::new(AtomicU32::new(fps));
    std::thread::Builder::new()
        .name("pipewire-capture".into())
        .spawn(move || {
            if let Err(e) = run(node_id, (width, height), fps, follow, slot, geo, resize_rx) {
                if exit_on_error {
                    tracing::error!("captura PipeWire terminó con error: {e:#}");
                    std::process::exit(1);
                }
                tracing::debug!("captura PipeWire terminó: {e:#}");
            }
        })
        .expect("no se pudo crear el hilo de captura");
    Capture { ctl: Control::PipeWire(resize_tx), geometry, fps: fps_target }
}

/// Fuente sintética para pruebas sin escritorio (`--fuente-prueba`): una
/// imagen con una banda que se mueve, al ritmo pedido y del tamaño de
/// `geometry` (que siguen las peticiones de los visores). Cuesta lo mismo que
/// la copia de un frame real de PipeWire.
pub fn spawn_test(width: u32, height: u32, fps: u32, slot: Arc<FrameSlot>) -> Capture {
    let geometry = Arc::new(Geometry::default());
    geometry.set(width, height);
    let fps_target = Arc::new(AtomicU32::new(fps));
    let (geo, rate) = (geometry.clone(), fps_target.clone());
    std::thread::Builder::new()
        .name("test-source".into())
        .spawn(move || {
            let mut base: Vec<u8> = Vec::new();
            let mut size = (0, 0);
            let mut next = Instant::now();
            for n in 0u64.. {
                let (w, h) = geo.get();
                let (w, h) = (w as usize & !1, h as usize & !1);
                if size != (w, h) {
                    // Fondo con degradado: comprime como un escritorio, no como ruido.
                    base = (0..w * h).flat_map(|i| {
                        let (x, y) = (i % w, i / w);
                        [(x * 255 / w.max(1)) as u8, (y * 255 / h.max(1)) as u8, 96, 255]
                    }).collect();
                    size = (w, h);
                }
                let start = Instant::now();
                let mut data = base.clone();
                let bar = (n as usize * 8) % w.max(1);
                for y in 0..h {
                    let row = &mut data[y * w * 4..(y + 1) * w * 4];
                    for x in bar..(bar + 48).min(w) {
                        row[x * 4..x * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
                    }
                }
                CAPTURED.fetch_add(1, Ordering::Relaxed);
                COPY_US.fetch_add(start.elapsed().as_micros() as u64, Ordering::Relaxed);
                slot.put(RawFrame { width: w, height: h, order: PixelOrder::Bgrx, data: data.into(), captured: Instant::now() });
                next += Duration::from_secs_f64(1.0 / rate.load(Ordering::Relaxed).max(1) as f64);
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                } else {
                    next = now;
                }
            }
        })
        .expect("no se pudo crear la fuente de prueba");
    Capture { ctl: Control::Test, geometry, fps: fps_target }
}

fn run(
    node_id: u32,
    (width, height): (u32, u32),
    fps: u32,
    follow: bool,
    slot: Arc<FrameSlot>,
    geometry: Arc<Geometry>,
    resize_rx: pw::channel::Receiver<Renegotiate>,
) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;

    let stream = pw::stream::StreamRc::new(
        core,
        "encaje-capture",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let neg = std::rc::Rc::new(Negotiation {
        current: std::cell::Cell::new((width, height, fps)),
        follow,
        dmabuf: std::cell::Cell::new(std::env::var_os("ENCAJE_SHM").is_none()),
    });
    let state = StreamState { format: Default::default(), slot, geometry, dmabufs: DmaBufMaps::default(), map_failures: 0, cursor: CursorState::default() };
    let neg_process = neg.clone();

    // Si Mutter cierra la sesión el flujo se desconecta: terminar el hilo.
    let quit = mainloop.clone();
    let _listener = stream
        .add_local_listener_with_user_data(state)
        .state_changed(move |_, _, old, new| {
            tracing::info!("PipeWire: {old:?} -> {new:?}");
            if matches!(new, pw::stream::StreamState::Error(_) | pw::stream::StreamState::Unconnected) {
                quit.quit();
            }
        })
        .param_changed(|stream, state, id, param| {
            let Some(param) = param else { return };
            if id != pw::spa::param::ParamType::Format.as_raw() {
                return;
            }
            state.dmabufs.clear();
            if CURSOR_META.load(Ordering::Relaxed)
                && let Some(meta) = cursor_meta_param()
                && let Some(pod) = Pod::from_bytes(&meta)
            {
                if let Err(e) = stream.update_params(&mut [pod]) {
                    tracing::warn!("no se pudo pedir el cursor como metadatos: {e}");
                }
            }
            if state.format.parse(param).is_ok() {
                let s = state.format.size();
                state.geometry.set(s.width, s.height);
                tracing::info!(
                    "formato negociado: {:?} {}x{} @ {}/{}",
                    state.format.format(),
                    s.width,
                    s.height,
                    state.format.framerate().num,
                    state.format.framerate().denom
                );
            }
        })
        .process(move |stream, state| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let cursor_moved = buffer.find_meta::<MetaCursor>().is_some_and(|m| state.cursor.update(m));
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let (offset, size, stride, corrupted) = {
                let c = d.chunk();
                (c.offset() as usize, c.size() as usize, c.stride(), (c.as_raw().flags as u32) & spa::sys::SPA_CHUNK_FLAG_CORRUPTED != 0)
            };
            static LOGGED: std::sync::Once = std::sync::Once::new();
            LOGGED.call_once(|| tracing::info!("búferes de captura: {:?} (tamaño {} B)", d.type_(), size));
            if size == 0 || corrupted {
                // Sin imagen nueva: sólo se movió el cursor (o nada). Se
                // redibuja el último frame con el cursor en su nuevo lugar.
                if cursor_moved && let Some((w, h, order, data)) = &state.cursor.last {
                    let data = state.cursor.compose(*w, *h, *order, data);
                    state.slot.put(RawFrame { width: *w, height: *h, order: *order, data, captured: Instant::now() });
                }
                return;
            }
            let dmabuf = (d.type_() == spa::buffer::DataType::DmaBuf).then(|| d.fd() as i32);
            let maxsize = d.as_raw().maxsize as usize;
            let mapped;
            let bytes: &[u8] = match (d.data(), dmabuf) {
                (Some(b), _) => b,
                (None, Some(fd)) => match state.dmabufs.get(fd, maxsize) {
                    Ok(b) => {
                        state.map_failures = 0;
                        mapped = b;
                        mapped
                    }
                    Err(e) => {
                        state.map_failures += 1;
                        let transient = matches!(e.raw_os_error(), Some(libc::EAGAIN | libc::EINTR | libc::ENOMEM));
                        if transient && state.map_failures < MAX_MAP_FAILURES {
                            tracing::debug!("mmap del DMA-BUF falló ({e}), se reintenta en el próximo frame");
                            return;
                        }
                        if neg_process.dmabuf.replace(false) {
                            tracing::warn!(
                                "no se puede leer el DMA-BUF del compositor (fd {fd}, {maxsize} B: {e}); se pasa a memoria compartida"
                            );
                            if let Err(e) = neg_process.offer(stream) {
                                tracing::warn!("no se pudo renegociar la captura: {e}");
                            }
                        }
                        return;
                    }
                },
                (None, None) => return,
            };
            let s = state.format.size();
            let (w, h) = (s.width as usize & !1, s.height as usize & !1);
            let stride = if stride > 0 { stride as usize } else { s.width as usize * 4 };
            let end = (offset + size).min(bytes.len());
            if w == 0 || h == 0 || end < offset + stride * (h - 1) + w * 4 {
                return;
            }
            let Some(order) = channel_order(state.format.format()) else { return };
            let captured = Instant::now();
            let src = &bytes[offset..end];
            let row = w * 4;
            if let Some(fd) = dmabuf {
                dmabuf_sync(fd, false);
            }
            SYNC_US.fetch_add(captured.elapsed().as_micros() as u64, Ordering::Relaxed);
            let data = if stride == row {
                Bytes::copy_from_slice(&src[..row * h])
            } else {
                let mut v = Vec::with_capacity(row * h);
                for y in 0..h {
                    v.extend_from_slice(&src[y * stride..y * stride + row]);
                }
                v.into()
            };
            if let Some(fd) = dmabuf {
                dmabuf_sync(fd, true);
            }
            CAPTURED.fetch_add(1, Ordering::Relaxed);
            COPY_US.fetch_add(captured.elapsed().as_micros() as u64, Ordering::Relaxed);
            let data = if CURSOR_META.load(Ordering::Relaxed) {
                let composed = state.cursor.compose(w, h, order, &data);
                state.cursor.last = Some((w, h, order, data));
                composed
            } else {
                data
            };
            state.slot.put(RawFrame { width: w, height: h, order, data, captured });
        })
        .register()?;

    let formats = neg.formats()?;
    let mut params = formats
        .iter()
        .map(|f| Pod::from_bytes(f).ok_or_else(|| anyhow!("pod inválido")))
        .collect::<Result<Vec<_>>>()?;
    stream.connect(
        spa::utils::Direction::Input,
        Some(node_id),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;

    let resizer = stream.clone();
    let _resize = resize_rx.attach(mainloop.loop_(), move |msg| {
        let (mut w, mut h, mut fps) = neg.current.get();
        match msg {
            Renegotiate::Size(nw, nh) => {
                tracing::info!("cambiando el monitor virtual a {nw}x{nh}");
                (w, h) = (nw, nh);
            }
            Renegotiate::Fps(f) => {
                tracing::info!("cambiando la frecuencia del monitor virtual a {f} Hz");
                fps = f;
            }
        }
        neg.current.set((w, h, fps));
        if let Err(e) = neg.offer(&resizer) {
            tracing::warn!("no se pudo cambiar la resolución: {e}");
        }
    });

    mainloop.run();
    Ok(())
}

/// Lo que se pide al compositor; cambia al renegociar.
struct Negotiation {
    current: std::cell::Cell<(u32, u32, u32)>,
    follow: bool,
    /// Ofrecer DMA-BUF. Mutter 50 pierde un búfer por cada frame que entrega
    /// en memoria compartida (~8 MB a 1080p): con un fondo animado (Waywallen,
    /// Hidamari) o un vídeo en el monitor virtual son cientos de MB por
    /// segundo hasta colgar el equipo. Con DMA-BUF no pasa. Se vuelve a
    /// memoria compartida si no se puede mapear (o con ENCAJE_SHM=1).
    dmabuf: std::cell::Cell<bool>,
}

impl Negotiation {
    /// Los EnumFormat, por preferencia: DMA-BUF lineal y memoria compartida.
    fn formats(&self) -> Result<Vec<Vec<u8>>> {
        let (w, h, fps) = self.current.get();
        let mut v = Vec::new();
        if self.dmabuf.get() {
            v.push(video_format_pod(w, h, fps, self.follow, true)?);
        }
        v.push(video_format_pod(w, h, fps, self.follow, false)?);
        Ok(v)
    }

    fn offer(&self, stream: &pw::stream::Stream) -> std::result::Result<(), String> {
        let formats = self.formats().map_err(|e| e.to_string())?;
        let mut pods = formats
            .iter()
            .map(|f| Pod::from_bytes(f).ok_or("pod inválido"))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        stream.update_params(&mut pods).map_err(|e| e.to_string())
    }
}

/// EnumFormat: vídeo crudo de 32 bits. Con tamaño fijo Mutter lo usa como
/// resolución del monitor virtual; con `follow` se acepta cualquiera.
fn video_format_pod(width: u32, height: u32, fps: u32, follow: bool, dmabuf: bool) -> Result<Vec<u8>> {
    use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
    use pw::spa::utils::Rectangle;
    let size = if follow {
        pw::spa::pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle { width, height },
            Rectangle { width: 1, height: 1 },
            Rectangle { width: 8192, height: 8192 }
        )
    } else {
        pw::spa::pod::property!(FormatProperties::VideoSize, Rectangle, Rectangle { width, height })
    };
    // Como gnome-remote-desktop: frames a ritmo variable (sólo cuando hay
    // cambios) con un máximo explícito. Con `follow` también se acepta una
    // frecuencia fija del compositor (Niri ofrece la de su modo CVT, 59,932 Hz).
    use pw::spa::utils::Fraction;
    let rate = if follow {
        pw::spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 0, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction { num: 240, denom: 1 }
        )
    } else {
        pw::spa::pod::property!(FormatProperties::VideoFramerate, Fraction, Fraction { num: 0, denom: 1 })
    };
    let mut obj = pw::spa::pod::object!(
        pw::spa::utils::SpaTypes::ObjectParamFormat,
        pw::spa::param::ParamType::EnumFormat,
        pw::spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        pw::spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        pw::spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA,
        ),
        size,
        rate,
        pw::spa::pod::property!(
            FormatProperties::VideoMaxFramerate,
            Choice,
            Range,
            Fraction,
            pw::spa::utils::Fraction { num: fps, denom: 1 },
            pw::spa::utils::Fraction { num: 1, denom: 1 },
            pw::spa::utils::Fraction { num: fps, denom: 1 }
        ),
    );
    if dmabuf {
        // Sólo el modificador LINEAR: se puede leer desde la CPU tal cual.
        // MANDATORY | DONT_FIXATE (spa/pod/pod.h).
        obj.properties.push(pw::spa::pod::Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: pw::spa::pod::PropertyFlags::from_bits_retain(1 << 3 | 1 << 4),
            value: pw::spa::pod::Value::Choice(pw::spa::pod::ChoiceValue::Long(pw::spa::utils::Choice(
                pw::spa::utils::ChoiceFlags::empty(),
                pw::spa::utils::ChoiceEnum::Enum { default: 0, alternatives: vec![0] },
            ))),
        });
    }
    Ok(pw::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pw::spa::pod::Value::Object(obj),
    )?
    .0
    .into_inner())
}

fn channel_order(f: VideoFormat) -> Option<PixelOrder> {
    match f {
        VideoFormat::BGRx | VideoFormat::BGRA => Some(PixelOrder::Bgrx),
        VideoFormat::RGBx | VideoFormat::RGBA => Some(PixelOrder::Rgbx),
        _ => None,
    }
}

/// Conversión RGB → YUV 4:2:0 BT.601 rango limitado (lo que asumen los
/// decodificadores H.264 sin VUI). Se reparte por bandas entre varios hilos.
pub fn to_i420(frame: &RawFrame) -> YuvFrame {
    let (src, w, h) = (&frame.data[..], frame.width, frame.height);
    let stride = w * 4;
    let (ri, gi, bi) = frame.order.rgb_indices();
    let cw = w / 2;
    let mut data = vec![0u8; w * h + 2 * cw * (h / 2)];
    let (y_plane, uv) = data.split_at_mut(w * h);
    let (u_plane, v_plane) = uv.split_at_mut(cw * (h / 2));

    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    let pair_rows = h / 2;
    let rows_per_band = pair_rows.div_ceil(threads).max(1);

    std::thread::scope(|scope| {
        let y_bands = y_plane.chunks_mut(rows_per_band * 2 * w);
        let u_bands = u_plane.chunks_mut(rows_per_band * cw);
        let v_bands = v_plane.chunks_mut(rows_per_band * cw);
        for (band, ((yb, ub), vb)) in y_bands.zip(u_bands).zip(v_bands).enumerate() {
            scope.spawn(move || {
                let first_pair = band * rows_per_band;
                for (k, (urow, vrow)) in ub.chunks_mut(cw).zip(vb.chunks_mut(cw)).enumerate() {
                    let row = (first_pair + k) * 2;
                    let s0 = &src[row * stride..];
                    let s1 = &src[(row + 1) * stride..];
                    let (y0, y1) = yb[k * 2 * w..(k * 2 + 2) * w].split_at_mut(w);
                    for x in 0..cw {
                        let mut rs = 0i32;
                        let mut gs = 0i32;
                        let mut bs = 0i32;
                        for (srow, yrow) in [(s0, &mut *y0), (s1, &mut *y1)] {
                            for dx in 0..2 {
                                let p = &srow[(x * 2 + dx) * 4..];
                                let (r, g, b) = (p[ri] as i32, p[gi] as i32, p[bi] as i32);
                                yrow[x * 2 + dx] =
                                    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
                                rs += r;
                                gs += g;
                                bs += b;
                            }
                        }
                        let (r, g, b) = (rs >> 2, gs >> 2, bs >> 2);
                        urow[x] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                        vrow[x] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
                    }
                }
            });
        }
    });

    YuvFrame { width: w, height: h, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_and_black_convert_to_limited_range() {
        let (w, h) = (4, 4);
        let mut src = vec![255u8; w * h * 4];
        src[..w * 2 * 4].fill(0); // dos primeras filas negras
        let raw = RawFrame { width: w, height: h, order: PixelOrder::Bgrx, data: src.into(), captured: Instant::now() };
        let f = to_i420(&raw);
        let (y, u, v) = f.planes();
        assert_eq!(y[0], 16);
        assert_eq!(y[w * 3], 235);
        assert!(u.iter().chain(v).all(|&c| c == 128));
    }
}
