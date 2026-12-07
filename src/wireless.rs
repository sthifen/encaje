//! Sin cable: los celulares y tablets siguen conectados por WiFi.
//!
//! Todo lo del celular (notificaciones, apps en ventanas, cámara, audio) va
//! por adb. Cuando un aparato está por cable se le activa también adb por
//! WiFi (`adb tcpip 5555`; sigue pidiendo la llave de este PC, que ya está
//! autorizada) y se guarda su IP. Al desenchufarlo se reconecta solo con
//! `adb connect IP:5555`; al volver a enchufarlo se suelta el WiFi para no
//! tener el mismo aparato dos veces.
//!
//! `adb tcpip` reinicia adbd en el aparato (cortes de un segundo en lo que
//! use adb), así que se hace una vez por encendido del aparato y nunca
//! mientras se está usando: con apps, cámara o audio abiertos, o si es una
//! tablet que hace de monitor.
//!
//! El monitor por WiFi no pasa por aquí (va directo, ver `adb::watch`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PORT: u16 = 5555;

fn file() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
        .join("encaje")
        .join("inalambrico.json")
}

/// Serie USB → IP de la última vez.
fn load() -> HashMap<String, String> {
    std::fs::read(file())
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.as_object().cloned())
        .map(|m| m.into_iter().filter_map(|(k, v)| Some((k, v["ip"].as_str()?.to_owned()))).collect())
        .unwrap_or_default()
}

/// Serie USB → IPs anteriores (la más reciente primero). Al cambiar de red
/// (casa 2,4/5 GHz, un hotspot) el aparato suele volver a una IP que ya tuvo.
fn load_history() -> HashMap<String, Vec<String>> {
    std::fs::read(file())
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.as_object().cloned())
        .map(|m| {
            m.into_iter()
                .map(|(k, v)| {
                    let ips = v["antes"].as_array().into_iter().flatten().filter_map(|i| i.as_str().map(str::to_owned)).collect();
                    (k, ips)
                })
                .collect()
        })
        .unwrap_or_default()
}

const HISTORY: usize = 6;

fn save(map: &HashMap<String, String>) {
    let mut history = load_history();
    let v: serde_json::Map<String, serde_json::Value> = map
        .iter()
        .map(|(k, ip)| {
            let before = history.remove(k).unwrap_or_default();
            // La IP de ahora también queda en el historial, para cuando vuelva.
            let mut all: Vec<String> = std::iter::once(ip.clone()).chain(before).collect();
            let mut seen = HashSet::new();
            all.retain(|i| seen.insert(i.clone()));
            all.truncate(HISTORY);
            (k.clone(), serde_json::json!({ "ip": ip, "antes": all }))
        })
        .collect();
    let path = file();
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let _ = std::fs::write(path, serde_json::Value::Object(v).to_string());
}

/// La serie con la que hablarle hoy al aparato: la USB si está enchufado;
/// si no, su `IP:5555` cuando está conectado por WiFi. Así los accesos del
/// menú (que guardan la serie USB) siguen sirviendo sin cable.
pub fn resolve(serial: &str) -> String {
    if is_wifi_serial(serial) {
        return serial.to_owned();
    }
    let now = listed();
    if now.iter().any(|s| s == serial) {
        return serial.to_owned();
    }
    match load().get(serial) {
        Some(ip) if now.contains(&format!("{ip}:{PORT}")) => format!("{ip}:{PORT}"),
        _ => serial.to_owned(),
    }
}

/// Al revés que `resolve`: la serie USB de un aparato conectado por WiFi
/// (para compartir lo guardado por aparato, como los iconos).
pub fn usb_of(serial: &str) -> String {
    let Some(ip) = serial.strip_suffix(&format!(":{PORT}")) else { return serial.to_owned() };
    load().into_iter().find(|(_, i)| i == ip).map(|(s, _)| s).unwrap_or_else(|| serial.to_owned())
}

/// Por WiFi: `IP:PUERTO` (adb tcpip) o el nombre mDNS de la depuración
/// inalámbrica.
pub fn is_wifi_serial(serial: &str) -> bool {
    serial.contains(':') || serial.contains("._adb-tls-connect")
}

/// `adb ARGS` con tope de tiempo (adb connect puede quedarse colgado).
fn adb(args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new("adb").args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    Some(out)
}

fn listed() -> Vec<String> {
    adb(&["devices"], Duration::from_secs(5))
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once('\t'))
        .filter(|(_, st)| st.trim() == "device")
        .map(|(s, _)| s.to_owned())
        .collect()
}

