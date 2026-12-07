//! La cámara del celular como webcam del PC (`encaje --camara`).
//!
//! En el celular, `CameraServer` abre la cámara (como shell: no se ve nada en
//! su pantalla) y la manda en H.264. Aquí se decodifica con OpenH264 y se
//! escribe en una cámara virtual de v4l2loopback, que Meet, Zoom, Discord u
//! OBS ven como una webcam más («Cámara de Encaje»).
//!
//! v4l2loopback es un módulo del núcleo: `encaje --preparar-camara` lo carga
//! (con pkexec) y deja escrito que se cargue al arrancar.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, Result, bail};
use openh264::formats::YUVSource;

use crate::app_window::{self, Session};

const SERVER_CLASS: &str = "dev.encaje.CameraServer";
pub const LABEL: &str = "Cámara de Encaje";
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const FPS: u32 = 30;

const OUT_INFO: u8 = 1;
const OUT_VIDEO: u8 = 2;

// <linux/videodev2.h>
const VIDIOC_QUERYCAP: libc::c_ulong = 0x8068_5600; // _IOR('V', 0, struct v4l2_capability)
const VIDIOC_S_FMT: libc::c_ulong = 0xC0D0_5605; // _IOWR('V', 5, struct v4l2_format)
const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
const V4L2_PIX_FMT_YUV420: u32 = u32::from_le_bytes(*b"YU12");
const V4L2_FIELD_NONE: u32 = 1;
const V4L2_COLORSPACE_SRGB: u32 = 8;

#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
struct Format {
    kind: u32,
    _pad: u32,
    pix: PixFormat,
    _rest: [u8; 200 - std::mem::size_of::<PixFormat>()],
}

/// Las cámaras virtuales de v4l2loopback: (ruta, nombre). Primero la nuestra.
pub fn loopbacks() -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/sys/class/video4linux") else { return out };
    for e in dir.flatten() {
        let dev = Path::new("/dev").join(e.file_name());
        let Ok(f) = File::open(&dev) else { continue };
        // SAFETY: QUERYCAP sólo escribe en `cap`, que tiene el tamaño del struct.
        let mut cap: Capability = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(f.as_raw_fd(), VIDIOC_QUERYCAP, &mut cap) } != 0 {
            continue;
        }
        let text = |b: &[u8]| String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or(b)).into_owned();
        if text(&cap.driver) == "v4l2 loopback" {
            out.push((dev, text(&cap.card)));
        }
    }
    out.sort_by_key(|(p, name)| (name != LABEL, p.clone()));
    out
}

/// `encaje --camara [--frontal]`: manda la cámara del celular a la cámara
/// virtual hasta Ctrl+C (o hasta que se desconecte el celular).
pub fn run(front: bool) -> Result<()> {
    let Some((dev, name)) = loopbacks().into_iter().next() else {
        bail!(
            "no hay cámara virtual. Instala v4l2loopback ({}) y corre `encaje --preparar-camara`",
            install_hint()
        );
    };
    let serial = app_window::device()?;
    let device = app_window::device_name(&serial);
    println!("{device} → {name} ({})", dev.display());

    let mut out = OpenOptions::new().write(true).open(&dev).with_context(|| format!("no se pudo abrir {}", dev.display()))?;
    let socket = format!("encaje-cam-{}", std::process::id());
    let session = Session::launch(&serial, SERVER_CLASS, &socket, &format!("{} {WIDTH} {HEIGHT} {FPS}", if front { "front" } else { "back" }))?;

    // Ctrl+C: cerrar en orden (el celular suelta la cámara al cerrarse el socket).
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        let stream = session.stream.try_clone()?;
        let _ = ctrlc_like(move || {
            stop.store(true, Ordering::SeqCst);
            let _ = stream.shutdown(std::net::Shutdown::Both);
        });
    }

    let mut r = BufReader::with_capacity(1 << 20, session.stream.try_clone()?);
    let mut decoder = openh264::decoder::Decoder::new()?;
    let mut packet = Vec::new();
    let mut frame = Vec::new();
    let mut size = (0usize, 0usize);
    let mut frames = 0u64;
    let started = std::time::Instant::now();
    loop {
        let mut kind = [0u8; 1];
        if r.read_exact(&mut kind).is_err() {
            break;
        }
        match kind[0] {
            OUT_INFO => {
                let (w, h) = (read_u32(&mut r)?, read_u32(&mut r)?);
                tracing::info!("cámara: {w}×{h}");
                decoder = openh264::decoder::Decoder::new()?;
            }
            OUT_VIDEO => {
                let mut head = [0u8; 13];
                r.read_exact(&mut head)?;
                let len = u32::from_be_bytes(head[9..13].try_into().unwrap()) as usize;
                packet.resize(len, 0);
                r.read_exact(&mut packet)?;
                let Ok(Some(yuv)) = decoder.decode(&packet) else { continue };
                let (w, h) = yuv.dimensions();
                if (w, h) != size {
                    set_format(&out, w as u32, h as u32)?;
                    size = (w, h);
                }
                pack_i420(&yuv, &mut frame);
                if let Err(e) = out.write_all(&frame) {
                    tracing::warn!("cámara virtual: {e}");
                }
                frames += 1;
                if frames == 1 {
                    println!("enviando imagen ({w}×{h}). Elige «{name}» en Meet, Zoom o Discord. Ctrl+C para parar.");
                }
            }
            other => bail!("mensaje desconocido del celular: {other}"),
        }
    }
    let secs = started.elapsed().as_secs_f64().max(0.001);
    tracing::info!("cámara: {frames} cuadros en {secs:.0} s ({:.0} fps)", frames as f64 / secs);
    drop(session);
    if !stop.load(Ordering::SeqCst) {
        bail!("se perdió la conexión con el celular");
    }
    Ok(())
}

