//! El ícono de Encaje en la bandeja (la zona de íconos de la barra), como
//! Discord o Cloudflare WARP. Un clic despliega el cuadro grande pegado al
//! ícono; otro clic lo cierra.
//!
//! Va por StatusNotifierItem (D-Bus), el estándar de KDE que también usan
//! GNOME (con la extensión AppIndicator, que traen Ubuntu, Zorin, Pop…),
//! Cinnamon, XFCE y otros. Si no hay bandeja, no pasa nada: se vuelve a
//! intentar de vez en cuando por si se activa después.
//!
//! El ícono se dibuja aquí, en blanco para la barra oscura: un monitor con
//! una tablet al lado. La tablet se pone turquesa con un aparato conectado y
//! el monitor también cuando está en uso (monitor o control).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedObjectPath};

const PATH: &str = "/StatusNotifierItem";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";

/// Lo que el ícono enseña.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Estado {
    pub conectado: bool,
    pub en_uso: bool,
}

struct Item {
    estado: Estado,
    on_click: Arc<dyn Fn(i32, i32) + Send + Sync>,
}

type Pixmap = (i32, i32, Vec<u8>);

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "encaje"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "Encaje"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        [22, 32, 44].into_iter().map(|n| pixmap(n, self.estado)).collect()
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        let sub = match (self.estado.conectado, self.estado.en_uso) {
            (_, true) => "En uso · clic para abrir",
            (true, false) => "Conectado · clic para abrir",
            (false, false) => "Clic para abrir",
        };
        (String::new(), Vec::new(), "Encaje".into(), sub.into())
    }
    /// Sin menú propio: así el clic llega como `Activate` y se abre el cuadro.
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        ObjectPath::from_static_str_unchecked("/NO_DBUSMENU").into()
    }

    fn activate(&self, x: i32, y: i32) {
        (self.on_click)(x, y);
    }
    fn secondary_activate(&self, x: i32, y: i32) {
        (self.on_click)(x, y);
    }
    fn context_menu(&self, x: i32, y: i32) {
        (self.on_click)(x, y);
    }
    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// Arranca la bandeja en su hilo. `estado` se consulta cada pocos segundos;
/// `on_click(x, y)` recibe dónde se tocó el ícono (0, 0 si no se sabe).
pub fn spawn(estado: Arc<Mutex<Estado>>, on_click: impl Fn(i32, i32) + Send + Sync + 'static) {
    let on_click: Arc<dyn Fn(i32, i32) + Send + Sync> = Arc::new(on_click);
    std::thread::Builder::new()
        .name("encaje-bandeja".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            rt.block_on(async move {
                if let Err(e) = serve(estado, on_click).await {
                    tracing::info!("sin ícono en la bandeja: {e}");
                }
            });
        })
        .ok();
}

