//! Cómo se llama este equipo y dónde se le encuentra en la red local, para
//! que la tablet lo muestre y el usuario no tenga que buscar su IP.

use std::collections::hash_map::DefaultHasher;
use std::ffi::CStr;
use std::hash::{Hash, Hasher};
use std::net::Ipv4Addr;
use std::sync::OnceLock;

/// Nombres de interfaces que no llevan a la red de la tablet: contenedores,
/// máquinas virtuales y VPN.
const NOT_LAN: [&str; 9] = ["lo", "docker", "br-", "veth", "virbr", "vmnet", "tun", "wg", "CloudflareWARP"];

fn is_lan(interface: &str, ip: Ipv4Addr) -> bool {
    ip.is_private() && is_lan_interface(interface)
}

/// ¿Es una interfaz que puede llevar a la tablet (no docker, VPN, VM…)?
pub fn is_lan_interface(interface: &str) -> bool {
    !NOT_LAN.iter().any(|p| interface.starts_with(p))
}

/// Direcciones IPv4 de la red local de este equipo.
pub fn addresses() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs rellena `list` si devuelve 0, y se libera una vez al
    // terminar; los punteros de cada nodo viven hasta entonces.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return out;
        }
        let mut node = list;
        while let Some(ifa) = node.as_ref() {
            node = ifa.ifa_next;
            let up = ifa.ifa_flags & libc::IFF_UP as u32 != 0;
            if !up || ifa.ifa_addr.is_null() || (*ifa.ifa_addr).sa_family != libc::AF_INET as u16 {
                continue;
            }
            let addr = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let ip = Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr));
            if is_lan(&CStr::from_ptr(ifa.ifa_name).to_string_lossy(), ip) {
                out.push(ip);
            }
        }
        libc::freeifaddrs(list);
    }
    out
}

/// Las mismas, con delante la que lleva a la puerta de enlace: es la red de
/// casa, la que casi seguro comparte la tablet.
pub fn addresses_best_first() -> Vec<Ipv4Addr> {
    let mut all = addresses();
    if let Some(main) = route_ip() {
        if let Some(i) = all.iter().position(|ip| *ip == main) {
            let ip = all.remove(i);
            all.insert(0, ip);
        }
    }
    all
}

/// La IP propia por la que sale el tráfico hacia la puerta de enlace. Se
/// pregunta por la puerta de enlace y no por internet porque con una VPN
/// (Cloudflare WARP) internet sale por el túnel.
fn route_ip() -> Option<Ipv4Addr> {
    let routes = std::fs::read_to_string("/proc/net/route").ok()?;
    let gateway = default_gateway(&routes)?;
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect((gateway, 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) => Some(ip),
        _ => None,
    }
}

/// La puerta de enlace de la ruta por defecto con menor métrica.
fn default_gateway(routes: &str) -> Option<Ipv4Addr> {
    routes
        .lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let (iface, destination, gateway, metric) = (*f.first()?, *f.get(1)?, *f.get(2)?, *f.get(6)?);
            if destination != "00000000" || gateway == "00000000" || NOT_LAN.iter().any(|p| iface.starts_with(p)) {
                return None;
            }
            let ip = u32::from_str_radix(gateway, 16).ok()?;
            Some((metric.parse::<u32>().ok()?, Ipv4Addr::from(ip.to_le_bytes())))
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, ip)| ip)
}

/// Lo que lleva el QR de la ventana. Es una dirección web normal, así que:
/// * la app de Encaje la reconoce por `#encaje` y se conecta con su visor,
///   probando también las otras IP del PC (cable y WiFi);
/// * la cámara de cualquier celular la abre en el navegador, en el visor web.
pub fn qr_link(port: u16) -> Option<String> {
    let ips = addresses_best_first();
    let first = ips.first()?;
    let mut link = format!("http://{first}:{port}/#encaje&id={}&n={}", server_id(), encode(&hostname()));
    if ips.len() > 1 {
        let rest: Vec<String> = ips[1..].iter().map(|ip| ip.to_string()).collect();
        link.push_str(&format!("&h={}", rest.join(",")));
    }
    Some(link)
}

fn encode(v: &str) -> String {
    v.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// Nombre del equipo, el que ve el usuario en la tablet.
pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname escribe como mucho `buf.len()` bytes en `buf`.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    let name = if ok { CStr::from_bytes_until_nul(&buf).ok() } else { None };
    name.map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "PC".into())
}

/// Identifica a este equipo aunque cambie su IP, y lo reconoce cuando se le
/// encuentra por dos redes (cable y WiFi). Es un resumen: el machine-id no
/// debe salir del equipo.
pub fn server_id() -> String {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let machine = std::fs::read_to_string("/etc/machine-id").unwrap_or_else(|_| hostname());
        let mut hash = DefaultHasher::new();
        machine.trim().hash(&mut hash);
        format!("{:016x}", hash.finish())
    })
    .clone()
}

/// Lo que pregunta la tablet por broadcast UDP al puerto de Encaje.
pub const BEACON_ASK: &[u8] = b"ENCAJE?";

/// Contesta a las tablets que buscan este PC por broadcast UDP (mismo número
/// de puerto que el visor). Sirve en redes grandes (universidad, oficina:
/// /16–/20), donde probar equipo por equipo no acaba nunca, y cuando el PC
/// cambió de IP. Si el puerto UDP está ocupado o la red filtra broadcast, la
/// tablet sigue con la búsqueda TCP de siempre.
pub fn spawn_beacon(port: u16) {
    let Ok(socket) = std::net::UdpSocket::bind(("0.0.0.0", port)) else {
        tracing::debug!("sin respuesta por broadcast: el puerto UDP {port} está ocupado");
        return;
    };
    serve_beacon(socket, port);
}

