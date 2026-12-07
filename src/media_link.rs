//! Cámara, micrófono y parlante sin adb: por la app de Encaje.
//!
//! adb por WiFi no aguanta: se apaga al reiniciar el aparato y, en muchos
//! (Samsung entre ellos), también al cambiar de red. Y pide la depuración USB,
//! que la mayoría de la gente no tiene activada. Así que, mientras el visor
//! nativo está abierto, la app escucha en un puerto TCP propio y se lo dice
//! al PC al conectarse (`/ws/video?…&media=PUERTO.TOKEN`). El servidor lo
//! deja anotado aquí, y `encaje --camara`, `--microfono` y `--parlante` se
//! conectan directo a la tablet con el mismo protocolo que por adb.
//!
//! Va del PC a la tablet, a la IP con la que el visor entró: si la tablet
//! cambia de red, el visor vuelve a entrar con su IP nueva y el registro se
//! actualiza solo. La tablet solo acepta al PC al que está conectado y con
//! el token de esa sesión.
//!
//! El registro vive en `$XDG_RUNTIME_DIR/encaje-enlaces/` (solo del usuario).

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

/// Serie de un aparato que va por la app y no por adb: `encaje:CLIENTE`.
pub const PREFIX: &str = "encaje:";

/// Una tablet o celular con el visor abierto que acepta cámara y audio.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub client: String,
    pub name: String,
    pub ip: String,
    pub port: u16,
    pub token: String,
    pub tablet: bool,
    /// El proceso de Encaje que lo anotó: si murió, la entrada no vale.
    pub pid: u32,
    /// Para no borrar la de una conexión más nueva del mismo aparato.
    pub nonce: u64,
}

impl Entry {
    pub fn serial(&self) -> String {
        format!("{PREFIX}{}", self.client)
    }
}

/// Lo que manda el visor en `media`: `PUERTO.TOKEN`.
pub fn parse(media: &str) -> Option<(u16, String)> {
    let (port, token) = media.split_once('.')?;
    let port: u16 = port.parse().ok().filter(|p| *p > 0)?;
    let ok = (16..=128).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_alphanumeric());
    ok.then(|| (port, token.to_owned()))
}

fn dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("encaje-enlaces")
}

/// Nombre de archivo seguro para el id del cliente (lo elige la app).
fn file_for(client: &str) -> PathBuf {
    let safe: String = client.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(64).collect();
    dir().join(format!("{}.json", if safe.is_empty() { "sin-id" } else { &safe }))
}

/// Mientras vive, la tablet aparece como disponible; al soltarlo se borra.
pub struct Registration {
    path: PathBuf,
    nonce: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        // Solo si sigue siendo la nuestra: el visor pudo volver a entrar ya.
        if read(&self.path).is_some_and(|e| e.nonce == self.nonce) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Anota la tablet que acaba de conectar su visor.
pub fn register(client: &str, name: &str, peer: SocketAddr, media: &str, tablet: bool) -> Option<Registration> {
    let (port, token) = parse(media)?;
    // Por `adb reverse` (cable) entra desde este mismo equipo: ahí ya hay adb.
    if peer.ip().is_loopback() {
        return None;
    }
    let nonce = rand_nonce();
    let entry = Entry {
        client: client.to_owned(),
        name: name.to_owned(),
        ip: peer.ip().to_string(),
        port,
        token,
        tablet,
        pid: std::process::id(),
        nonce,
    };
    let dir = dir();
    if std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).is_err() {
        return None;
    }
    let path = file_for(client);
    // Único por registro: si la misma tablet vuelve a entrar mientras la
    // conexión vieja aún se cierra, los dos escriben a la vez.
    let tmp = path.with_extension(format!("tmp{}-{nonce:x}", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(serde_json::to_string(&entry).unwrap_or_default().as_bytes()));
    if written.is_err() || std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    tracing::info!("{name}: cámara, micrófono y parlante disponibles por la app ({})", entry.ip);
    Some(Registration { path, nonce })
}

fn rand_nonce() -> u64 {
    let mut b = [0u8; 8];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b)).is_err() {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        return t.as_nanos() as u64 ^ u64::from(std::process::id());
    }
    u64::from_le_bytes(b)
}

fn read(path: &std::path::Path) -> Option<Entry> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

/// Las tablets disponibles ahora (la más reciente primero).
pub fn list() -> Vec<Entry> {
    let Ok(rd) = std::fs::read_dir(dir()) else { return Vec::new() };
    let mut out: Vec<(std::time::SystemTime, Entry)> = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        match read(&path) {
            Some(entry) if alive(entry.pid) => {
                let t = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
                out.push((t, entry));
            }
            // Lo dejó un Encaje que se cerró de golpe.
            _ => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.into_iter().map(|(_, e)| e).collect()
}

/// La entrada de una serie `encaje:CLIENTE`.
pub fn find(serial: &str) -> Option<Entry> {
    let client = serial.strip_prefix(PREFIX)?;
    list().into_iter().find(|e| e.client == client)
}

/// Pide a la app `QUÉ ARGS` (`camera back 1280 720 30`, `audio mic`…) y
/// devuelve el socket listo, ya pasado el «listo» de la app.
pub fn connect(entry: &Entry, what: &str) -> Result<TcpStream> {
    let addr: SocketAddr = format!("{}:{}", entry.ip, entry.port).parse().context("dirección de la tablet")?;
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(4))
        .with_context(|| format!("no se pudo llegar a {} ({addr}). ¿Sigue abierto Encaje en la tablet?", entry.name))?;
    let _ = stream.set_nodelay(true);
    (&stream).write_all(format!("ENCAJE1 {} {what}\n", entry.token).as_bytes())?;
    // La primera vez la tablet pide el permiso (cámara o micrófono): se le da
    // tiempo a la persona para tocar «Permitir».
    stream.set_read_timeout(Some(Duration::from_secs(45)))?;
    // Byte a byte: justo detrás de «listo» la cámara ya manda su primer
    // mensaje, y un lector con búfer se lo quedaría.
    loop {
        let line = read_line(&stream)?;
        if line == "listo" {
            break;
        }
        if let Some(err) = line.strip_prefix("error:") {
            bail!("{}", err.trim());
        }
        tracing::info!("{}: {line}", entry.name);
        eprintln!("{}: {line}", entry.name);
    }
    stream.set_read_timeout(None)?;
    Ok(stream)
}

