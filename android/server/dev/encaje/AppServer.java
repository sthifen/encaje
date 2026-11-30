package dev.encaje;

import android.content.ComponentName;
import android.content.Context;
import android.content.ContextWrapper;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaFormat;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.os.Build;
import android.os.Looper;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Surface;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.List;

/**
 * Una app del celular en una ventana del PC.
 *
 * Lo lanza el PC por adb ({@code app_process}, con permisos de shell):
 * crea una pantalla virtual propia, abre ahí la app pedida, codifica esa
 * pantalla en H.264 y la manda por un socket local (el PC llega con
 * {@code adb forward}). Lo que llega por el mismo socket (toques, rueda,
 * teclas, texto) se inyecta en esa pantalla, no en la del celular: la
 * pantalla física puede seguir apagada.
 *
 *   AppServer --list                       las apps que se pueden abrir
 *   AppServer SOCKET PAQUETE ANCHO ALTO DPI
 *
 * Mensajes al PC: [u8 tipo] … · 1 info (u32 ancho, u32 alto) · 2 vídeo
 * (u8 config, u64 pts µs, u32 largo, bytes Annex-B) · 3 la app se cerró ·
 * 4 la app giró la pantalla (u8 rotación 0–3).
 * Del PC: 1 toque (u8 acción 0/1/2 = abajo/arriba/mover, f32 x, f32 y) ·
 * 2 rueda (f32 x, f32 y, f32 vertical, f32 horizontal) · 3 tecla (u8 0/1
 * abajo/arriba, i32 código, i32 meta) · 4 texto (u16 largo, UTF-8) ·
 * 5 nuevo tamaño de la ventana (u32 ancho, u32 alto): la pantalla virtual
 * cambia de tamaño y la app se reacomoda (así se pone en horizontal).
 */
public final class AppServer {
    private static final int OUT_INFO = 1, OUT_VIDEO = 2, OUT_GONE = 3, OUT_ROTATION = 4;
    private static final int IN_TOUCH = 1, IN_SCROLL = 2, IN_KEY = 3, IN_TEXT = 4, IN_RESIZE = 5;

    // DisplayManager.VIRTUAL_DISPLAY_FLAG_* (varias son ocultas).
    private static final int PUBLIC = 1, OWN_CONTENT_ONLY = 1 << 3, SUPPORTS_TOUCH = 1 << 6,
            ROTATES_WITH_CONTENT = 1 << 7, DESTROY_CONTENT_ON_REMOVAL = 1 << 8, TRUSTED = 1 << 10,
            OWN_DISPLAY_GROUP = 1 << 11, ALWAYS_UNLOCKED = 1 << 12, TOUCH_FEEDBACK_DISABLED = 1 << 13,
            OWN_FOCUS = 1 << 14, DEVICE_DISPLAY_GROUP = 1 << 15;

    private static Context context;
    private static VirtualDisplay display;
    private static int displayId;
    private static Object inputManager;
    private static Method inject, setDisplayId;
    private static long downTime;
    private static DataOutputStream out;
    private static MediaCodec codec;
    private static Surface surface;
    private static int dpi;
    private static String component;
    /** Cuándo cambió de tamaño la pantalla (uptime en ms). */
    private static volatile long lastResize = -60_000;
    private static Clipboard clipboard;

