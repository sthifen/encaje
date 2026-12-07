//! Las notificaciones del celular, para mostrarlas en el borde.
//!
//! Como shell, `dumpsys notification --noredact` da todas las notificaciones
//! activas con su título y texto, sin pedir acceso a las notificaciones en el
//! celular. Se consulta cada pocos segundos y solo se avisa de lo que llegó
//! después de la primera consulta (lo que ya estaba no se repite).

use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};

/// Una notificación nueva.
pub struct Note {
    pub package: String,
    pub title: String,
    pub text: String,
    pub call: bool,
    at: u64,
}

#[derive(Debug, Default, PartialEq)]
struct Record {
    key: String,
    package: String,
    importance: i32,
    flags: String,
    category: String,
    title: Option<String>,
    text: Option<String>,
    updated: u64,
}

/// Apps que no se muestran: el sistema y Encaje mismo.
const QUIET: &[&str] = &["android", "com.android.systemui", "dev.encaje"];

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let at = line.find(name)? + name.len();
    let rest = &line[at..];
    Some(rest.split([' ', ')']).next().unwrap_or(rest))
}

/// `android.title=String (Hola)` → `Hola`. Solo la primera línea del texto.
fn extra(line: &str) -> Option<String> {
    let (_, v) = line.split_once('=')?;
    let v = v.trim();
    if v == "null" {
        return None;
    }
    let v = v.split_once(" (").map(|(_, v)| v).unwrap_or(v);
    let v = v.strip_suffix(')').unwrap_or(v).trim();
    (!v.is_empty()).then(|| v.to_owned())
}

fn parse(dump: &str) -> Vec<Record> {
    let mut out: Vec<Record> = Vec::new();
    let mut in_list = false;
    for line in dump.lines() {
        if line.starts_with("  ") && !line.starts_with("   ") {
            in_list = line.trim() == "Notification List:";
            continue;
        }
        if !in_list {
            continue;
        }
        let t = line.trim_start();
        if t.starts_with("NotificationRecord(") {
            let key = line.split(" key=").nth(1).and_then(|k| k.split(": Notification(").next()).unwrap_or_default();
            let notif = line.split(": Notification(").nth(1).unwrap_or_default();
            out.push(Record {
                key: key.to_owned(),
                package: field(line, "pkg=").unwrap_or_default().to_owned(),
                importance: field(line, "importance=").and_then(|i| i.parse().ok()).unwrap_or(0),
                flags: field(notif, " flags=").unwrap_or_default().to_owned(),
                category: field(notif, " category=").unwrap_or_default().to_owned(),
                ..Default::default()
            });
            continue;
        }
        let Some(r) = out.last_mut() else { continue };
        // La primera vez que aparece (después vienen versiones públicas).
        if t.starts_with("android.title=") && r.title.is_none() {
            r.title = extra(t).or(Some(String::new()));
        } else if t.starts_with("android.text=") && r.text.is_none() {
            r.text = extra(t).or(Some(String::new()));
        } else if let Some(v) = t.strip_prefix("mUpdateTimeMs=") {
            r.updated = v.split('(').next().and_then(|n| n.parse().ok()).unwrap_or(0);
        }
    }
    out
}

/// Lo que ya se vio de cada aparato.
#[derive(Default)]
pub struct Watcher {
    seen: HashMap<String, (u64, HashSet<String>)>,
}

impl Watcher {
    /// Las notificaciones nuevas del aparato desde la última vez.
    pub fn poll(&mut self, serial: &str) -> Vec<Note> {
        let Some(dump) = dumpsys(serial) else { return Vec::new() };
        let records = parse(&dump);
        if records.is_empty() {
            return Vec::new();
        }
        let newest = records.iter().map(|r| r.updated).max().unwrap_or(0);
        let keys: HashSet<String> = records.iter().map(|r| r.key.clone()).collect();
        let Some((mark, before)) = self.seen.get(serial) else {
            self.seen.insert(serial.to_owned(), (newest, keys));
            return Vec::new();
        };
        let notes = fresh(&records, *mark, before);
        self.seen.insert(serial.to_owned(), ((*mark).max(newest), keys));
        notes
    }

    pub fn forget(&mut self, serial: &str) {
        self.seen.remove(serial);
    }
}