fn read_line(mut stream: &TcpStream) -> Result<String> {
    let mut line = Vec::new();
    loop {
        let mut b = [0u8; 1];
        if std::io::Read::read(&mut stream, &mut b)? == 0 {
            bail!("la tablet cerró la conexión sin contestar");
        }
        match b[0] {
            b'\n' => return Ok(String::from_utf8_lossy(&line).trim().to_owned()),
            c if line.len() < 512 => line.push(c),
            _ => bail!("la tablet respondió algo inesperado"),
        }
    }
}

/// Nombre para comparar el de adb («SM X800») con el de la app («SM-X800»).
pub fn same_model(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && a == b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_viewer_sends() {
        assert_eq!(parse("40123.0123456789abcdef0123456789abcdef"), Some((40123, "0123456789abcdef0123456789abcdef".into())));
        assert_eq!(parse("0.0123456789abcdef"), None);
        assert_eq!(parse("40123.corto"), None);
        assert_eq!(parse("40123.con espacios y cosas raras"), None);
        assert_eq!(parse("sinpunto"), None);
    }

    #[test]
    fn matches_models() {
        assert!(same_model("SM X800", "SM-X800"));
        assert!(!same_model("SM X800", "SM-X700"));
        assert!(!same_model("", ""));
    }

    #[test]
    fn registers_and_forgets() {
        let tmp = std::env::temp_dir().join(format!("encaje-enlaces-test-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        // SAFETY: la prueba no lee el entorno desde otros hilos.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", &tmp) };
        let peer: SocketAddr = "192.168.1.20:5000".parse().unwrap();
        let token = "a".repeat(32);
        let reg = register("tab-1", "SM-X800", peer, &format!("41000.{token}"), true).expect("anotada");
        let all = list();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].ip, "192.168.1.20");
        assert_eq!(find("encaje:tab-1").map(|e| e.port), Some(41000));
        // Por cable (localhost) no se anota.
        assert!(register("tab-2", "x", "127.0.0.1:1".parse().unwrap(), &format!("41000.{token}"), true).is_none());
        drop(reg);
        assert!(list().is_empty());

        // Estrés: 16 tablets que entran y salen mientras otros leen la lista.
        // Nunca debe verse una entrada a medio escribir ni quedar basura.
        let writers: Vec<_> = (0..16)
            .map(|i| {
                let token = token.clone();
                std::thread::spawn(move || {
                    for k in 0..40 {
                        let peer: SocketAddr = format!("192.168.1.{}:5000", 10 + i).parse().unwrap();
                        let reg = register(&format!("tab-{}", i % 4), "SM-X800", peer, &format!("{}.{token}", 41000 + k), true);
                        assert!(reg.is_some());
                    }
                })
            })
            .collect();
        let readers: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..200 {
                        for e in list() {
                            assert!(e.port >= 41000 && e.token.len() == 32, "entrada rota: {e:?}");
                        }
                    }
                })
            })
            .collect();
        for t in writers.into_iter().chain(readers) {
            t.join().unwrap();
        }
        assert!(list().is_empty(), "quedaron entradas: {:?}", list());
        let leftovers: Vec<_> = std::fs::read_dir(dir()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(leftovers.is_empty(), "quedaron archivos: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Una «tablet» de prueba que contesta lo que se le diga.
    fn fake_tablet(answer: &'static [u8]) -> Entry {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = server.accept() {
                let mut hello = [0u8; 128];
                let _ = std::io::Read::read(&mut s, &mut hello);
                let _ = s.write_all(answer);
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        Entry { client: "x".into(), name: "Prueba".into(), ip: "127.0.0.1".into(), port, token: "t".repeat(32), tablet: true, pid: 0, nonce: 0 }
    }

    #[test]
    fn a_tablet_that_misbehaves_never_hangs_the_pc() {
        let t = std::time::Instant::now();
        // Contesta bien (con avisos antes).
        assert!(connect(&fake_tablet(b"pidiendo permiso\nlisto\n"), "camera").is_ok());
        // Dice que no.
        let err = connect(&fake_tablet(b"error: sin permiso de camara\n"), "camera").unwrap_err();
        assert!(err.to_string().contains("sin permiso"));
        // Cuelga sin contestar.
        assert!(connect(&fake_tablet(b""), "audio mic").is_err());
        // Manda una línea enorme sin fin (no debe comerse la memoria).
        static HUGE: [u8; 100_000] = [b'a'; 100_000];
        assert!(connect(&fake_tablet(&HUGE), "audio mic").is_err());
        // Bytes que no son texto.
        assert!(connect(&fake_tablet(&[0xff, 0xfe, 0x00, b'\n', 0xc3]), "camera").is_err());
        // Nadie escuchando en ese puerto.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut nobody = fake_tablet(b"");
        nobody.port = closed;
        assert!(connect(&nobody, "camera").is_err());
        assert!(t.elapsed() < Duration::from_secs(10), "tardó {:?}", t.elapsed());
    }
}
