//! Estilos del borde: la misma información y los mismos botones, con otra
//! forma. Aquí va lo que cambia entre estilos (cómo se ve plegado, dónde se
//! pone y desde qué figura se despliega); el contenido del panel sigue en
//! `notch.rs`.
//!
//! - Muesca: la montañita que cuelga de la barra (el de siempre).
//! - Isla: una píldora negra que flota bajo la barra, como la isla de los
//!   iPhone. Enseña lo que está pasando: cámara (punto verde), micrófono
//!   (punto naranja), parlante, monitor o control, música y batería.
//! - Pestaña: una lengüeta en un lado de la pantalla (como el Edge Panel de
//!   Samsung), cómoda si la tablet está a ese lado.
//! - Cuadro: la rayita (o el atajo) abre una ventana grande, como la del
//!   Encaje original, que se puede dejar abierta (`encaje --cuadro`).
//!
//! Cualquiera de ellos va en el borde que se quiera (arriba, abajo, a un lado),
//! en cualquier punto de ese borde y en cualquier monitor (`Lugar`). Se puede
//! arrastrar: se pega como un imán al borde más cercano (`snap`).

use eframe::egui;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Estilo {
    #[default]
    Muesca,
    Isla,
    Pestana,
    Cuadro,
}

impl Estilo {
    pub const ALL: [Estilo; 4] = [Estilo::Muesca, Estilo::Isla, Estilo::Pestana, Estilo::Cuadro];

    /// El estilo guardado en la configuración del borde (`aspecto.estilo`).
    pub fn from_prefs(prefs: &serde_json::Value) -> Self {
        match prefs["aspecto"]["estilo"].as_str() {
            Some("isla") => Estilo::Isla,
            Some("pestana") => Estilo::Pestana,
            Some("cuadro") => Estilo::Cuadro,
            _ => Estilo::Muesca,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Estilo::Muesca => "muesca",
            Estilo::Isla => "isla",
            Estilo::Pestana => "pestana",
            Estilo::Cuadro => "cuadro",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Estilo::Muesca => "Muesca",
            Estilo::Isla => "Isla",
            Estilo::Pestana => "Pestaña",
            Estilo::Cuadro => "Cuadro",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Estilo::Muesca => "⏷",
            Estilo::Isla => "💊",
            Estilo::Pestana => "🔖",
            Estilo::Cuadro => "🗖",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Estilo::Muesca => "Una rayita que cuelga de la barra",
            Estilo::Isla => "Una píldora flotante que enseña lo que está encendido",
            Estilo::Pestana => "Una lengüeta en un lado, como el panel lateral de Samsung",
            Estilo::Cuadro => "La rayita abre una ventana grande, como el Encaje original",
        }
    }

    /// Separación entre la barra y la ventana.
    pub fn gap(self) -> f32 {
        match self {
            Estilo::Muesca | Estilo::Pestana | Estilo::Cuadro => 0.0,
            Estilo::Isla => ISLA_GAP,
        }
    }

    /// Flota (todas las esquinas redondas) o cuelga de la barra (solo abajo).
    pub fn floats(self) -> bool {
        self == Estilo::Isla
    }
}

/// La isla flota a esta distancia de la barra.
pub const ISLA_GAP: f32 = 6.0;
/// La isla sin nada encendido.
pub const ISLA_W: f32 = 124.0;
pub const ISLA_H: f32 = 30.0;
/// Cada icono de la izquierda (punto + dibujo).
const SLOT: f32 = 24.0;
const PAD: f32 = 13.0;

pub const GREEN: egui::Color32 = egui::Color32::from_rgb(0x34, 0xc7, 0x59);
pub const ORANGE: egui::Color32 = egui::Color32::from_rgb(0xff, 0x9f, 0x0a);

/// Lo que está pasando ahora, para la isla.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Actividad {
    pub camara: bool,
    pub microfono: bool,
    pub parlante: bool,
    pub monitor: bool,
    pub control: bool,
    pub musica: bool,
    pub conectado: bool,
    /// Batería del aparato principal, si se sabe (por adb).
    pub bateria: Option<u8>,
    pub cargando: bool,
}