/// La IP del aparato en su WiFi (la de la ruta por defecto, si no wlan0).
fn wifi_ip(serial: &str) -> Option<String> {
    let out = adb(&["-s", serial, "shell", "ip -4 -o addr show wlan0"], Duration::from_secs(5))?;
    parse_ip(&out)
}

fn parse_ip(out: &str) -> Option<String> {
    let word = out.split_whitespace().skip_while(|w| *w != "inet").nth(1)?;
    let ip = word.split('/').next()?;
    ip.parse::<std::net::Ipv4Addr>().ok().map(|ip| ip.to_string())
}

/// ¿Se está usando el aparato por adb ahora? (no reiniciar adbd entonces)
fn busy(serial: &str, is_tablet: bool) -> bool {
    use crate::gui::Proc;
    let servers = crate::gui::encaje_processes();
    if is_tablet && servers.iter().any(|(_, k)| matches!(k, Proc::Monitor | Proc::Input)) {
        return true;
    }
    // Apps, cámara o audio de ese aparato (o sin aparato dicho: el único).
    std::fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| {
        let Ok(cmd) = std::fs::read(e.path().join("cmdline")) else { return false };
        let cmd = String::from_utf8_lossy(&cmd);
        let mut args = cmd.split('\0');
        let exe = args.next().unwrap_or_default();
        if !exe.ends_with("encaje") && !exe.to_lowercase().contains("encaje") {
            return false;
        }
        if !cmd.split('\0').any(|a| matches!(a, "--app" | "--camara" | "--microfono" | "--parlante")) {
            return false;
        }
        let env = std::fs::read(e.path().join("environ")).unwrap_or_default();
        let env = String::from_utf8_lossy(&env);
        env.split('\0').find_map(|v| v.strip_prefix("ANDROID_SERIAL=")).is_none_or(|s| s == serial)
    })
}

/// Con el cable puesto: ¿entra de verdad por WiFi? Si no, mejor saberlo
/// ahora que al desenchufar (queda en el registro del borde).
fn verify(serial: &str, ip: &str) {
    let addr = format!("{ip}:{PORT}");
    let check = adb(&["connect", &addr], Duration::from_secs(5)).unwrap_or_default();
    let port_now = adb(&["-s", serial, "shell", "getprop service.adb.tcp.port; getprop persist.adb.tcp.port"], Duration::from_secs(5));
    eprintln!("sin cable: prueba {addr} → {} (puerto en el aparato: {:?})", check.trim(), port_now.as_deref().map(str::trim));
    if check.contains("connected to") {
        let _ = adb(&["disconnect", &addr], Duration::from_secs(3));
    }
}

/// El hilo que mantiene la conexión. `enabled` se consulta en cada vuelta.
pub fn keeper(enabled: fn() -> bool) {
    std::thread::spawn(move || {
        let mut ips = load();
        // Aparatos USB ya revisados en esta sesión (IP y tcpip).
        let mut prepared: HashSet<String> = HashSet::new();
        // Reintentos por WiFi: cuándo toca y cuántos fallos seguidos.
        let mut retry: HashMap<String, (Instant, u32)> = HashMap::new();
        loop {
            std::thread::sleep(Duration::from_secs(4));
            if !enabled() {
                continue;
            }
            let now = listed();
            let (wifi, usb): (Vec<String>, Vec<String>) = now.iter().cloned().partition(|s| is_wifi_serial(s));
            for serial in &usb {
                // Enchufado: soltar el WiFi del mismo aparato.
                if let Some(ip) = ips.get(serial) {
                    let addr = format!("{ip}:{PORT}");
                    if wifi.contains(&addr) {
                        let _ = adb(&["disconnect", &addr], Duration::from_secs(3));
                        eprintln!("sin cable: {serial} volvió al cable; se suelta {addr}");
                    }
                }
                retry.remove(serial);
                if prepared.contains(serial) {
                    continue;
                }
                let Some(ip) = wifi_ip(serial) else {
                    // Sin WiFi en el aparato: probar más tarde.
                    continue;
                };
                if ips.get(serial) != Some(&ip) {
                    ips.insert(serial.clone(), ip.clone());
                    save(&ips);
                }
                let port = adb(&["-s", serial, "shell", "getprop service.adb.tcp.port"], Duration::from_secs(5)).unwrap_or_default();
                if port.trim() == PORT.to_string() {
                    prepared.insert(serial.clone());
                    verify(serial, &ip);
                    continue;
                }
                let tablet = crate::app_window::is_tablet(serial);
                if busy(serial, tablet) {
                    continue;
                }
                eprintln!("sin cable: se activa adb por WiFi en {serial} ({ip})");
                let out = adb(&["-s", serial, "tcpip", &PORT.to_string()], Duration::from_secs(8));
                eprintln!("sin cable: adb tcpip → {:?}", out.as_deref().map(str::trim));
                prepared.insert(serial.clone());
                std::thread::sleep(Duration::from_secs(3));
                verify(serial, &ip);
            }
            // Desenchufados: volver por WiFi.
            let mut moved: Vec<(String, String)> = Vec::new();
            for (serial, ip) in &ips {
                if usb.contains(serial) {
                    continue;
                }
                let addr = format!("{ip}:{PORT}");
                if wifi.contains(&addr) {
                    retry.remove(serial);
                    continue;
                }
                let (at, fails) = retry.get(serial).copied().unwrap_or((Instant::now(), 0));
                if Instant::now() < at {
                    continue;
                }
                let out = adb(&["connect", &addr], Duration::from_secs(4)).unwrap_or_default();
                if out.contains("connected to") {
                    eprintln!("sin cable: {serial} conectado por WiFi ({addr})");
                    retry.remove(serial);
                } else if let Some(new_ip) = find_moved(serial, ip) {
                    // Cambió de red (2,4 → 5 GHz, otro router): nueva IP.
                    eprintln!("sin cable: {serial} cambió de IP {ip} → {new_ip}");
                    moved.push((serial.clone(), new_ip));
                    retry.remove(serial);
                } else {
                    // Fuera de casa o apagado: cada vez más espaciado (máx. 1 min).
                    let wait = Duration::from_secs((4u64 << fails.min(4)).min(60));
                    retry.insert(serial.clone(), (Instant::now() + wait, fails + 1));
                    // Sin conectar, un aparato `offline` estorba en la lista.
                    let _ = adb(&["disconnect", &addr], Duration::from_secs(2));
                }
            }
            if !moved.is_empty() {
                ips.extend(moved);
                save(&ips);
            }
        }
    });
}