async fn serve(estado: Arc<Mutex<Estado>>, on_click: Arc<dyn Fn(i32, i32) + Send + Sync>) -> zbus::Result<()> {
    let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    let now = *estado.lock().unwrap();
    let conn = zbus::connection::Builder::session()?
        .name(name.as_str())?
        .serve_at(PATH, Item { estado: now, on_click })?
        .build()
        .await?;
    let mut shown = now;
    let mut registered = false;
    loop {
        // La bandeja puede llegar tarde (la extensión se activa después) o
        // reiniciarse (GNOME Shell): si no estamos en su lista, se repite.
        if !is_listed(&conn, &name).await {
            let r = conn
                .call_method(Some(WATCHER), "/StatusNotifierWatcher", Some(WATCHER), "RegisterStatusNotifierItem", &(name.as_str(),))
                .await;
            match r {
                Ok(_) if !registered => {
                    registered = true;
                    tracing::info!("ícono en la bandeja listo");
                }
                Ok(_) => {}
                Err(e) if registered => {
                    registered = false;
                    tracing::info!("la bandeja se fue: {e}");
                }
                Err(_) => {}
            }
        }
        let now = *estado.lock().unwrap();
        if now != shown {
            shown = now;
            if let Ok(iface) = conn.object_server().interface::<_, Item>(PATH).await {
                iface.get_mut().await.estado = now;
                let _ = Item::new_icon(iface.signal_emitter()).await;
                let _ = Item::new_tool_tip(iface.signal_emitter()).await;
            }
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

async fn is_listed(conn: &zbus::Connection, name: &str) -> bool {
    let Ok(reply) = conn
        .call_method(Some(WATCHER), "/StatusNotifierWatcher", Some("org.freedesktop.DBus.Properties"), "Get", &(WATCHER, "RegisteredStatusNotifierItems"))
        .await
    else {
        return false;
    };
    let Ok(v) = reply.body().deserialize::<zbus::zvariant::OwnedValue>() else { return false };
    let Ok(list) = Vec::<String>::try_from(v) else { return false };
    list.iter().any(|i| i.contains(name))
}

// ---- El dibujo ----

const WHITE: [u8; 4] = [255, 255, 255, 255];
const TEAL: [u8; 4] = [0x2d, 0xd4, 0xbf, 255];
const DIM: [u8; 4] = [255, 255, 255, 150];

/// El ícono de `n`×`n` en ARGB32 de orden de red, como pide la bandeja.
/// Se dibuja en una cuadrícula de 32 y se escala con muestreo (bordes suaves).
fn pixmap(n: i32, e: Estado) -> Pixmap {
    let rgba = draw(n as usize, e);
    let mut argb = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        argb.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
    }
    (n, n, argb)
}

/// RGBA de `n`×`n`.
fn draw(n: usize, e: Estado) -> Vec<u8> {
    let monitor = if e.en_uso { TEAL } else { WHITE };
    let tablet = if e.conectado { TEAL } else { DIM };
    // Figuras en coordenadas de 0 a 32: (x0, y0, x1, y1, radio, color, hueco).
    // El monitor es un marco; la tablet, llena con su pantalla recortada.
    let shapes: [(f32, f32, f32, f32, f32, [u8; 4], bool); 5] = [
        (2.0, 5.0, 23.0, 20.0, 2.5, monitor, false),
        (4.5, 7.5, 20.5, 17.5, 1.0, monitor, true),
        (10.0, 21.0, 15.0, 24.5, 0.0, monitor, false),
        (7.0, 24.5, 18.0, 26.5, 1.0, monitor, false),
        (19.0, 11.0, 30.0, 28.0, 2.5, tablet, false),
    ];
    let inside = |x: f32, y: f32, s: &(f32, f32, f32, f32, f32, [u8; 4], bool)| {
        let (x0, y0, x1, y1, r) = (s.0, s.1, s.2, s.3, s.4);
        if x < x0 || x > x1 || y < y0 || y > y1 {
            return false;
        }
        let cx = x.clamp(x0 + r, x1 - r);
        let cy = y.clamp(y0 + r, y1 - r);
        (x - cx).powi(2) + (y - cy).powi(2) <= r * r + 1e-3
    };
    let mut out = vec![0u8; n * n * 4];
    let ss = 4; // 4×4 muestras por píxel
    let scale = 32.0 / n as f32;
    for py in 0..n {
        for px in 0..n {
            let (mut acc, mut hits) = ([0f32; 4], 0f32);
            for sy in 0..ss {
                for sx in 0..ss {
                    let x = (px as f32 + (sx as f32 + 0.5) / ss as f32) * scale;
                    let y = (py as f32 + (sy as f32 + 0.5) / ss as f32) * scale;
                    let mut color = None;
                    for s in &shapes {
                        if inside(x, y, s) {
                            color = if s.6 { None } else { Some(s.5) };
                        }
                    }
                    // Una rendija entre monitor y tablet, para que se lean separados.
                    if inside(x, y, &(17.5, 9.5, 31.5, 29.5, 3.5, [0; 4], false)) && !inside(x, y, &shapes[4]) {
                        color = None;
                    }
                    if let Some(c) = color {
                        let a = f32::from(c[3]) / 255.0;
                        for i in 0..3 {
                            acc[i] += f32::from(c[i]) * a;
                        }
                        acc[3] += a;
                        hits += 1.0;
                    }
                }
            }
            let total = (ss * ss) as f32;
            let o = (py * n + px) * 4;
            if hits > 0.0 && acc[3] > 0.0 {
                for i in 0..3 {
                    out[o + i] = (acc[i] / acc[3]).round() as u8;
                }
                out[o + 3] = (acc[3] / total * 255.0).round() as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_the_icon_in_every_size() {
        for n in [22, 32, 44] {
            let (w, h, data) = pixmap(n, Estado::default());
            assert_eq!((w, h, data.len()), (n, n, (n * n * 4) as usize));
            // Hay dibujo (algo opaco) y hay fondo transparente.
            assert!(data.chunks_exact(4).any(|p| p[0] > 200));
            assert!(data.chunks_exact(4).any(|p| p[0] == 0));
        }
        // Conectado: la tablet cambia de color.
        assert_ne!(draw(32, Estado::default()), draw(32, Estado { conectado: true, en_uso: false }));
    }
}