impl Actividad {
    fn left(&self) -> usize {
        [self.camara, self.microfono, self.parlante, self.monitor || self.control].iter().filter(|x| **x).count()
    }

    fn right_w(&self) -> f32 {
        if self.musica {
            26.0
        } else if self.bateria.is_some() {
            44.0
        } else if self.conectado {
            10.0
        } else {
            0.0
        }
    }

    /// ¿Hay algo que se mueva (hay que redibujar seguido)?
    pub fn animated(&self) -> bool {
        self.musica
    }
}

/// El tamaño de la isla plegada: crece con lo que haya que enseñar.
pub fn isla_size(a: &Actividad) -> egui::Vec2 {
    let left = a.left() as f32 * SLOT;
    let right = a.right_w();
    let middle = if left > 0.0 && right > 0.0 { 36.0 } else { 0.0 };
    let w = (PAD * 2.0 + left + middle + right).max(ISLA_W);
    egui::vec2(w.round(), ISLA_H)
}

/// La isla plegada en `rect` (la ventana entera), `t` en segundos para la
/// animación de la música.
pub fn draw_isla(painter: &egui::Painter, rect: egui::Rect, a: &Actividad, t: f64, accent: egui::Color32) {
    let black = egui::Color32::BLACK;
    painter.rect_filled(rect, egui::CornerRadius::same((rect.height() / 2.0) as u8), black);
    // Un filo apenas visible: sobre la barra negra de GNOME se distingue igual.
    painter.rect_stroke(
        rect.shrink(0.5),
        egui::CornerRadius::same((rect.height() / 2.0) as u8),
        egui::Stroke::new(1.0, egui::Color32::from_white_alpha(18)),
        egui::StrokeKind::Inside,
    );
    let cy = rect.center().y;
    let mut x = rect.left() + PAD;
    let glyph = |painter: &egui::Painter, x: f32, icon: &str, color: egui::Color32| {
        painter.text(egui::pos2(x + 10.0, cy), egui::Align2::CENTER_CENTER, icon, egui::FontId::proportional(13.0), color);
    };
    // Como en el iPhone: el punto dice qué está grabando.
    if a.camara {
        painter.circle_filled(egui::pos2(x + 2.0, cy - 7.0), 2.6, GREEN);
        glyph(painter, x, "📷", GREEN);
        x += SLOT;
    }
    if a.microfono {
        painter.circle_filled(egui::pos2(x + 2.0, cy - 7.0), 2.6, ORANGE);
        glyph(painter, x, "🎤", ORANGE);
        x += SLOT;
    }
    if a.parlante {
        glyph(painter, x, "🔊", egui::Color32::WHITE);
        x += SLOT;
    }
    if a.monitor || a.control {
        glyph(painter, x, if a.monitor { "🖵" } else { "✋" }, accent);
    }

    let right = rect.right() - PAD;
    if a.musica {
        // Cuatro barritas que suben y bajan.
        for i in 0..4 {
            let phase = t * 6.0 + i as f64 * 1.3;
            let h = 4.0 + 9.0 * (0.5 + 0.5 * phase.sin().abs() * (0.6 + 0.4 * (phase * 0.37).cos())) as f32;
            let bx = right - 24.0 + i as f32 * 6.5;
            painter.rect_filled(egui::Rect::from_center_size(egui::pos2(bx + 1.5, cy), egui::vec2(3.0, h)), 1.5, accent);
        }
    } else if let Some(b) = a.bateria {
        let color = if a.cargando {
            GREEN
        } else if b <= 15 {
            egui::Color32::from_rgb(0xff, 0x45, 0x3a)
        } else {
            egui::Color32::WHITE
        };
        // Pila: contorno, relleno según la carga y el número al lado.
        let body = egui::Rect::from_min_size(egui::pos2(right - 20.0, cy - 5.0), egui::vec2(18.0, 10.0));
        painter.rect_stroke(body, 3, egui::Stroke::new(1.0, color.gamma_multiply(0.7)), egui::StrokeKind::Inside);
        let fill = egui::Rect::from_min_size(body.min + egui::vec2(2.0, 2.0), egui::vec2(14.0 * f32::from(b.min(100)) / 100.0, 6.0));
        painter.rect_filled(fill, 1.5, color);
        painter.rect_filled(egui::Rect::from_min_size(egui::pos2(body.right(), cy - 2.0), egui::vec2(1.5, 4.0)), 0.5, color.gamma_multiply(0.7));
        painter.text(egui::pos2(body.left() - 4.0, cy), egui::Align2::RIGHT_CENTER, format!("{b}"), egui::FontId::proportional(11.5), color);
    } else if a.conectado {
        painter.circle_filled(egui::pos2(right - 3.0, cy), 3.0, accent);
    }
}

