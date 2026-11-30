//! El micrófono y el parlante del celular o la tablet para el PC
//! (`encaje --microfono` y `encaje --parlante`).
//!
//! En el celular, `AudioServer` (como shell) graba o toca PCM de 16 bits a
//! 48 kHz. Aquí se crea un aparato de audio virtual en PipeWire / PulseAudio
//! con `pactl`, sin dependencias nuevas:
//!
//! - Micrófono: `module-pipe-source` («Micrófono de la tablet»). Lo que
//!   llega del celular se escribe en su FIFO.
//! - Parlante: `module-null-sink` («Parlante de la tablet»). `parec` lee lo
//!   que suena en él y se manda al celular.
//!
//! Mientras está encendido queda como el aparato por defecto, y al apagarse
//! se devuelve el que había. Si el proceso muere sin limpiar, la siguiente
//! vez se quitan los aparatos viejos.

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, Result, bail};

use crate::app_window::{self, Session};

const SERVER_CLASS: &str = "dev.encaje.AudioServer";
const MIC_NAME: &str = "encaje_microfono";
const SPEAKER_NAME: &str = "encaje_parlante";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mic,
    Speaker,
}

fn pactl(args: &[&str]) -> Result<String> {
    let out = Command::new("pactl").args(args).stderr(Stdio::piped()).output().context("falta pactl (pulseaudio-utils)")?;
    if !out.status.success() {
        bail!("pactl {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Quita los aparatos que dejó una vez anterior que no cerró bien.
fn unload_stale(name: &str) {
    let Ok(list) = pactl(&["list", "short", "modules"]) else { return };
    for line in list.lines() {
        if line.contains(&format!("_name={name}")) {
            if let Some(id) = line.split_whitespace().next() {
                let _ = pactl(&["unload-module", id]);
            }
        }
    }
}

/// El aparato virtual: se quita (y se devuelve el de antes) al soltarlo.
struct Device {
    module: String,
    name: &'static str,
    kind: Kind,
    previous: Option<String>,
}

impl Device {
    fn create(kind: Kind, device: &str) -> Result<Self> {
        let (name, what) = match kind {
            Kind::Mic => (MIC_NAME, "Micrófono"),
            Kind::Speaker => (SPEAKER_NAME, "Parlante"),
        };
        unload_stale(name);
        // Comillas así, o PipeWire corta la descripción en el primer espacio.
        let description = format!("device.description=\\\"{what} de {}\\\"", device.replace(['"', '\\', '\''], ""));
        let module = match kind {
            Kind::Mic => {
                let fifo = fifo_path();
                let _ = std::fs::remove_file(&fifo);
                pactl(&[
                    "load-module",
                    "module-pipe-source",
                    &format!("source_name={name}"),
                    &format!("file={}", fifo.display()),
                    "format=s16le",
                    "rate=48000",
                    "channels=1",
                    &format!("source_properties=\"{description}\""),
                ])?
            }
            Kind::Speaker => pactl(&[
                "load-module",
                "module-null-sink",
                &format!("sink_name={name}"),
                "rate=48000",
                "channels=2",
                &format!("sink_properties=\"{description}\""),
            ])?,
        };
        let (get, set) = match kind {
            Kind::Mic => ("get-default-source", "set-default-source"),
            Kind::Speaker => ("get-default-sink", "set-default-sink"),
        };
        let previous = pactl(&[get]).ok().filter(|p| p != name);
        let _ = pactl(&[set, name]);
        Ok(Self { module, name, kind, previous })
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        let (get, set) = match self.kind {
            Kind::Mic => ("get-default-source", "set-default-source"),
            Kind::Speaker => ("get-default-sink", "set-default-sink"),
        };
        // Devolver el de antes solo si nadie eligió otro mientras tanto.
        if let Some(prev) = &self.previous {
            if pactl(&[get]).is_ok_and(|d| d == self.name) {
                let _ = pactl(&[set, prev]);
            }
        }
        let _ = pactl(&["unload-module", &self.module]);
        if self.kind == Kind::Mic {
            let _ = std::fs::remove_file(fifo_path());
        }
    }
}

fn fifo_path() -> std::path::PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("encaje-microfono.fifo")
}

/// `encaje --microfono` / `encaje --parlante`: hasta Ctrl+C o hasta que se
/// desconecte el celular.
pub fn run(kind: Kind) -> Result<()> {
    // Las señales se bloquean antes de crear hilos: así Ctrl+C / SIGTERM
    // siempre pasan por aquí y se quitan los aparatos virtuales.
    let stop = Arc::new(AtomicBool::new(false));
    let socket_slot: Arc<std::sync::Mutex<Option<std::net::TcpStream>>> = Arc::default();
    {
        let (stop, slot) = (stop.clone(), socket_slot.clone());
        crate::webcam::ctrlc_like(move || {
            stop.store(true, Ordering::SeqCst);
            if let Some(s) = slot.lock().unwrap().as_ref() {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        })?;
    }
    let serial = app_window::device()?;
    let name = app_window::device_name(&serial);
    let socket = format!("encaje-audio-{}", std::process::id());
    let session = Session::launch(&serial, SERVER_CLASS, &socket, if kind == Kind::Mic { "mic" } else { "speaker" })?;
    *socket_slot.lock().unwrap() = Some(session.stream.try_clone()?);
    if stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    let device = Device::create(kind, &name)?;

    let result = match kind {
        Kind::Mic => mic(&session, &name),
        Kind::Speaker => speaker(&session, &name, &stop),
    };
    drop(device);
    drop(session);
    if stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    result?;
    bail!("se perdió la conexión con el celular")
}

/// Del celular al FIFO del micrófono virtual. Si nadie lo está leyendo (no
/// hay ninguna app usando el micrófono), se tira el audio: así no se junta
/// retraso.
fn mic(session: &Session, name: &str) -> Result<()> {
    let fifo = fifo_path();
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo)
        .with_context(|| format!("no se pudo abrir {}", fifo.display()))?;
    println!("Micrófono de {name} listo: elígelo como «Micrófono de {name}». Ctrl+C para parar.");
    let mut r = session.stream.try_clone()?;
    let mut buf = [0u8; 1920];
    let mut have = 0usize;
    loop {
        let n = r.read(&mut buf[have..])?;
        if n == 0 {
            return Ok(());
        }
        have += n;
        // Solo muestras enteras (2 bytes): TCP puede cortar a la mitad. Una
        // escritura de menos de PIPE_BUF en un FIFO es todo o nada, así que
        // tirar una nunca desfasa las muestras.
        let whole = have & !1;
        let res = out.write(&buf[..whole]);
        buf.copy_within(whole..have, 0);
        have -= whole;
        match res {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// De lo que suena en el parlante virtual al celular.
fn speaker(session: &Session, name: &str, stop: &AtomicBool) -> Result<()> {
    let mut rec = Command::new("parec")
        .args([
            "-d",
            &format!("{SPEAKER_NAME}.monitor"),
            "--raw",
            "--format=s16le",
            "--rate=48000",
            "--channels=2",
            "--latency-msec=10",
            "--process-time-msec=5",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("falta parec (pulseaudio-utils)")?;
    println!("Parlante de {name} listo: lo que suene en el PC sale por {name}. Ctrl+C para parar.");
    let mut input = rec.stdout.take().unwrap();
    let mut w = session.stream.try_clone()?;
    let mut buf = [0u8; 1920];
    let result = loop {
        if stop.load(Ordering::SeqCst) {
            break Ok(());
        }
        let n = match input.read(&mut buf) {
            Ok(0) => break Err(anyhow::anyhow!("parec se detuvo")),
            Ok(n) => n,
            Err(e) => break Err(e.into()),
        };
        if let Err(e) = w.write_all(&buf[..n]) {
            break if stop.load(Ordering::SeqCst) { Ok(()) } else { Err(e.into()) };
        }
    };
    let _ = rec.kill();
    let _ = rec.wait();
    result
}
