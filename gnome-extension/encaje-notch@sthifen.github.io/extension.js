// La pastilla del notch de Encaje, para GNOME Shell.
//
// A propósito, esto es lo mínimo: una pastilla negra en la barra, junto al
// reloj, con un punto por aparato, que se estira unos segundos para avisar. Nunca agarra el
// ratón ni el teclado (nada de pushModal), así que no puede congelar el
// escritorio. Al hacerle clic lanza `encaje --notch`, una ventana normal que
// tiene todo lo demás: lo que cambie ahí no obliga a cerrar sesión.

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
const IDLE = [52, 22];
const TOAST = [300, 22];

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

class Pill {
    constructor() {
        this._devices = [];
        this._polledOnce = false;
        this._integrated = new Set();
        this._toastTimer = 0;

        this._island = new St.Widget({
            style_class: 'encaje-island',
            reactive: true,
            track_hover: true,
            clip_to_allocation: true,
            layout_manager: new Clutter.BinLayout(),
            width: IDLE[0],
            height: IDLE[1],
        });
        this._island.connect('button-release-event', () => {
            this._openNotch();
            return Clutter.EVENT_STOP;
        });
        // En la barra, a la derecha del reloj: nunca tapa ventanas.
        const center = Main.panel._centerBox;
        const clock = Main.panel.statusArea.dateMenu?.container;
        const at = clock ? center.get_children().indexOf(clock) + 1 : center.get_n_children();
        this._wrap = new St.Bin({style_class: 'encaje-wrap', y_align: Clutter.ActorAlign.CENTER, child: this._island});
        center.insert_child_at_index(this._wrap, at);
        this._showIdle();

        this._poll();
        this._pollId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, POLL_SECONDS, () => {
            this._poll();
            return GLib.SOURCE_CONTINUE;
        });
    }

    destroy() {
        if (this._pollId)
            GLib.source_remove(this._pollId);
        if (this._toastTimer)
            GLib.source_remove(this._toastTimer);
        this._wrap.destroy();
    }

    /** El notch abierto es una ventana de Encaje, pegada a la pastilla. */
    _openNotch() {
        const bin = encajeBinary();
        if (!bin)
            return;
        // Centro de la pastilla y el borde de abajo de la barra.
        const [px] = this._island.get_transformed_position();
        const box = Main.layoutManager.panelBox;
        const x = Math.round(px + this._island.width / 2);
        const y = Math.round(box.y + box.height + 4);
        try {
            Gio.Subprocess.new([bin, '--notch', '--en', `${x},${y}`],
                Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE);
        } catch (e) {
            console.log(`encaje-notch: ${e}`);
        }
        if (this._toastTimer) {
            GLib.source_remove(this._toastTimer);
            this._toastTimer = 0;
        }
        this._showIdle();
    }

    _resize(w, h) {
        this._island.ease({width: w, height: h, duration: EASE_MS, mode: Clutter.AnimationMode.EASE_OUT_QUAD});
    }

    _setContent(actor) {
        this._island.destroy_all_children();
        this._island.add_child(actor);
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
        const changed = JSON.stringify(now.map(d => [d.serial, d.via])) !== JSON.stringify(this._devices.map(d => [d.serial, d.via]));
        this._devices = now;
        // Las apps de cada aparato, al menú y al dock (una vez por sesión y aparato).
        if (now.some(d => !this._integrated.has(d.serial))) {
            now.forEach(d => this._integrated.add(d.serial));
            run(['--integrar']);
        }
        if (changed && !this._toastTimer)
            this._showIdle();
    }

    _showIdle() {
        const dots = new St.BoxLayout({style_class: 'encaje-dots', x_align: Clutter.ActorAlign.CENTER, y_align: Clutter.ActorAlign.CENTER});
        if (!this._devices.length)
            dots.add_child(new St.Widget({style_class: 'encaje-dot none'}));
        for (const d of this._devices)
            dots.add_child(new St.Widget({style_class: `encaje-dot ${d.via === 'wifi' ? 'wifi' : ''}`}));
        this._setContent(dots);
        this._resize(...IDLE);
    }

    _toast(iconName, title, sub, accent = false) {
        const row = new St.BoxLayout({style_class: 'encaje-toast', x_expand: true, y_align: Clutter.ActorAlign.CENTER});
        row.add_child(new St.Icon({icon_name: iconName, style_class: `encaje-toast-icon${accent ? ' accent' : ''}`, y_align: Clutter.ActorAlign.CENTER}));
        row.add_child(new St.Label({text: title, style_class: 'encaje-toast-title', y_align: Clutter.ActorAlign.CENTER}));
        if (sub)
            row.add_child(new St.Label({text: sub, style_class: 'encaje-toast-sub', y_align: Clutter.ActorAlign.CENTER}));
        this._setContent(row);
        this._resize(...TOAST);
        if (this._toastTimer)
            GLib.source_remove(this._toastTimer);
        this._toastTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, TOAST_MS, () => {
            this._toastTimer = 0;
            this._showIdle();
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
        await wait(6000);
        await shot('1-reposo');
        this._toast('tablet-symbolic', "Steven's Tab S8+ conectado", 'Por cable', true);
        await wait(600);
        await shot('2-aviso');
        GLib.file_set_contents(`${dir}/listo`, 'ok');
    }
}

export default class EncajeNotchExtension extends Extension {
    enable() {
        this._pill = new Pill();
        const demo = GLib.getenv('ENCAJE_NOTCH_DEMO');
        if (demo)
            this._pill.demo(demo).catch(e => GLib.file_set_contents(`${demo}/error`, `${e}\n${e.stack}`));
    }

    disable() {
        this._pill?.destroy();
        this._pill = null;
    }
}
