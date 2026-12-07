// El borde de Encaje, para GNOME Shell.
//
// Como las pestañas de Sync Tablet que se abren al acercar el lápiz: arriba al
// centro, sobre la barra, hay solo una rayita casi invisible. Al dejar el
// ratón en ella baja una franja negra sobre la barra y, pegada debajo, la
// ventana de Encaje (`encaje --notch --hover`); al sacar el ratón se pliega.
// GNOME dibuja la barra encima de cualquier ventana, por eso la franja la
// dibuja esta extensión y la ventana empieza justo debajo.
//
// Nunca agarra el ratón ni el teclado (nada de pushModal): no puede congelar
// el escritorio. Lo que cambie en la ventana no obliga a cerrar sesión.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import St from 'gi://St';
import Clutter from 'gi://Clutter';
import Shell from 'gi://Shell';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const POLL_SECONDS = 4;
const TOAST_MS = 3200;
const EASE_MS = 220;
/** La rayita en reposo y la zona (invisible, más ancha) que la despierta. */
const HANDLE = [56, 3];
const ZONE_W = 200;
/** Lo que hay que dejar el ratón en el borde para que abra (no abrir de paso). */
const DWELL_MS = 160;
/** Ancho de la ventana de Encaje (W_OPEN en notch.rs). */
const OPEN_W = 480;
const TOAST_W = 320;

function encajeBinary() {
    // ~/.config/encaje/notch.json → {"encaje": "/ruta/a/encaje"} (para pruebas).
    try {
        const path = GLib.build_filenamev([GLib.get_user_config_dir(), 'encaje', 'notch.json']);
        const [ok, bytes] = GLib.file_get_contents(path);
        if (ok) {
            const conf = JSON.parse(new TextDecoder().decode(bytes));
            if (conf.encaje && GLib.file_test(conf.encaje, GLib.FileTest.IS_EXECUTABLE))
                return conf.encaje;
        }
    } catch (_) {}
    const local = GLib.build_filenamev([GLib.get_home_dir(), '.local', 'bin', 'encaje']);
    if (GLib.file_test(local, GLib.FileTest.IS_EXECUTABLE))
        return local;
    return GLib.find_program_in_path('encaje');
}

/** Corre `encaje ARGS` y devuelve su salida (o null si falló). */
function run(args) {
    const bin = encajeBinary();
    if (!bin)
        return Promise.resolve(null);
    return new Promise(resolve => {
        try {
            const p = Gio.Subprocess.new([bin, ...args],
                Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE);
            p.communicate_utf8_async(null, null, (proc, res) => {
                try {
                    const [, out] = proc.communicate_utf8_finish(res);
                    resolve(proc.get_successful() ? out : null);
                } catch (_) {
                    resolve(null);
                }
            });
        } catch (_) {
            resolve(null);
        }
    });
}