    public static void main(String[] args) throws Exception {
        Looper.prepareMainLooper();
        context = new ShellContext(systemContext());
        if (args.length >= 1 && args[0].equals("--list")) {
            listApps();
            return;
        }
        String socket = args[0], pkg = args[1];
        int width = Integer.parseInt(args[2]), height = Integer.parseInt(args[3]), dpi = Integer.parseInt(args[4]);
        Intent launch = launchIntent(pkg);
        if (launch == null) {
            System.out.println("error: no se encontró la app " + pkg);
            System.exit(1);
        }

        LocalServerSocket server = new LocalServerSocket(socket);
        System.out.println("listo");
        LocalSocket client = server.accept();
        server.close();
        out = new DataOutputStream(client.getOutputStream());
        DataInputStream in = new DataInputStream(client.getInputStream());
        AppServer.dpi = dpi;

        startVideo(width, height);
        displayId = display.getDisplay().getDisplayId();
        System.out.println("pantalla virtual " + displayId + " (" + width + "x" + height + " @" + dpi + " dpi)");
        Runtime.getRuntime().addShutdownHook(new Thread(AppServer::cleanup));
        setupInput();

        component = launch.getComponent().flattenToShortString();
        System.out.println(sh("am start --display " + displayId + " -n " + component).trim());

        Thread watch = new Thread(() -> watchApp(pkg, out), "encaje-watch");
        watch.setDaemon(true);
        watch.start();
        Thread rotation = new Thread(AppServer::watchRotation, "encaje-rotation");
        rotation.setDaemon(true);
        rotation.start();

        try {
            while (true) readInput(in);
        } catch (IOException e) {
            // El PC cerró la ventana.
        } finally {
            cleanup();
            stopCodec();
            client.close();
        }
        System.exit(0);
    }

    private static synchronized void cleanup() {
        if (display != null) {
            display.release();
            display = null;
        }
    }

    // ---- Contexto de shell (como hace scrcpy) ----

    /** El contexto del sistema, sin ser una app: un ActivityThread a mano. */
    static Context systemContext() throws Exception {
        Class<?> at = Class.forName("android.app.ActivityThread");
        Constructor<?> ctor = at.getDeclaredConstructor();
        ctor.setAccessible(true);
        Object thread = ctor.newInstance();
        Field current = at.getDeclaredField("sCurrentActivityThread");
        current.setAccessible(true);
        current.set(null, thread);
        Field system = at.getDeclaredField("mSystemThread");
        system.setAccessible(true);
        system.setBoolean(thread, true);
        // Samsung (CompatSandbox) pide la configuración al ActivityThread
        // al crear el contexto: sin su ConfigurationController, revienta.
        try {
            Class<?> ccClass = Class.forName("android.app.ConfigurationController");
            Class<?> internal = Class.forName("android.app.ActivityThreadInternal");
            Constructor<?> ccCtor = ccClass.getDeclaredConstructor(internal);
            ccCtor.setAccessible(true);
            Field cc = at.getDeclaredField("mConfigurationController");
            cc.setAccessible(true);
            cc.set(thread, ccCtor.newInstance(thread));
        } catch (ClassNotFoundException | NoSuchFieldException e) {
            // Android 11 o anterior: no existe.
        }
        Method get = at.getDeclaredMethod("getSystemContext");
        get.setAccessible(true);
        return (Context) get.invoke(thread);
    }

    /** Se presenta como com.android.shell, que es el uid con el que corre. */
    static final class ShellContext extends ContextWrapper {
        ShellContext(Context base) { super(base); }
        /** Android 12+: la cámara y otros servicios comprueban quién pide (uid 2000 = shell). */
        @Override public android.content.AttributionSource getAttributionSource() {
            return new android.content.AttributionSource.Builder(android.os.Process.myUid())
                    .setPackageName("com.android.shell").build();
        }
        @Override public String getPackageName() { return "com.android.shell"; }
        @Override public String getOpPackageName() { return "com.android.shell"; }
        @Override public Context getApplicationContext() { return this; }
    }

    // ---- Apps ----

    private static Intent launchIntent(String pkg) {
        Intent i = context.getPackageManager().getLaunchIntentForPackage(pkg);
        if (i == null) return null;
        i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        return i;
    }