fn read_u32(r: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

/// Dice a v4l2loopback qué se le va a escribir: YUV 4:2:0 planar (I420).
fn set_format(f: &File, w: u32, h: u32) -> Result<()> {
    // SAFETY: Format es POD; S_FMT lee y escribe dentro de su tamaño (208 bytes).
    let mut fmt: Format = unsafe { std::mem::zeroed() };
    fmt.kind = V4L2_BUF_TYPE_VIDEO_OUTPUT;
    fmt.pix = PixFormat {
        width: w,
        height: h,
        pixelformat: V4L2_PIX_FMT_YUV420,
        field: V4L2_FIELD_NONE,
        bytesperline: w,
        sizeimage: w * h * 3 / 2,
        colorspace: V4L2_COLORSPACE_SRGB,
        priv_: 0,
        flags: 0,
        ycbcr_enc: 0,
        quantization: 0,
        xfer_func: 0,
    };
    if unsafe { libc::ioctl(f.as_raw_fd(), VIDIOC_S_FMT, &mut fmt) } != 0 {
        bail!("la cámara virtual no aceptó {w}×{h}: {}", std::io::Error::last_os_error());
    }
    Ok(())
}

/// Los tres planos sin el relleno de cada fila, uno tras otro.
fn pack_i420(yuv: &impl YUVSource, out: &mut Vec<u8>) {
    let (w, h) = yuv.dimensions();
    let (sy, su, sv) = yuv.strides();
    out.clear();
    out.reserve(w * h * 3 / 2);
    for row in 0..h {
        out.extend_from_slice(&yuv.y()[row * sy..row * sy + w]);
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    for row in 0..ch {
        out.extend_from_slice(&yuv.u()[row * su..row * su + cw]);
    }
    for row in 0..ch {
        out.extend_from_slice(&yuv.v()[row * sv..row * sv + cw]);
    }
}

/// SIGINT/SIGTERM → `f` (sin otra dependencia: un hilo espera la señal).
pub(crate) fn ctrlc_like(f: impl FnOnce() + Send + 'static) -> Result<()> {
    // SAFETY: se bloquean las señales en este hilo (y los que cree) y un hilo
    // las espera con sigwait; no hay manejador asíncrono.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        std::thread::spawn(move || {
            let mut sig = 0;
            libc::sigwait(&set, &mut sig);
            f();
        });
    }
    Ok(())
}

/// Familia de la distro según /etc/os-release: fedora, debian, arch o suse.
pub fn distro_family() -> Option<&'static str> {
    let os = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let like = |k: &str| os.lines().any(|l| (l.starts_with("ID=") || l.starts_with("ID_LIKE=")) && l.contains(k));
    ["fedora", "debian", "ubuntu", "arch", "suse"].into_iter().find(|k| like(k)).map(|k| if k == "ubuntu" { "debian" } else { k })
}

/// Cómo instalar v4l2loopback en esta distro.
pub fn install_hint() -> String {
    let fam = distro_family();
    let like = |k: &str| fam == Some(k);
    if like("fedora") {
        "sudo dnf install v4l2loopback akmod-v4l2loopback (de RPM Fusion)".into()
    } else if like("debian") {
        "sudo apt install v4l2loopback-dkms".into()
    } else if like("arch") {
        "sudo pacman -S v4l2loopback-dkms".into()
    } else if like("suse") {
        "sudo zypper install v4l2loopback-kmp-default".into()
    } else {
        "el paquete v4l2loopback de tu distro".into()
    }
}

/// `encaje --preparar-camara`: carga v4l2loopback con nuestra cámara y deja
/// escrito que se cargue al arrancar. Pide la contraseña con pkexec.
pub fn prepare() -> Result<()> {
    if !loopbacks().is_empty() {
        println!("La cámara virtual ya está lista: {}", loopbacks()[0].1);
        return Ok(());
    }
    let has_module = Command::new("modinfo").arg("v4l2loopback").output().is_ok_and(|o| o.status.success());
    if !has_module {
        bail!("falta el módulo v4l2loopback. Instálalo con: {}", install_hint());
    }
    let options = format!("options v4l2loopback devices=1 video_nr=10 exclusive_caps=1 card_label=\"{LABEL}\"");
    let script = format!(
        "printf '%s\\n' 'v4l2loopback' > /etc/modules-load.d/encaje-camara.conf && \
         printf '%s\\n' '{options}' > /etc/modprobe.d/encaje-camara.conf && \
         modprobe v4l2loopback devices=1 video_nr=10 exclusive_caps=1 card_label='{LABEL}'"
    );
    let ok = Command::new("pkexec").args(["sh", "-c", &script]).status()?.success();
    if !ok {
        bail!("no se pudo cargar v4l2loopback");
    }
    match loopbacks().first() {
        Some((dev, name)) => println!("Listo: «{name}» en {}", dev.display()),
        None => bail!("se cargó v4l2loopback, pero no apareció la cámara"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structs_match_the_kernel() {
        assert_eq!(std::mem::size_of::<Capability>(), 104);
        assert_eq!(std::mem::size_of::<Format>(), 208);
    }
}