// ---- Dónde va ----

/// El borde de la pantalla del que cuelga.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Borde {
    #[default]
    Arriba,
    Abajo,
    Izquierda,
    Derecha,
}

impl Borde {
    pub const ALL: [Borde; 4] = [Borde::Arriba, Borde::Abajo, Borde::Izquierda, Borde::Derecha];

    pub fn key(self) -> &'static str {
        match self {
            Borde::Arriba => "arriba",
            Borde::Abajo => "abajo",
            Borde::Izquierda => "izquierda",
            Borde::Derecha => "derecha",
        }
    }

    fn from_key(k: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.key() == k)
    }

    pub fn label(self) -> &'static str {
        match self {
            Borde::Arriba => "Arriba",
            Borde::Abajo => "Abajo",
            Borde::Izquierda => "Izquierda",
            Borde::Derecha => "Derecha",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Borde::Arriba => "⏶",
            Borde::Abajo => "⏷",
            Borde::Izquierda => "⏴",
            Borde::Derecha => "⏵",
        }
    }

    /// A un lado: lo que cuelga va de arriba abajo.
    pub fn vertical(self) -> bool {
        matches!(self, Borde::Izquierda | Borde::Derecha)
    }
}

/// Dónde va el borde: qué monitor (por nombre; `None` = el principal), qué
/// borde y en qué punto de él (0 = principio, 0,5 = centro, 1 = final).
#[derive(Clone, PartialEq, Debug)]
pub struct Lugar {
    pub monitor: Option<String>,
    pub borde: Borde,
    pub pos: f32,
}

impl Default for Lugar {
    fn default() -> Self {
        Self { monitor: None, borde: Borde::Arriba, pos: 0.5 }
    }
}

impl Lugar {
    pub fn from_prefs(prefs: &serde_json::Value) -> Self {
        let a = &prefs["aspecto"];
        Self {
            monitor: a["monitor"].as_str().filter(|m| !m.is_empty()).map(str::to_owned),
            borde: a["borde"].as_str().and_then(Borde::from_key).unwrap_or_default(),
            pos: a["pos"].as_f64().map(|p| (p as f32).clamp(0.0, 1.0)).unwrap_or(0.5),
        }
    }

    /// Lo guarda dentro de `aspecto` (sin tocar el resto).
    pub fn write_into(&self, aspecto: &mut serde_json::Value) {
        if !aspecto.is_object() {
            *aspecto = serde_json::json!({});
        }
        aspecto["monitor"] = self.monitor.clone().map_or(serde_json::Value::Null, serde_json::Value::String);
        aspecto["borde"] = serde_json::json!(self.borde.key());
        aspecto["pos"] = serde_json::json!((self.pos * 1000.0).round() / 1000.0);
    }
}

/// Un monitor, en píxeles de X11. `top` y `bottom`: dónde empieza y acaba
/// lo usable (bajo la barra de arriba, sobre un dock o barra de abajo).
#[derive(Clone, PartialEq, Debug)]
pub struct Pantalla {
    pub name: String,
    pub rect: egui::Rect,
    pub primary: bool,
    pub top: f32,
    pub bottom: f32,
}