fn serve_beacon(socket: std::net::UdpSocket, port: u16) {
    std::thread::Builder::new()
        .name("encaje-beacon".into())
        .spawn(move || {
            // La respuesta es siempre la misma: se arma una vez.
            let reply = serde_json::json!({ "encaje": 1, "id": server_id(), "name": hostname(), "port": port }).to_string();
            let mut limit = ReplyLimit::new(BEACON_RATE);
            let mut buf = [0u8; 64];
            loop {
                let (n, from) = match socket.recv_from(&mut buf) {
                    Ok(r) => r,
                    // Un error que se repite no debe dejar el hilo girando.
                    Err(_) => {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        continue;
                    }
                };
                if !buf[..n].starts_with(BEACON_ASK) || !limit.allow(std::time::Instant::now()) {
                    continue;
                }
                let _ = socket.send_to(reply.as_bytes(), from);
            }
        })
        .ok();
}

/// Respuestas por segundo, como mucho. Una tablet pregunta un par de veces
/// al buscar; sin tope, una inundación de preguntas (con remitente falso)
/// haría del PC un rebote que multiplica el tráfico contra otro equipo.
const BEACON_RATE: u32 = 50;

/// Cubeta de fichas: `rate` por segundo, con ráfagas de hasta `rate`.
struct ReplyLimit {
    rate: f64,
    tokens: f64,
    at: std::time::Instant,
}

impl ReplyLimit {
    fn new(rate: u32) -> Self {
        Self { rate: f64::from(rate), tokens: f64::from(rate), at: std::time::Instant::now() }
    }

    fn allow(&mut self, now: std::time::Instant) -> bool {
        let dt = now.saturating_duration_since(self.at).as_secs_f64();
        self.at = now;
        self.tokens = (self.tokens + dt * self.rate).min(self.rate);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_local_network() {
        let home = Ipv4Addr::new(192, 168, 0, 178);
        assert!(is_lan("eno1", home));
        assert!(is_lan("wlp4s0", home));
        assert!(!is_lan("docker0", Ipv4Addr::new(172, 17, 0, 1)));
        assert!(!is_lan("CloudflareWARP", Ipv4Addr::new(172, 16, 0, 2)));
        assert!(!is_lan("eno1", Ipv4Addr::new(8, 8, 8, 8)));
    }

    #[test]
    fn gateway_skips_the_vpn() {
        let routes = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
            CloudflareWARP\t00000000\t020010AC\t0003\t0\t0\t0\t00000000\n\
            wlp4s0\t00000000\t0100A8C0\t0003\t0\t0\t600\t00000000\n";
        assert_eq!(default_gateway(routes), Some(Ipv4Addr::new(192, 168, 0, 1)));
    }

    #[test]
    fn answers_the_beacon() {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        serve_beacon(socket, port);
        let ask = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        ask.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        ask.send_to(BEACON_ASK, ("127.0.0.1", port)).unwrap();
        let mut buf = [0u8; 512];
        let (n, _) = ask.recv_from(&mut buf).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&buf[..n]).unwrap();
        assert_eq!(v["id"].as_str(), Some(server_id().as_str()));
        assert_eq!(v["port"].as_u64(), Some(u64::from(port)));
    }

    #[test]
    fn the_beacon_survives_a_flood_and_caps_its_replies() {
        let socket = std::net::UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        serve_beacon(socket, port);
        let ask = std::net::UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        ask.set_read_timeout(Some(std::time::Duration::from_millis(300))).unwrap();
        // 20 000 paquetes: basura, demasiado largos y preguntas de verdad.
        let big = [b'x'; 1400];
        for i in 0..20_000u32 {
            let pkt: &[u8] = match i % 3 {
                0 => b"basura",
                1 => &big,
                _ => BEACON_ASK,
            };
            let _ = ask.send_to(pkt, ("127.0.0.1", port));
        }
        let mut buf = [0u8; 512];
        let mut replies = 0;
        while ask.recv_from(&mut buf).is_ok() {
            replies += 1;
        }
        // ~6 600 preguntas en un instante: solo la ráfaga permitida.
        assert!(replies > 0 && replies <= BEACON_RATE as usize + 5, "respondió {replies}");
        // Pasada la inundación, vuelve a contestar enseguida.
        std::thread::sleep(std::time::Duration::from_millis(200));
        ask.send_to(BEACON_ASK, ("127.0.0.1", port)).unwrap();
        let (n, _) = ask.recv_from(&mut buf).expect("sigue vivo");
        let v: serde_json::Value = serde_json::from_slice(&buf[..n]).unwrap();
        assert_eq!(v["port"].as_u64(), Some(u64::from(port)));
    }

    #[test]
    fn reply_limit_refills_over_time() {
        let t0 = std::time::Instant::now();
        let mut l = ReplyLimit::new(10);
        assert_eq!((0..30).filter(|_| l.allow(t0)).count(), 10);
        assert!(l.allow(t0 + std::time::Duration::from_millis(150)));
        assert_eq!((0..30).filter(|_| l.allow(t0 + std::time::Duration::from_secs(5))).count(), 10);
    }

    #[test]
    fn names_go_escaped_in_the_link() {
        assert_eq!(encode("PC de Ana"), "PC%20de%20Ana");
    }
}