fn fresh(records: &[Record], mark: u64, before: &HashSet<String>) -> Vec<Note> {
    let mut notes: Vec<Note> = Vec::new();
    for r in records.iter().filter(|r| r.updated > mark) {
        let has = |f: &str| r.flags.split('|').any(|x| x == f);
        let call = r.category == "call";
        if QUIET.contains(&r.package.as_str()) || has("GROUP_SUMMARY") {
            continue;
        }
        if call {
            // Solo cuando empieza a sonar; después se actualiza el contador.
            if before.contains(&r.key) {
                continue;
            }
        } else if r.importance < 3 || has("ONGOING_EVENT") || has("FOREGROUND_SERVICE") || has("SILENT") {
            continue;
        } else if has("ONLY_ALERT_ONCE") && before.contains(&r.key) {
            continue;
        }
        let title = r.title.clone().unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        notes.push(Note { package: r.package.clone(), title, text: r.text.clone().unwrap_or_default(), call, at: r.updated });
    }
    // Varias de un golpe: quedan las 3 más recientes, la última al final.
    notes.sort_by_key(|n| n.at);
    if notes.len() > 3 {
        notes.drain(..notes.len() - 3);
    }
    notes
}

fn dumpsys(serial: &str) -> Option<String> {
    let out = Command::new("adb")
        .args(["-s", serial, "shell", "dumpsys notification --noredact | sed -n '/^  Notification List:/,/^  [A-Za-z]/p'"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = "Current Notification Manager state:
  Notification List:
    NotificationRecord(0x0ed6efd2: pkg=com.discord user=UserHandle{0} id=8761 tag=null importance=3 key=0|com.discord|8761|null|10330: Notification(channel=mediaConnections flags=ONGOING_EVENT|FOREGROUND_SERVICE|SILENT color=0xff5865f2 vis=PRIVATE))
            extras={
                android.title=String (Voice Connected)
                android.text=String (lauche)
      mUpdateTimeMs=200(2026-11-29 18:29:18.518-0600)
    NotificationRecord(0x0f6dc8af: pkg=com.whatsapp user=UserHandle{0} id=1 tag=x importance=4 key=0|com.whatsapp|1|x|10100: Notification(channel=msg flags=ONLY_ALERT_ONCE|AUTO_CANCEL category=msg vis=PRIVATE))
                android.title=String (Mamá)
                android.text=String (¿Ya comiste?
segunda línea)
                android.title=String (Otra versión)
      mUpdateTimeMs=300(2026-11-29)
    NotificationRecord(0x1: pkg=com.samsung.android.incallui user=UserHandle{0} id=2 tag=null importance=5 key=0|incall|2|null|1: Notification(channel=call flags=ONGOING_EVENT|FOREGROUND_SERVICE category=call vis=PUBLIC))
                android.title=String (Papá)
                android.text=null
      mUpdateTimeMs=310(2026-11-29)
  TimeoutPendingIntent:
    NotificationRecord(0x9: pkg=no importance=5 key=zz: Notification(flags=0))
";

    #[test]
    fn parses_records() {
        let r = parse(DUMP);
        assert_eq!(r.len(), 3);
        assert_eq!(r[1].package, "com.whatsapp");
        assert_eq!(r[1].key, "0|com.whatsapp|1|x|10100");
        assert_eq!(r[1].title.as_deref(), Some("Mamá"));
        assert_eq!(r[1].text.as_deref(), Some("¿Ya comiste?"));
        assert_eq!(r[1].updated, 300);
        assert_eq!(r[2].category, "call");
        assert!(r[0].flags.contains("SILENT"));
    }

    #[test]
    fn only_new_and_visible() {
        let r = parse(DUMP);
        let n = fresh(&r, 100, &HashSet::new());
        let titles: Vec<_> = n.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(titles, ["Mamá", "Papá"]);
        assert!(n[1].call);
        // Ya vistas: la llamada en curso y el mensaje que no vuelve a sonar.
        let seen: HashSet<String> = r.iter().map(|r| r.key.clone()).collect();
        assert!(fresh(&r, 100, &seen).is_empty());
        assert!(fresh(&r, 400, &HashSet::new()).is_empty());
    }
}