impl Pantalla {
    /// La que pide el lugar, o la principal si ya no está conectada.
    pub fn pick<'a>(all: &'a [Pantalla], lugar: &Lugar) -> Option<&'a Pantalla> {
        lugar
            .monitor
            .as_ref()
            .and_then(|n| all.iter().find(|p| &p.name == n))
            .or_else(|| all.iter().find(|p| p.primary))
            .or(all.first())
    }

    fn usable_top(&self) -> f32 {
        self.top.clamp(self.rect.top(), self.rect.bottom())
    }

    pub fn usable_bottom(&self) -> f32 {
        self.bottom.clamp(self.usable_top(), self.rect.bottom())
    }

    /// Alto usable: una ventana más alta que esto no cabe, y el escritorio
    /// la deja donde quiere (a veces montada entre dos monitores).
    pub fn usable_height(&self) -> f32 {
        self.usable_bottom() - self.usable_top()
    }
}

/// Esquina de arriba a la izquierda de una ventana de `size` en ese lugar,
/// separada `gap` del borde y sin salirse del monitor.
pub fn place(p: &Pantalla, lugar: &Lugar, size: egui::Vec2, gap: f32) -> egui::Pos2 {
    let r = p.rect;
    let top = p.usable_top();
    let along_x = (r.left() + lugar.pos * r.width() - size.x / 2.0).clamp(r.left(), (r.right() - size.x).max(r.left()));
    let along_y = (top + lugar.pos * (r.bottom() - top) - size.y / 2.0).clamp(top, (r.bottom() - size.y).max(top));
    let pos = match lugar.borde {
        Borde::Arriba => egui::pos2(along_x, top + gap),
        Borde::Abajo => egui::pos2(along_x, r.bottom() - size.y - gap),
        Borde::Izquierda => egui::pos2(r.left() + gap, along_y),
        Borde::Derecha => egui::pos2(r.right() - size.x - gap, along_y),
    };
    egui::pos2(pos.x.round(), pos.y.round())
}

/// Una figura de `size` pegada al borde dentro de la ventana `full`.
pub fn attach(full: egui::Rect, borde: Borde, size: egui::Vec2) -> egui::Rect {
    let c = full.center();
    let min = match borde {
        Borde::Arriba => egui::pos2(c.x - size.x / 2.0, full.top()),
        Borde::Abajo => egui::pos2(c.x - size.x / 2.0, full.bottom() - size.y),
        Borde::Izquierda => egui::pos2(full.left(), c.y - size.y / 2.0),
        Borde::Derecha => egui::pos2(full.right() - size.x, c.y - size.y / 2.0),
    };
    egui::Rect::from_min_size(min, size)
}

/// Esquinas redondas: todas si flota; si cuelga, solo las de lejos del borde.
pub fn corners(borde: Borde, floats: bool, r: u8) -> egui::CornerRadius {
    if floats {
        return egui::CornerRadius::same(r);
    }
    let z = 0;
    match borde {
        Borde::Arriba => egui::CornerRadius { nw: z, ne: z, sw: r, se: r },
        Borde::Abajo => egui::CornerRadius { nw: r, ne: r, sw: z, se: z },
        Borde::Izquierda => egui::CornerRadius { nw: z, ne: r, sw: z, se: r },
        Borde::Derecha => egui::CornerRadius { nw: r, ne: z, sw: r, se: z },
    }
}

/// `along` por el borde y `depth` hacia adentro, como ancho × alto.
pub fn oriented(borde: Borde, along: f32, depth: f32) -> egui::Vec2 {
    if borde.vertical() { egui::vec2(depth, along) } else { egui::vec2(along, depth) }
}