/// Puertos de los servidores de Encaje (monitor, extras, Sync Tablet, Pulsa…).
const VIEWER_PORTS: std::ops::RangeInclusive<u16> = 8786..=8799;

/// IPs de los aparatos que hoy tienen abierta una conexión con Encaje: si la
/// tablet cambió de red, su visor ya entró con la IP nueva.
fn viewer_ips() -> Vec<String> {
    let text = std::fs::read_to_string("/proc/net/tcp").unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 4 || f[3] != "01" {
            continue; // solo ESTABLISHED
        }
        let (Some((_, lport)), Some((rip, _))) = (f[1].split_once(':'), f[2].split_once(':')) else { continue };
        let Ok(lport) = u16::from_str_radix(lport, 16) else { continue };
        let Ok(rip) = u32::from_str_radix(rip, 16) else { continue };
        if !VIEWER_PORTS.contains(&lport) {
            continue;
        }
        // /proc/net/tcp guarda la IP en orden de bytes del host (little endian).
        let ip = std::net::Ipv4Addr::from(rip.swap_bytes());
        if ip.is_loopback() {
            continue;
        }
        let ip = ip.to_string();
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// Busca `serial` entre los visores conectados con otra IP y comprueba que
/// sea el mismo aparato (ro.serialno). Deja la conexión adb abierta.
fn find_moved(serial: &str, old_ip: &str) -> Option<String> {
    let mut candidates = viewer_ips();
    for ip in load_history().remove(serial).unwrap_or_default() {
        if !candidates.contains(&ip) {
            candidates.push(ip);
        }
    }
    for ip in candidates.into_iter().filter(|i| i != old_ip) {
        let addr = format!("{ip}:{PORT}");
        let out = adb(&["connect", &addr], Duration::from_secs(4)).unwrap_or_default();
        if !out.contains("connected to") {
            continue;
        }
        let sn = adb(&["-s", &addr, "shell", "getprop ro.serialno"], Duration::from_secs(4)).unwrap_or_default();
        if sn.trim() == serial {
            return Some(ip);
        }
        let _ = adb(&["disconnect", &addr], Duration::from_secs(2));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_ip() {
        let out = "47: wlan0    inet 192.168.0.23/24 brd 192.168.0.255 scope global wlan0\\       valid_lft forever";
        assert_eq!(parse_ip(out).as_deref(), Some("192.168.0.23"));
        assert_eq!(parse_ip("Device \"wlan0\" does not exist."), None);
        assert!(is_wifi_serial("192.168.0.23:5555"));
        assert!(is_wifi_serial("adb-R52W-abc._adb-tls-connect._tcp"));
        assert!(!is_wifi_serial("R52W20C5CCN"));
    }
}
