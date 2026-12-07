//! ¿Deja el cortafuegos del PC que la tablet llegue por WiFi?
//!
//! Por cable no importa (adb reverse entra por localhost), pero por WiFi la
//! tablet abre una conexión TCP al puerto de Encaje. Fedora Workstation abre
//! los puertos altos de fábrica; otras distros (Fedora KDE/Server, openSUSE,
//! Ubuntu o Mint con ufw activado…) no, y entonces la tablet lee el QR pero no
//! conecta. Aquí se mira firewalld y ufw y se ofrece abrir los puertos de
//! Encaje (el principal y los de los monitores extra) con pkexec.

use std::process::Command;

/// Qué cortafuegos cierra el paso y cómo abrirlo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    /// firewalld activo y estas zonas (con interfaces de la red local) no
    /// dejan pasar el puerto.
    Firewalld { zones: Vec<String> },
    /// ufw activo. Sus reglas sólo las lee root: no se sabe si el puerto está
    /// abierto, así que se ofrece abrirlo por si acaso.
    Ufw,
}

impl Blocked {
    /// Una línea para la persona.
    pub fn explain(&self) -> String {
        match self {
            Blocked::Firewalld { .. } => "El cortafuegos del PC (firewalld) no deja entrar a la tablet por WiFi.".into(),
            Blocked::Ufw => "El cortafuegos del PC (ufw) está activo y puede no dejar entrar a la tablet por WiFi.".into(),
        }
    }

    /// El comando equivalente, para quien prefiera escribirlo.
    pub fn command(&self, port: u16) -> String {
        let (first, last) = range(port);
        match self {
            Blocked::Firewalld { zones } => zones
                .iter()
                .map(|z| format!("sudo firewall-cmd --zone={z} --permanent --add-port={first}-{last}/tcp --add-port={first}/udp && sudo firewall-cmd --reload"))
                .collect::<Vec<_>>()
                .join("\n"),
            Blocked::Ufw => format!("sudo ufw allow {first}:{last}/tcp && sudo ufw allow {first}/udp"),
        }
    }
}

/// Los puertos de Encaje: el principal y los de los monitores extra.
pub fn range(port: u16) -> (u16, u16) {
    let extras = crate::extras::ports(port);
    (port, extras.iter().copied().max().unwrap_or(port).max(port))
}

/// `None` si no hay cortafuegos que estorbe (o no se reconoce).
pub fn check(port: u16) -> Option<Blocked> {
    if let Some(zones) = firewalld_closed_zones(port) {
        return (!zones.is_empty()).then_some(Blocked::Firewalld { zones });
    }
    ufw_active().then_some(Blocked::Ufw)
}

/// Abre los puertos pidiendo la contraseña con pkexec. Bloquea hasta que la
/// persona responde.
pub fn open(port: u16, blocked: &Blocked) -> anyhow::Result<()> {
    let (first, last) = range(port);
    let script = match blocked {
        Blocked::Firewalld { zones } => zones
            .iter()
            .map(|z| {
                let z = shell_word(z);
                format!("firewall-cmd --zone={z} --add-port={first}-{last}/tcp --add-port={first}/udp && firewall-cmd --zone={z} --permanent --add-port={first}-{last}/tcp --add-port={first}/udp")
            })
            .collect::<Vec<_>>()
            .join(" && "),
        Blocked::Ufw => format!("ufw allow {first}:{last}/tcp && ufw allow {first}/udp"),
    };
    let status = Command::new("pkexec").args(["sh", "-c", &script]).status()?;
    anyhow::ensure!(status.success(), "no se abrió el cortafuegos ({status})");
    Ok(())
}

/// Zonas activas de firewalld, con interfaces de la red local, que no dejan
/// pasar `port`. `None` si firewalld no está en marcha.
fn firewalld_closed_zones(port: u16) -> Option<Vec<String>> {
    let state = run("firewall-cmd", &["--state"])?;
    if state.trim() != "running" {
        return None;
    }
    let active = run("firewall-cmd", &["--get-active-zones"])?;
    let mut closed = Vec::new();
    for zone in lan_zones(&active) {
        let ports = run("firewall-cmd", &[&format!("--zone={zone}"), "--list-ports"]).unwrap_or_default();
        let services = run("firewall-cmd", &[&format!("--zone={zone}"), "--list-services"]).unwrap_or_default();
        let target = run("firewall-cmd", &["--permanent", &format!("--zone={zone}"), "--get-target"]).unwrap_or_default();
        if target.trim() == "ACCEPT" || ports_allow(&ports, port) || services.split_whitespace().any(|s| s == "encaje") {
            continue;
        }
        closed.push(zone);
    }
    Some(closed)
}

/// De la salida de `--get-active-zones`, las zonas que tienen alguna
/// interfaz de la red local (no docker, VPN, máquinas virtuales…).
fn lan_zones(active: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut zone: Option<String> = None;
    for line in active.lines() {
        if !line.starts_with(char::is_whitespace) {
            zone = line.split_whitespace().next().map(str::to_owned);
            continue;
        }
        let Some(rest) = line.trim().strip_prefix("interfaces:") else { continue };
        if rest.split_whitespace().any(crate::lan::is_lan_interface) {
            if let Some(z) = zone.take() {
                out.push(z);
            }
        }
    }
    out
}

/// ¿Alguna entrada de `--list-ports` ("8787/tcp 1025-65535/tcp …") cubre
/// el puerto por TCP?
fn ports_allow(list: &str, port: u16) -> bool {
    list.split_whitespace().any(|entry| {
        let Some((range, proto)) = entry.split_once('/') else { return false };
        if proto != "tcp" {
            return false;
        }
        let (a, b) = range.split_once('-').unwrap_or((range, range));
        matches!((a.parse::<u16>(), b.parse::<u16>()), (Ok(a), Ok(b)) if a <= port && port <= b)
    })
}

/// ufw cuenta como activo si su servicio corre y su configuración dice
/// ENABLED=yes (las reglas sólo las lee root).
fn ufw_active() -> bool {
    let enabled = std::fs::read_to_string("/etc/ufw/ufw.conf")
        .map(|c| c.lines().any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes")))
        .unwrap_or(false);
    enabled && run("systemctl", &["is-active", "ufw"]).is_some_and(|s| s.trim() == "active")
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Las zonas vienen de firewalld, pero van dentro de un `sh -c` con root.
fn shell_word(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_port_lists() {
        assert!(ports_allow("1025-65535/tcp 1025-65535/udp", 8787));
        assert!(ports_allow("8787-8793/tcp", 8787));
        assert!(ports_allow("22/tcp 8787/tcp", 8787));
        assert!(!ports_allow("8787/udp", 8787));
        assert!(!ports_allow("", 8787));
        assert!(!ports_allow("9000-9100/tcp", 8787));
    }

    #[test]
    fn only_zones_of_the_local_network() {
        let active = "FedoraWorkstation (default)\n  interfaces: eno1 wlp4s0\ndocker\n  interfaces: docker0\n\
                      trusted\n  interfaces: CloudflareWARP\n";
        assert_eq!(lan_zones(active), vec!["FedoraWorkstation".to_owned()]);
    }

    #[test]
    fn zone_names_stay_harmless() {
        assert_eq!(shell_word("public; rm -rf /"), "publicrm-rf");
    }

    #[test]
    fn covers_the_extra_monitors() {
        assert_eq!(range(8787), (8787, 8792));
    }
}