/// El imán: el monitor bajo `p` (o el más cercano), su borde más cercano y
/// el punto de ese borde. Lo usa el modo «Mover».
pub fn snap(all: &[Pantalla], p: egui::Pos2) -> Option<Lugar> {
    let dist = |s: &Pantalla| {
        let r = s.rect;
        let dx = (r.left() - p.x).max(p.x - r.right()).max(0.0);
        let dy = (r.top() - p.y).max(p.y - r.bottom()).max(0.0);
        dx * dx + dy * dy
    };
    let s = all.iter().min_by(|a, b| dist(a).total_cmp(&dist(b)))?;
    let r = s.rect;
    let top = s.usable_top();
    let x = p.x.clamp(r.left(), r.right());
    let y = p.y.clamp(top, r.bottom());
    let near = [
        (Borde::Arriba, y - top),
        (Borde::Abajo, r.bottom() - y),
        (Borde::Izquierda, x - r.left()),
        (Borde::Derecha, r.right() - x),
    ];
    let borde = near.iter().min_by(|a, b| a.1.total_cmp(&b.1))?.0;
    let pos = if borde.vertical() { (y - top) / (r.bottom() - top).max(1.0) } else { (x - r.left()) / r.width().max(1.0) };
    Some(Lugar { monitor: (!s.primary).then(|| s.name.clone()), borde, pos: pos.clamp(0.02, 0.98) })
}

/// Dónde se despliega el cuadro desde el ícono de la bandeja (como WARP):
/// pegado al ícono, bajo la barra si está arriba, sobre ella si está abajo.
/// Devuelve la esquina de la ventana y, si va abajo, la línea de abajo que
/// debe mantener al crecer. Sin dónde (0, 0): arriba a la derecha.
pub fn popup_place(all: &[Pantalla], lugar: &Lugar, click: Option<egui::Pos2>, size: egui::Vec2) -> (egui::Pos2, Option<f32>) {
    let Some(fallback) = Pantalla::pick(all, lugar) else { return (egui::pos2(100.0, 100.0), None) };
    let margin = 8.0;
    let Some(c) = click.filter(|c| *c != egui::Pos2::ZERO) else {
        let r = fallback.rect;
        return (egui::pos2(r.right() - size.x - margin, fallback.usable_top() + margin), None);
    };
    let p = all.iter().find(|p| p.rect.contains(c)).unwrap_or(fallback);
    let r = p.rect;
    let x = (c.x - size.x / 2.0).clamp(r.left() + margin, (r.right() - size.x - margin).max(r.left() + margin));
    if c.y > r.center().y {
        let bottom = r.bottom() - margin - (r.bottom() - c.y).min(80.0);
        (egui::pos2(x.round(), (bottom - size.y).round()), Some(bottom.round()))
    } else {
        (egui::pos2(x.round(), (p.usable_top() + margin).round()), None)
    }
}

/// La pantalla donde está una ventana (por su centro), o la del lugar.
pub fn screen_of<'a>(all: &'a [Pantalla], lugar: &Lugar, window: Option<egui::Rect>) -> Option<&'a Pantalla> {
    window.and_then(|w| all.iter().find(|p| p.rect.contains(w.center()))).or_else(|| Pantalla::pick(all, lugar))
}

/// Dónde dejar una ventana que cambió de tamaño para que quepa entera en su
/// pantalla: si se saliera (por abajo, o montada entre dos monitores), el
/// escritorio la reacomodaría a su gusto, a veces a caballo entre los dos.
pub fn keep_inside(screen: &Pantalla, at: egui::Pos2, size: egui::Vec2) -> egui::Pos2 {
    let m = 8.0;
    let r = screen.rect;
    let x = at.x.clamp(r.left() + m, (r.right() - size.x - m).max(r.left() + m));
    let (top, bottom) = (screen.usable_top(), screen.usable_bottom());
    let y = at.y.clamp(top + m, (bottom - size.y - m).max(top + m));
    egui::pos2(x.round(), y.round())
}

// ---- Figuras plegadas ----