class Edge {
    constructor() {
        this._devices = [];
        this._polledOnce = false;
        this._integrated = new Set();
        this._toastTimer = 0;
        this._dwellId = 0;
        this._child = null;

        // La franja que cae sobre la barra (al abrir y en los avisos).
        this._neck = new St.Widget({
            style_class: 'encaje-neck',
            clip_to_allocation: true,
            layout_manager: new Clutter.BinLayout(),
            visible: false,
            width: HANDLE[0],
            height: HANDLE[1],
        });
        // La zona del borde, con la rayita adentro.
        this._handle = new St.Widget({style_class: 'encaje-handle none', width: HANDLE[0], height: HANDLE[1],
            x_align: Clutter.ActorAlign.CENTER, y_align: Clutter.ActorAlign.START});
        this._zone = new St.Widget({
            reactive: true,
            track_hover: true,
            layout_manager: new Clutter.BinLayout(),
            width: ZONE_W,
            height: HANDLE[1],
        });
        this._zone.add_child(this._handle);
        this._zone.connect('notify::hover', () => this._hovered());
        this._zone.connect('button-release-event', () => {
            this._open();
            return Clutter.EVENT_STOP;
        });
        Main.layoutManager.addTopChrome(this._neck, {trackFullscreen: true});
        Main.layoutManager.addTopChrome(this._zone, {trackFullscreen: true});
        this._monitorsId = Main.layoutManager.connect('monitors-changed', () => this._place());
        this._neck.connect('notify::width', () => this._place());
        this._place();

        this._poll();
        this._pollId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, POLL_SECONDS, () => {
            this._poll();
            return GLib.SOURCE_CONTINUE;
        });
    }

    destroy() {
        for (const id of [this._pollId, this._toastTimer, this._dwellId])
            if (id)
                GLib.source_remove(id);
        Main.layoutManager.disconnect(this._monitorsId);
        this._child?.send_signal(15);
        this._zone.destroy();
        this._neck.destroy();
    }

    _place() {
        const m = Main.layoutManager.primaryMonitor;
        if (!m)
            return;
        this._zone.set_position(Math.round(m.x + (m.width - ZONE_W) / 2), m.y);
        this._neck.set_position(Math.round(m.x + (m.width - this._neck.width) / 2), m.y);
    }

    _hovered() {
        if (this._dwellId) {
            GLib.source_remove(this._dwellId);
            this._dwellId = 0;
        }
        if (!this._zone.hover)
            return;
        this._dwellId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, DWELL_MS, () => {
            this._dwellId = 0;
            if (this._zone.hover)
                this._open();
            return GLib.SOURCE_REMOVE;
        });
    }

    _barHeight() {
        return Main.layoutManager.panelBox.visible ? Main.panel.height : 0;
    }

    _drop(w, h) {
        this._handle.opacity = 0;
        this._neck.show();
        this._neck.ease({width: w, height: h, duration: EASE_MS, mode: Clutter.AnimationMode.EASE_OUT_QUAD});
    }

    _retract() {
        this._neck.ease({
            width: HANDLE[0], height: HANDLE[1], duration: EASE_MS, mode: Clutter.AnimationMode.EASE_IN_QUAD,
            onComplete: () => {
                if (!this._child && !this._toastTimer) {
                    this._neck.destroy_all_children();
                    this._neck.hide();
                    this._handle.opacity = 255;
                }
            },
        });
    }

    /** Baja la franja y abre la ventana de Encaje pegada debajo. */
    _open() {
        if (this._child)
            return;
        const bin = encajeBinary();
        if (!bin)
            return;
        if (this._toastTimer) {
            GLib.source_remove(this._toastTimer);
            this._toastTimer = 0;
        }
        this._neck.destroy_all_children();
        const m = Main.layoutManager.primaryMonitor;
        const h = this._barHeight();
        this._drop(OPEN_W, h);
        try {
            this._child = Gio.Subprocess.new([bin, '--notch', '--hover', '--en', `${Math.round(m.x + m.width / 2)},${m.y + h}`],
                Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE);
            this._child.wait_async(null, () => {
                this._child = null;
                this._retract();
            });
        } catch (e) {
            console.log(`encaje-notch: ${e}`);
            this._child = null;
            this._retract();
        }
    }

    async _poll() {
        const out = await run(['--estado']);
        if (out === null)
            return;
        let now;
        try {
            now = JSON.parse(out);
        } catch (_) {
            return;
        }
        const before = new Map(this._devices.map(d => [d.serial, d]));
        const after = new Map(now.map(d => [d.serial, d]));
        if (this._polledOnce) {
            for (const d of now) {
                const old = before.get(d.serial);
                if (!old)
                    this._toast(d.tablet ? 'tablet-symbolic' : 'phone-symbolic', `${d.name} conectado`, d.via === 'usb' ? 'Por cable' : 'Por WiFi', true);
                else if (d.battery !== null && d.battery <= 15 && !d.charging && (old.battery > 15 || old.charging))
                    this._toast('battery-caution-symbolic', `${d.name}: ${d.battery} %`, 'Batería baja');
            }
            for (const d of this._devices) {
                if (!after.has(d.serial))
                    this._toast(d.tablet ? 'tablet-symbolic' : 'phone-symbolic', `${d.name} desconectado`, 'Lejos');
            }
        }
        this._polledOnce = true;
        this._devices = now;
        // La rayita: gris sin aparatos, verde azulado con alguno.
        this._handle.style_class = `encaje-handle ${now.length ? (now.every(d => d.via === 'wifi') ? 'wifi' : 'on') : 'none'}`;
        // Las apps de cada aparato, al menú y al dock (una vez por sesión y aparato).
        if (now.some(d => !this._integrated.has(d.serial))) {
            now.forEach(d => this._integrated.add(d.serial));
            run(['--integrar']);
        }
    }

    /** Un aviso: la franja baja unos segundos sobre la barra con el texto. */
    _toast(iconName, title, sub, accent = false) {
        if (this._child)
            return;
        const row = new St.BoxLayout({style_class: 'encaje-toast', x_align: Clutter.ActorAlign.CENTER, y_align: Clutter.ActorAlign.CENTER});
        row.add_child(new St.Icon({icon_name: iconName, style_class: `encaje-toast-icon${accent ? ' accent' : ''}`, y_align: Clutter.ActorAlign.CENTER}));
        row.add_child(new St.Label({text: title, style_class: 'encaje-toast-title', y_align: Clutter.ActorAlign.CENTER}));
        if (sub)
            row.add_child(new St.Label({text: sub, style_class: 'encaje-toast-sub', y_align: Clutter.ActorAlign.CENTER}));
        this._neck.destroy_all_children();
        this._neck.add_child(row);
        this._drop(TOAST_W, Math.max(this._barHeight(), 28));
        if (this._toastTimer)
            GLib.source_remove(this._toastTimer);
        this._toastTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, TOAST_MS, () => {
            this._toastTimer = 0;
            this._retract();
            return GLib.SOURCE_REMOVE;
        });
    }

    // Para probar sin tocar nada (ENCAJE_NOTCH_DEMO=carpeta): capturas.
    async demo(dir) {
        const wait = ms => new Promise(r => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            r();
            return GLib.SOURCE_REMOVE;
        }));
        const shot = name => new Promise(resolve => {
            const file = Gio.File.new_for_path(`${dir}/${name}.png`);
            const stream = file.replace(null, false, Gio.FileCreateFlags.NONE, null);
            new Shell.Screenshot().screenshot(false, stream, (o, res) => {
                try {
                    o.screenshot_finish(res);
                } catch (e) {
                    console.log(`encaje demo: ${e}`);
                }
                stream.close(null);
                resolve();
            });
        });
        Main.overview.hide();
        await wait(6000);
        await shot('1-reposo');
        this._toast('tablet-symbolic', "Steven's Tab S8+ conectado", 'Por cable', true);
        await wait(600);
        await shot('2-aviso');
        await wait(TOAST_MS + 500);
        this._open();
        await wait(2500);
        await shot('3-abierto');
        GLib.file_set_contents(`${dir}/listo`, 'ok');
    }
}

export default class EncajeNotchExtension extends Extension {
    enable() {
        this._edge = new Edge();
        const demo = GLib.getenv('ENCAJE_NOTCH_DEMO');
        if (demo)
            this._edge.demo(demo).catch(e => GLib.file_set_contents(`${demo}/error`, `${e}\n${e.stack}`));
    }

    disable() {
        this._edge?.destroy();
        this._edge = null;
    }
}