    /**
     * Una línea por app con icono en el cajón: "paquete\tnombre". Los iconos
     * los exporta la app (IconExport): como shell, los recursos no cargan.
     */
    private static void listApps() {
        PackageManager pm = context.getPackageManager();
        Intent main = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER);
        List<ResolveInfo> apps = pm.queryIntentActivities(main, 0);
        for (ResolveInfo r : apps) {
            ApplicationInfo a = r.activityInfo.applicationInfo;
            String label = String.valueOf(r.loadLabel(pm)).replace('\t', ' ').replace('\n', ' ');
            System.out.println(a.packageName + "\t" + label);
        }
    }

    /**
     * Arranca el vídeo a {@code w}×{@code h}: la primera vez crea la
     * pantalla virtual; después la cambia de tamaño. Un códec nuevo por
     * tamaño (MediaCodec no cambia de resolución en marcha).
     */
    private static synchronized void startVideo(int w, int h) throws Exception {
        if (display != null) display.setSurface(null);
        stopCodec();
        if (surface != null) surface.release();
        codec = encoder(w, h);
        surface = codec.createInputSurface();
        codec.start();
        if (display == null) {
            display = createDisplay(w, h, dpi, surface);
        } else {
            display.resize(w, h, dpi);
            display.setSurface(surface);
        }
        synchronized (out) {
            out.writeByte(OUT_INFO);
            out.writeInt(w);
            out.writeInt(h);
            out.flush();
        }
        MediaCodec c = codec;
        Thread video = new Thread(() -> pump(c, out), "encaje-video");
        video.setDaemon(true);
        video.start();
    }

    private static synchronized void stopCodec() {
        if (codec == null) return;
        try { codec.stop(); } catch (Exception ignored) { }
        codec.release();
        codec = null;
    }

    /**
     * Si la app pide girar (un vídeo a pantalla completa, un juego), la
     * pantalla virtual gira: se avisa al PC para que ponga la ventana igual.
     */
    private static void watchRotation() {
        int last = 0;
        while (true) {
            SystemClock.sleep(300);
            VirtualDisplay d = display;
            if (d == null) return;
            int r = d.getDisplay().getRotation();
            if (r == last) continue;
            last = r;
            System.out.println("la app giró la pantalla: " + r);
            try {
                synchronized (out) {
                    out.writeByte(OUT_ROTATION);
                    out.writeByte(r);
                    out.flush();
                }
            } catch (IOException e) {
                return;
            }
        }
    }

    /**
     * Avisa al PC cuando la app ya no tiene nada en la pantalla virtual.
     *
     * Algunas apps (Chrome, Brave) se cierran y se vuelven a abrir solas
     * cuando la pantalla cambia mucho de tamaño, y al volver caen en la
     * pantalla del celular. Si eso pasa justo después de un cambio de tamaño,
     * se la vuelve a abrir aquí en vez de cerrar la ventana. Fuera de eso,
     * desaparecer es que la persona la cerró (atrás en la primera pantalla).
     */
    private static void watchApp(String pkg, DataOutputStream out) {
        boolean seen = false;
        int misses = 0, relaunches = 0;
        while (true) {
            SystemClock.sleep(700);
            boolean here = onDisplay(sh("dumpsys activity activities"), displayId, pkg);
            if (here) {
                seen = true;
                misses = 0;
                continue;
            }
            if (!seen || ++misses < 2) continue; // un instante sin ella no cuenta
            boolean resized = SystemClock.uptimeMillis() - lastResize < 6000;
            if (resized && relaunches < 3) {
                relaunches++;
                misses = 0;
                System.out.println("la app se reinició al cambiar de tamaño: se vuelve a abrir aquí");
                sh("am start --display " + displayId + " -n " + component);
                continue;
            }
            try {
                synchronized (out) {
                    out.writeByte(OUT_GONE);
                    out.flush();
                }
            } catch (IOException ignored) { }
            return;
        }
    }

    /** ¿Hay alguna actividad de {@code pkg} en la pantalla {@code id}? */
    static boolean onDisplay(String dump, int id, String pkg) {
        String marker = "Display #" + id;
        int start = dump.indexOf(marker);
        if (start < 0) return false;
        int end = dump.indexOf("Display #", start + marker.length());
        String section = end < 0 ? dump.substring(start) : dump.substring(start, end);
        return section.contains(pkg + "/");
    }

    // ---- Pantalla y vídeo ----

    private static VirtualDisplay createDisplay(int w, int h, int dpi, Surface surface) throws Exception {
        int flags = PUBLIC | OWN_CONTENT_ONLY | SUPPORTS_TOUCH | ROTATES_WITH_CONTENT | DESTROY_CONTENT_ON_REMOVAL;
        if (Build.VERSION.SDK_INT >= 33) flags |= TRUSTED | OWN_DISPLAY_GROUP | ALWAYS_UNLOCKED | TOUCH_FEEDBACK_DISABLED;
        if (Build.VERSION.SDK_INT >= 34) flags |= OWN_FOCUS | DEVICE_DISPLAY_GROUP;
        Constructor<DisplayManager> ctor = DisplayManager.class.getDeclaredConstructor(Context.class);
        ctor.setAccessible(true);
        DisplayManager dm = ctor.newInstance(context);
        return dm.createVirtualDisplay("encaje-app", w, h, dpi, surface, flags);
    }

    /** H.264 Baseline: lo decodifica OpenH264 en cualquier PC, sin GPU. */
    static MediaCodec encoder(int w, int h) throws IOException {
        MediaFormat f = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h);
        f.setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
        f.setInteger(MediaFormat.KEY_BIT_RATE, 6_000_000);
        f.setInteger(MediaFormat.KEY_FRAME_RATE, 60);
        f.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 10);
        f.setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline);
        f.setInteger(MediaFormat.KEY_LEVEL, MediaCodecInfo.CodecProfileLevel.AVCLevel41);
        // Si la pantalla no cambia, repetir el último cuadro: el PC no se queda sin imagen.
        f.setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 100_000);
        MediaCodec codec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC);
        codec.configure(f, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
        return codec;
    }

    static void pump(MediaCodec codec, DataOutputStream out) {
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        byte[] buf = new byte[0];
        try {
            while (true) {
                int i = codec.dequeueOutputBuffer(info, 500_000);
                if (i < 0) continue;
                ByteBuffer b = codec.getOutputBuffer(i);
                if (b != null && info.size > 0) {
                    if (buf.length < info.size) buf = new byte[info.size];
                    b.position(info.offset);
                    b.get(buf, 0, info.size);
                    boolean config = (info.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0;
                    synchronized (out) {
                        out.writeByte(OUT_VIDEO);
                        out.writeByte(config ? 1 : 0);
                        out.writeLong(info.presentationTimeUs);
                        out.writeInt(info.size);
                        out.write(buf, 0, info.size);
                        out.flush();
                    }
                }
                codec.releaseOutputBuffer(i, false);
                if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) return;
            }
        } catch (Exception e) {
            // Se cerró el socket o el códec: termina main().
        }
    }

    // ---- Entrada ----

    private static void setupInput() throws Exception {
        Class<?> cls;
        try {
            cls = Class.forName("android.hardware.input.InputManagerGlobal"); // Android 14+
        } catch (ClassNotFoundException e) {
            cls = Class.forName("android.hardware.input.InputManager");
        }
        inputManager = cls.getDeclaredMethod("getInstance").invoke(null);
        inject = cls.getMethod("injectInputEvent", InputEvent.class, int.class);
        setDisplayId = InputEvent.class.getMethod("setDisplayId", int.class);
    }

    private static void send(InputEvent e) {
        try {
            setDisplayId.invoke(e, displayId);
            inject.invoke(inputManager, e, 0); // asíncrono
        } catch (Exception ex) {
            System.out.println("no se pudo inyectar: " + ex);
        }
    }

    private static void readInput(DataInputStream in) throws IOException {
        int type = in.readUnsignedByte();
        long now = SystemClock.uptimeMillis();
        switch (type) {
            case IN_TOUCH: {
                int action = in.readUnsignedByte();
                float x = in.readFloat(), y = in.readFloat();
                int a = action == 0 ? MotionEvent.ACTION_DOWN : action == 1 ? MotionEvent.ACTION_UP : MotionEvent.ACTION_MOVE;
                if (a == MotionEvent.ACTION_DOWN) downTime = now;
                MotionEvent e = MotionEvent.obtain(downTime, now, a, x, y, 0);
                e.setSource(InputDevice.SOURCE_TOUCHSCREEN);
                send(e);
                e.recycle();
                break;
            }
            case IN_SCROLL: {
                float x = in.readFloat(), y = in.readFloat(), v = in.readFloat(), h = in.readFloat();
                MotionEvent.PointerProperties[] props = { new MotionEvent.PointerProperties() };
                props[0].id = 0;
                props[0].toolType = MotionEvent.TOOL_TYPE_MOUSE;
                MotionEvent.PointerCoords[] coords = { new MotionEvent.PointerCoords() };
                coords[0].x = x;
                coords[0].y = y;
                coords[0].setAxisValue(MotionEvent.AXIS_VSCROLL, v);
                coords[0].setAxisValue(MotionEvent.AXIS_HSCROLL, h);
                MotionEvent e = MotionEvent.obtain(now, now, MotionEvent.ACTION_SCROLL, 1, props, coords,
                        0, 0, 1f, 1f, 0, 0, InputDevice.SOURCE_MOUSE, 0);
                send(e);
                e.recycle();
                break;
            }
            case IN_KEY: {
                int action = in.readUnsignedByte();
                int code = in.readInt(), meta = in.readInt();
                send(new KeyEvent(now, now, action == 0 ? KeyEvent.ACTION_DOWN : KeyEvent.ACTION_UP, code, 0, meta,
                        KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD));
                break;
            }
            case IN_RESIZE: {
                int w = in.readInt() & ~15, h = in.readInt() & ~15; // múltiplos de 16 para el códec
                w = Math.max(320, Math.min(w, 2560));
                h = Math.max(320, Math.min(h, 2560));
                try {
                    lastResize = SystemClock.uptimeMillis();
                    startVideo(w, h);
                    System.out.println("nuevo tamaño " + w + "x" + h);
                } catch (Exception e) {
                    System.out.println("no se pudo cambiar el tamaño: " + e);
                }
                break;
            }
            case IN_TEXT: {
                byte[] b = new byte[in.readUnsignedShort()];
                in.readFully(b);
                typeText(new String(b, StandardCharsets.UTF_8));
                break;
            }
            default:
                throw new IOException("mensaje desconocido " + type);
        }
    }

    /**
     * Escribe con el teclado virtual. Lo que ese teclado no tiene (tildes,
     * ñ, emojis) va por el portapapeles y un Ctrl+V.
     */
    private static void typeText(String text) {
        KeyCharacterMap map = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD);
        KeyEvent[] events = map.getEvents(text.toCharArray());
        if (events != null) {
            for (KeyEvent e : events) send(e);
            return;
        }
        for (int i = 0; i < text.length(); ) {
            int cp = text.codePointAt(i);
            String one = new String(Character.toChars(cp));
            i += Character.charCount(cp);
            KeyEvent[] ev = map.getEvents(one.toCharArray());
            if (ev != null) {
                for (KeyEvent e : ev) send(e);
            } else {
                paste(one);
            }
        }
    }

    private static void paste(String s) {
        try {
            if (clipboard == null) clipboard = new Clipboard();
            clipboard.writeText(s);
            long now = SystemClock.uptimeMillis();
            int meta = KeyEvent.META_CTRL_ON | KeyEvent.META_CTRL_LEFT_ON;
            send(new KeyEvent(now, now, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_V, 0, meta,
                    KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD));
            send(new KeyEvent(now, now, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_V, 0, meta,
                    KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD));
        } catch (Exception e) {
            System.out.println("no se pudo pegar: " + e);
        }
    }

    private static String sh(String cmd) {
        try {
            Process p = Runtime.getRuntime().exec(new String[] {"sh", "-c", cmd});
            java.io.ByteArrayOutputStream all = new java.io.ByteArrayOutputStream();
            byte[] buf = new byte[8192];
            for (int n; (n = p.getInputStream().read(buf)) > 0; ) all.write(buf, 0, n);
            p.waitFor();
            return new String(all.toByteArray(), StandardCharsets.UTF_8);
        } catch (Exception e) {
            return "";
        }
    }
}
