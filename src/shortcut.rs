//! Atajo de teclado global para abrir Encaje, por el portal
//! `org.freedesktop.portal.GlobalShortcuts` (KDE Plasma 6, GNOME 48+,
//! Hyprland…). La primera vez el escritorio muestra su propio diálogo para
//! que el usuario acepte o cambie la combinación; después la recuerda y se
//! cambia en los ajustes del sistema (`ConfigureShortcuts`).
//!
//! El atajo vive mientras viva la sesión del portal: lo tiene el borde, que
//! se queda abierto toda la sesión. La ventana de primeros pasos lo pide una
//! vez (con diálogo) y el borde lo vuelve a pedir en silencio al arrancar.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use zbus::message::Type as MsgType;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
/// Igual que el `.desktop` del menú (`encaje.desktop`): el escritorio toma de
/// ahí el nombre y el ícono que muestra en su diálogo.
const APP_ID: &str = "encaje";
/// Identificador del atajo dentro de Encaje.
pub const OPEN: &str = "abrir-encaje";
/// Combinación que se propone (formato de la especificación de atajos XDG).
/// Ctrl+Alt+E no la usa por defecto ni Plasma ni GNOME.
const PREFERRED: &str = "CTRL+ALT+e";

pub struct Shortcuts {
    conn: Connection,
    session: OwnedObjectPath,
}

/// `:1.234` → `1_234`, como lo usa el portal en las rutas de las peticiones.
fn sender_path(conn: &Connection) -> String {
    conn.unique_name().map(|n| n.trim_start_matches(':').replace('.', "_")).unwrap_or_default()
}

fn token(what: &str) -> String {
    format!("encaje_{what}_{}_{}", std::process::id(), rand_suffix())
}

fn rand_suffix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0) % 1_000_000_007
}

/// Hace una llamada que responde con una petición (`org.freedesktop.portal.Request`)
/// y espera su `Response`. `wait` es lo que se le da al usuario si hay diálogo.
async fn request<B>(conn: &Connection, method: &str, body: &B, handle: &str, wait: Duration) -> Result<HashMap<String, OwnedValue>>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let path = format!("{PATH}/request/{}/{handle}", sender_path(conn));
    let rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .interface("org.freedesktop.portal.Request")?
        .member("Response")?
        .path(path.as_str())?
        .build();
    // Suscribirse ANTES de llamar: la respuesta puede llegar enseguida.
    let mut stream = MessageStream::for_match_rule(rule, conn, None).await?;
    conn.call_method(Some(PORTAL), PATH, Some(IFACE), method, body).await.with_context(|| format!("{method} en el portal"))?;
    let msg = tokio::time::timeout(wait, stream.next())
        .await
        .with_context(|| format!("el portal no contestó {method}"))?
        .context("se cerró la conexión con el portal")??;
    let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize()?;
    match code {
        0 => Ok(results),
        1 => bail!("cancelado por el usuario"),
        _ => bail!("el portal rechazó {method}"),
    }
}

/// El texto del atajo que dio el escritorio («Ctrl+Alt+E»), si lo dio.
fn trigger_of(results: &HashMap<String, OwnedValue>) -> Option<String> {
    let list = results.get("shortcuts")?;
    let list: Vec<(String, HashMap<String, OwnedValue>)> = list.try_clone().ok()?.try_into().ok()?;
    let (_, props) = list.into_iter().find(|(id, _)| id == OPEN)?;
    let desc: String = props.get("trigger_description")?.try_clone().ok()?.try_into().ok()?;
    (!desc.trim().is_empty()).then_some(desc)
}

impl Shortcuts {
    /// Abre la sesión del portal y pide el atajo. Si el usuario todavía no lo
    /// eligió, el escritorio muestra su diálogo (por eso la espera larga).
    /// Devuelve también la combinación que quedó, si el escritorio la dice.
    pub async fn bind() -> Result<(Self, Option<String>)> {
        let conn = Connection::session().await?;
        // Fuera de Flatpak el portal no sabe qué app somos: hay que decírselo
        // antes de cualquier otra llamada (xdg-desktop-portal ≥ 1.19).
        let _ = conn
            .call_method(
                Some(PORTAL),
                PATH,
                Some("org.freedesktop.host.portal.Registry"),
                "Register",
                &(APP_ID, HashMap::<&str, Value>::new()),
            )
            .await;
        let handle = token("s");
        let opts: HashMap<&str, Value> =
            HashMap::from([("handle_token", Value::from(handle.as_str())), ("session_handle_token", Value::from(token("ss")))]);
        let res = request(&conn, "CreateSession", &(opts,), &handle, Duration::from_secs(10)).await?;
        let session: String = res
            .get("session_handle")
            .context("el portal no dio la sesión")?
            .try_clone()?
            .try_into()
            .context("sesión inválida")?;
        let session = OwnedObjectPath::try_from(session)?;

        let handle = token("b");
        let shortcut: HashMap<&str, Value> = HashMap::from([
            ("description", Value::from("Abrir Encaje")),
            ("preferred_trigger", Value::from(PREFERRED)),
        ]);
        let opts: HashMap<&str, Value> = HashMap::from([("handle_token", Value::from(handle.as_str()))]);
        let body = (&session, vec![(OPEN, shortcut)], "", opts);
        let res = request(&conn, "BindShortcuts", &body, &handle, Duration::from_secs(300)).await?;
        let trigger = trigger_of(&res);
        Ok((Self { conn, session }, trigger))
    }

    /// Llama a `on_press` cada vez que se pulsa el atajo. No vuelve mientras
    /// la sesión siga viva.
    pub async fn listen(&self, mut on_press: impl FnMut()) -> Result<()> {
        let rule = MatchRule::builder().msg_type(MsgType::Signal).interface(IFACE)?.member("Activated")?.build();
        let mut stream = MessageStream::for_match_rule(rule, &self.conn, None).await?;
        while let Some(msg) = stream.next().await {
            let Ok(msg) = msg else { continue };
            let Ok((session, id, _ts, _opts)) =
                msg.body().deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
            else {
                continue;
            };
            if session == self.session && id == OPEN {
                on_press();
            }
        }
        Ok(())
    }
}

/// Abre los ajustes de atajos del escritorio en el de Encaje (portal v2).
pub async fn configure() -> Result<()> {
    let (s, _) = Shortcuts::bind().await?;
    let opts: HashMap<&str, Value> = HashMap::new();
    s.conn.call_method(Some(PORTAL), PATH, Some(IFACE), "ConfigureShortcuts", &(&s.session, "", opts)).await?;
    // La sesión se cierra al soltar la conexión: dar tiempo a que se abra.
    tokio::time::sleep(Duration::from_secs(2)).await;
    Ok(())
}

/// Prefs del borde: la combinación que dio el escritorio, para mostrarla.
pub fn remember(trigger: Option<&str>) {
    if let Some(t) = trigger {
        crate::notch::set_pref_pub("atajo", serde_json::json!(t));
    }
}

/// `encaje --atajo`: pide el atajo (con diálogo si hace falta) y dice cuál quedó.
pub fn run_cli() -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let (_s, trigger) = Shortcuts::bind().await?;
        remember(trigger.as_deref());
        println!("{}", trigger.unwrap_or_else(|| "(el escritorio no dijo la combinación)".into()));
        Ok(())
    })
}