/// La muesca en reposo: base `base` por el borde, baja con curvas suaves
/// (`flare` de cada lado) hasta `depth` y queda plana. Se arma por columnas
/// (no es convexa) con un píxel de degradado para que no se vea dentada.
pub fn draw_bump(painter: &egui::Painter, full: egui::Rect, borde: Borde, base: f32, flare: f32, depth: f32, color: egui::Color32) {
    let half = base / 2.0;
    let c = full.center();
    let map = |u: f32, v: f32| match borde {
        Borde::Arriba => egui::pos2(c.x + u, full.top() + v),
        Borde::Abajo => egui::pos2(c.x + u, full.bottom() - v),
        Borde::Izquierda => egui::pos2(full.left() + v, c.y + u),
        Borde::Derecha => egui::pos2(full.right() - v, c.y + u),
    };
    let n = 72;
    let mut mesh = egui::Mesh::default();
    for i in 0..=n {
        let u = -half + base * i as f32 / n as f32;
        let t = ((half - u.abs()) / flare).clamp(0.0, 1.0);
        let v = depth * t * t * (3.0 - 2.0 * t);
        mesh.colored_vertex(map(u, 0.0), color);
        mesh.colored_vertex(map(u, v), color);
        mesh.colored_vertex(map(u, v + 1.0), egui::Color32::TRANSPARENT);
    }
    for i in 0..n as u32 {
        let (a, b) = (i * 3, i * 3 + 3);
        mesh.add_triangle(a, a + 1, b + 1);
        mesh.add_triangle(a, b + 1, b);
        mesh.add_triangle(a + 1, a + 2, b + 2);
        mesh.add_triangle(a + 1, b + 2, b + 1);
    }
    painter.add(mesh);
}

/// La pestaña plegada: largo por el borde y hondo hacia adentro.
pub const TAB_ALONG: f32 = 88.0;
pub const TAB_DEPTH: f32 = 9.0;

