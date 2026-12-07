//! Monitor y Control en el mismo proceso, sobre el mismo monitor virtual.
//!
//! Antes eran dos procesos y cada uno pedía su propio monitor: al cambiar de
//! modo se quitaba uno y se creaba otro, y el escritorio reacomodaba todas las
//! pantallas dos veces (parpadeo, ventanas saltando y, en algunos equipos,
//! la GPU por los suelos). Ahora el servidor normal es el dueño del monitor y
//! el modo se cambia en caliente:
//!
//! * `SIGUSR1` → Control: deja de mandar vídeo, cierra la app de la tablet y
//!   pone encima la ventana que recoge el ratón y el teclado.
//! * `SIGUSR2` → Monitor: quita esa ventana y vuelve a abrir el visor.
//!
//! El modo actual queda en `$XDG_RUNTIME_DIR/encaje-modo.PID` para que la
//! interfaz sepa qué está haciendo cada servidor.

use std::sync::OnceLock;

use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Monitor,
    Control,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Monitor => "monitor",
            Mode::Control => "control",
        }
    }
}

static MODE: OnceLock<watch::Sender<Mode>> = OnceLock::new();

/// Archivo con el modo de un servidor.
pub fn state_file(pid: u32) -> std::path::PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(Into::into).unwrap_or_else(std::env::temp_dir);
    std::path::Path::new(&dir).join(format!("encaje-modo.{pid}"))
}

/// El modo de otro servidor, si lo dejó escrito.
pub fn of(pid: u32) -> Option<Mode> {
    match std::fs::read_to_string(state_file(pid)).ok()?.trim() {
        "control" => Some(Mode::Control),
        "monitor" => Some(Mode::Monitor),
        _ => None,
    }
}

/// Activa el cambio de modo por señales (sólo el servidor normal).
pub fn init(initial: Mode) {
    let (tx, _) = watch::channel(initial);
    if MODE.set(tx).is_err() {
        return;
    }
    write(initial);
    tokio::spawn(async {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut usr1), Ok(mut usr2)) = (signal(SignalKind::user_defined1()), signal(SignalKind::user_defined2())) else {
            tracing::warn!("no se pudo escuchar SIGUSR1/SIGUSR2: no se podrá cambiar de modo");
            return;
        };
        loop {
            let to = tokio::select! {
                _ = usr1.recv() => Mode::Control,
                _ = usr2.recv() => Mode::Monitor,
            };
            set(to);
        }
    });
}

pub fn set(to: Mode) {
    let Some(tx) = MODE.get() else { return };
    if *tx.borrow() != to {
        tracing::info!("modo → {}", to.name());
        write(to);
        tx.send_replace(to);
    }
}

fn write(mode: Mode) {
    let _ = std::fs::write(state_file(std::process::id()), mode.name());
}

/// Borra el archivo de estado (al salir).
pub fn clear() {
    let _ = std::fs::remove_file(state_file(std::process::id()));
}

/// El modo actual. Sin `init` (p. ej. `--input-only` suelto), Monitor.
pub fn get() -> Mode {
    MODE.get().map(|tx| *tx.borrow()).unwrap_or(Mode::Monitor)
}

pub fn is_control() -> bool {
    get() == Mode::Control
}

/// Termina cuando el modo pasa a `to`. Sin `init`, nunca.
pub async fn wait_for(to: Mode) {
    let Some(tx) = MODE.get() else { return std::future::pending().await };
    let mut rx = tx.subscribe();
    let _ = rx.wait_for(|m| *m == to).await;
}