/// La lengüeta: redonda del lado de adentro, con una rayita para agarrarla.
pub fn draw_tab(painter: &egui::Painter, full: egui::Rect, borde: Borde, color: egui::Color32) {
    let size = oriented(borde, TAB_ALONG, TAB_DEPTH);
    let rect = attach(full, borde, size);
    painter.rect_filled(rect, corners(borde, false, 6), color);
    let grip = oriented(borde, 28.0, 2.0);
    painter.rect_filled(egui::Rect::from_center_size(rect.center(), grip), 1.0, egui::Color32::from_black_alpha(110));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_style() {
        assert_eq!(Estilo::from_prefs(&serde_json::json!({})), Estilo::Muesca);
        assert_eq!(Estilo::from_prefs(&serde_json::json!({"aspecto": {"estilo": "isla"}})), Estilo::Isla);
        assert_eq!(Estilo::from_prefs(&serde_json::json!({"aspecto": {"estilo": "otra"}})), Estilo::Muesca);
        for e in Estilo::ALL {
            assert_eq!(Estilo::from_prefs(&serde_json::json!({"aspecto": {"estilo": e.key()}})), e);
        }
    }

    fn screens() -> Vec<Pantalla> {
        vec![
            Pantalla { name: "eDP-1".into(), rect: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0)), primary: true, top: 32.0, bottom: 1080.0 },
            Pantalla { name: "HDMI-1".into(), rect: egui::Rect::from_min_size(egui::pos2(1920.0, 0.0), egui::vec2(2560.0, 1440.0)), primary: false, top: 0.0, bottom: 1380.0 },
        ]
    }

    #[test]
    fn places_on_every_edge_inside_the_monitor() {
        let all = screens();
        for s in &all {
            for borde in Borde::ALL {
                for pos in [0.0, 0.3, 0.5, 1.0] {
                    let lugar = Lugar { monitor: Some(s.name.clone()), borde, pos };
                    let p = Pantalla::pick(&all, &lugar).unwrap();
                    assert_eq!(p.name, s.name);
                    let size = egui::vec2(480.0, 400.0);
                    let at = place(p, &lugar, size, 6.0);
                    let win = egui::Rect::from_min_size(at, size);
                    assert!(s.rect.contains_rect(win), "{borde:?} {pos} {win:?} fuera de {:?}", s.rect);
                    assert!(win.top() >= s.top, "tapa la barra: {win:?}");
                }
            }
        }
        // Arriba al centro del principal, bajo la barra (como siempre).
        let at = place(&all[0], &Lugar::default(), egui::vec2(180.0, 10.0), 0.0);
        assert_eq!(at, egui::pos2(870.0, 32.0));
        // Un monitor que ya no está: el principal.
        let gone = Lugar { monitor: Some("DP-9".into()), ..Default::default() };
        assert_eq!(Pantalla::pick(&all, &gone).unwrap().name, "eDP-1");
    }

    #[test]
    fn snaps_to_the_nearest_edge() {
        let all = screens();
        let l = snap(&all, egui::pos2(1910.0, 540.0)).unwrap();
        assert_eq!((l.borde, l.monitor.as_deref()), (Borde::Derecha, None));
        assert!((l.pos - 0.49).abs() < 0.02);
        let l = snap(&all, egui::pos2(2500.0, 1430.0)).unwrap();
        assert_eq!((l.borde, l.monitor.as_deref()), (Borde::Abajo, Some("HDMI-1")));
        let l = snap(&all, egui::pos2(300.0, 40.0)).unwrap();
        assert_eq!(l.borde, Borde::Arriba);
        // Fuera de todo: el monitor más cercano.
        assert!(snap(&all, egui::pos2(-50.0, 500.0)).is_some_and(|l| l.borde == Borde::Izquierda));
    }

    #[test]
    fn remembers_the_place() {
        let l = Lugar { monitor: Some("HDMI-1".into()), borde: Borde::Izquierda, pos: 0.25 };
        let mut aspecto = serde_json::json!({ "estilo": "pestana" });
        l.write_into(&mut aspecto);
        let back = Lugar::from_prefs(&serde_json::json!({ "aspecto": aspecto }));
        assert_eq!(back, l);
        assert_eq!(Lugar::from_prefs(&serde_json::json!({})), Lugar::default());
    }

    #[test]
    fn the_box_unfolds_next_to_the_tray_icon() {
        let all = screens();
        let size = egui::vec2(760.0, 560.0);
        // Ícono arriba a la derecha del principal: bajo la barra, sin salirse.
        let (at, bottom) = popup_place(&all, &Lugar::default(), Some(egui::pos2(1850.0, 16.0)), size);
        assert_eq!(bottom, None);
        assert_eq!(at.y, 40.0);
        assert!(at.x + size.x <= 1920.0 - 8.0);
        // Barra abajo (KDE): sobre ella, creciendo hacia arriba.
        let (at, bottom) = popup_place(&all, &Lugar::default(), Some(egui::pos2(2600.0, 1420.0)), size);
        assert!(bottom.is_some_and(|b| b <= 1440.0 && (at.y + size.y - b).abs() < 1.0));
        assert!(at.x >= 1920.0);
        // Sin coordenadas: arriba a la derecha.
        let (at, _) = popup_place(&all, &Lugar::default(), None, size);
        assert_eq!(at, egui::pos2(1920.0 - 760.0 - 8.0, 40.0));
    }

    #[test]
    fn a_growing_window_stays_on_its_screen() {
        let all = screens();
        let size = egui::vec2(760.0, 1000.0);
        // Centrada en el principal y crece: sube para caber.
        let w = egui::Rect::from_min_size(egui::pos2(2500.0, 300.0), egui::vec2(760.0, 560.0));
        let s = screen_of(&all, &Lugar::default(), Some(w)).unwrap();
        let at = keep_inside(s, w.min, size);
        assert!(at.y + size.y <= s.usable_bottom() && at.y >= s.top);
        // Montada entre los dos monitores: entra entera en uno.
        let at = keep_inside(s, egui::pos2(1700.0, 100.0), egui::vec2(760.0, 400.0));
        assert!(at.x >= s.rect.left());
    }

    /// Distribuciones de monitores al azar (diminutos, verticales, con
    /// coordenadas negativas, barras raras): nada debe caerse ni dar NaN, y
    /// lo que cabe debe quedar dentro de su monitor.
    #[test]
    fn geometry_survives_random_layouts() {
        let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
        let mut rnd = |lo: f32, hi: f32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            lo + (seed % 10_000) as f32 / 10_000.0 * (hi - lo)
        };
        for _ in 0..20_000 {
            let n = 1 + (rnd(0.0, 3.0) as usize);
            let all: Vec<Pantalla> = (0..n)
                .map(|i| {
                    let rect = egui::Rect::from_min_size(egui::pos2(rnd(-4000.0, 4000.0).round(), rnd(-2000.0, 2000.0).round()), egui::vec2(rnd(1.0, 5000.0).round(), rnd(1.0, 3000.0).round()));
                    let top = rect.top() + rnd(-50.0, 120.0);
                    let bottom = rect.bottom() - rnd(-50.0, 120.0);
                    Pantalla { name: format!("M{i}"), rect, primary: i == 0, top, bottom }
                })
                .collect();
            let size = egui::vec2(rnd(1.0, 1200.0), rnd(1.0, 1200.0));
            let lugar = Lugar { monitor: None, borde: Borde::ALL[rnd(0.0, 3.99) as usize], pos: rnd(0.0, 1.0) };
            let click = egui::pos2(rnd(-5000.0, 9000.0), rnd(-3000.0, 5000.0));
            let ok = |p: egui::Pos2| p.x.is_finite() && p.y.is_finite();

            let (at, bottom) = popup_place(&all, &lugar, Some(click), size);
            assert!(ok(at) && bottom.is_none_or(f32::is_finite));
            let s = screen_of(&all, &lugar, Some(egui::Rect::from_min_size(at, size))).unwrap();
            let k = keep_inside(s, at, size);
            assert!(ok(k));
            if size.x + 16.0 <= s.rect.width() && size.y + 16.0 <= s.usable_height() {
                let w = egui::Rect::from_min_size(k, size);
                assert!(s.rect.contains_rect(w), "se sale: {w:?} de {:?}", s.rect);
            }
            for estilo in Estilo::ALL {
                assert!(ok(place(s, &lugar, size, estilo.gap())));
            }
            if let Some(l) = snap(&all, click) {
                assert!((0.0..=1.0).contains(&l.pos));
            }
            let r = attach(s.rect, lugar.borde, size);
            assert!(ok(r.min) && ok(r.max));
        }
    }

    #[test]
    fn attaches_to_the_edge() {
        let full = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(480.0, 300.0));
        let s = egui::vec2(100.0, 20.0);
        assert_eq!(attach(full, Borde::Arriba, s).min, egui::pos2(190.0, 0.0));
        assert_eq!(attach(full, Borde::Abajo, s).max, egui::pos2(290.0, 300.0));
        assert_eq!(attach(full, Borde::Izquierda, s).min, egui::pos2(0.0, 140.0));
        assert_eq!(attach(full, Borde::Derecha, s).max.x, 480.0);
    }

    #[test]
    fn the_island_grows_with_what_is_on() {
        let idle = isla_size(&Actividad::default());
        assert_eq!(idle, egui::vec2(ISLA_W, ISLA_H));
        let busy = isla_size(&Actividad { camara: true, microfono: true, parlante: true, monitor: true, musica: true, ..Default::default() });
        assert!(busy.x > idle.x);
        assert!(busy.x < 260.0, "no tapa media barra: {}", busy.x);
        // Solo batería: cabe en la isla quieta.
        assert_eq!(isla_size(&Actividad { bateria: Some(80), ..Default::default() }).x, ISLA_W);
    }
}
