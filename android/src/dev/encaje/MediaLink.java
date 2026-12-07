package dev.encaje;

import android.Manifest;
import android.app.Activity;
import android.content.pm.PackageManager;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaFormat;
import android.media.MediaRecorder;
import android.os.Build;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Range;
import android.util.Size;
import android.view.Surface;

import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.util.ArrayDeque;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashSet;
import java.util.Set;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Cámara, micrófono y parlante de la tablet para el PC, sin adb.
 *
 * adb por WiFi se apaga al reiniciar la tablet y, en muchas, al cambiar de
 * red; además pide la depuración USB. Así que, mientras el visor está
 * abierto, la app misma atiende en un puerto TCP y se lo dice al PC al
 * conectarse ({@code &media=PUERTO.TOKEN}). El PC se conecta y pide:
 *
 *   ENCAJE1 TOKEN camera back|front ANCHO ALTO FPS
 *   ENCAJE1 TOKEN audio mic|speaker
 *
 * La app contesta {@code listo} (o {@code error: motivo}) y sigue con el
 * mismo protocolo que {@code CameraServer} y {@code AudioServer} por adb.
 *
 * Solo se acepta al PC al que está conectado el visor, y con el token de
 * esta apertura del visor (nuevo cada vez).
 */
final class MediaLink {
    private static final int OUT_INFO = 1, OUT_VIDEO = 2, IN_SWITCH = 6;
    private static final int RATE = 48000, CHUNK_MS = 10, MAX_QUEUE_MS = 80;
    private static final int REQ_CAMERA = 71, REQ_MIC = 72;

    private final Activity activity;
    private final String token;
    private ServerSocket server;
    private volatile InetAddress peer;
    private volatile boolean running;
    private final Set<Socket> clients = Collections.synchronizedSet(new HashSet<>());
    /** Una cámara a la vez: la que pide el PC después reemplaza a la anterior. */
    private Socket cameraClient;

    /** Respuesta al pedido de permiso: código de petición → concedido. */
    private final Object permLock = new Object();
    private int permAnswered = -1;
    private boolean permGranted;

    MediaLink(Activity activity) {
        this.activity = activity;
        byte[] b = new byte[16];
        new SecureRandom().nextBytes(b);
        StringBuilder sb = new StringBuilder();
        for (byte x : b) sb.append(String.format("%02x", x & 0xff));
        token = sb.toString();
    }

    /** Hace falta Android 6 (AudioRecord.Builder, permisos al usarlos). */
    static boolean supported() {
        return Build.VERSION.SDK_INT >= 23;
    }

    synchronized void start() {
        if (running || !supported()) return;
        try {
            server = new ServerSocket(0);
        } catch (IOException e) {
            android.util.Log.w("Encaje", "cámara/audio sin adb: " + e);
            return;
        }
        running = true;
        new Thread(this::acceptLoop, "encaje-media").start();
    }

    synchronized void stop() {
        running = false;
        try { if (server != null) server.close(); } catch (IOException ignored) { }
        synchronized (clients) {
            for (Socket s : clients) {
                try { s.close(); } catch (IOException ignored) { }
            }
            clients.clear();
        }
        synchronized (permLock) {
            permAnswered = 0;
            permGranted = false;
            permLock.notifyAll();
        }
    }

    /** El PC al que está conectado el visor ahora: el único que puede entrar. */
    void setPeer(String host) {
        try {
            peer = InetAddress.getByName(host);
        } catch (IOException e) {
            peer = null;
        }
    }

    /** Lo que se añade a la dirección del visor ({@code ""} si no hay). */
    String query(boolean tablet) {
        ServerSocket s = server;
        if (!running || s == null) return "";
        return "&media=" + s.getLocalPort() + "." + token + "&tablet=" + (tablet ? 1 : 0);
    }

    /** Lo llama el visor desde {@code onRequestPermissionsResult}. */
    void onPermission(int code, int[] results) {
        if (code != REQ_CAMERA && code != REQ_MIC) return;
        synchronized (permLock) {
            permAnswered = code;
            permGranted = results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED;
            permLock.notifyAll();
        }
    }

    private void acceptLoop() {
        while (running) {
            Socket s;
            try {
                s = server.accept();
            } catch (IOException e) {
                break;
            }
            InetAddress want = peer;
            if (want == null || !want.equals(s.getInetAddress())) {
                android.util.Log.w("Encaje", "cámara/audio: se rechaza " + s.getInetAddress());
                try { s.close(); } catch (IOException ignored) { }
                continue;
            }
            clients.add(s);
            new Thread(() -> serve(s), "encaje-media-cliente").start();
        }
    }

    private void serve(Socket s) {
        try {
            s.setTcpNoDelay(true);
            s.setSoTimeout(5000);
            String line = readLine(s.getInputStream());
            s.setSoTimeout(0);
            String[] w = line == null ? new String[0] : line.trim().split(" ");
            if (w.length < 3 || !w[0].equals("ENCAJE1") || !MessageDigest.isEqual(
                    w[1].getBytes(StandardCharsets.US_ASCII), token.getBytes(StandardCharsets.US_ASCII))) {
                return;
            }
            OutputStream out = s.getOutputStream();
            if (w[2].equals("camera") && w.length >= 7) {
                if (!ensure(Manifest.permission.CAMERA, REQ_CAMERA, out)) return;
                synchronized (this) {
                    if (cameraClient != null) {
                        try { cameraClient.close(); } catch (IOException ignored) { }
                    }
                    cameraClient = s;
                }
                say(out, "listo");
                camera(s, w[3].equals("front"), Integer.parseInt(w[4]), Integer.parseInt(w[5]), Integer.parseInt(w[6]));
            } else if (w[2].equals("audio") && w.length >= 4 && w[3].equals("mic")) {
                if (!ensure(Manifest.permission.RECORD_AUDIO, REQ_MIC, out)) return;
                say(out, "listo");
                microphone(out);
            } else if (w[2].equals("audio") && w.length >= 4 && w[3].equals("speaker")) {
                say(out, "listo");
                speaker(s.getInputStream());
            } else {
                say(out, "error: esta versión de Encaje en la tablet no sabe hacer eso; actualízala");
            }
        } catch (Exception e) {
            android.util.Log.i("Encaje", "cámara/audio: terminó (" + e + ")");
        } finally {
            clients.remove(s);
            try { s.close(); } catch (IOException ignored) { }
        }
    }

    private static String readLine(InputStream in) throws IOException {
        ByteArrayOutputStream b = new ByteArrayOutputStream();
        for (int c; (c = in.read()) >= 0 && c != '\n'; ) {
            if (b.size() > 256) return null;
            b.write(c);
        }
        return b.toString("UTF-8");
    }

    private static void say(OutputStream out, String line) throws IOException {
        out.write((line + "\n").getBytes(StandardCharsets.UTF_8));
        out.flush();
    }

    /** Pide el permiso en la tablet si hace falta y espera la respuesta. */
    private boolean ensure(String permission, int code, OutputStream out) throws IOException, InterruptedException {
        if (activity.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) return true;
        say(out, "esperando el permiso en la tablet");
        synchronized (permLock) {
            permAnswered = -1;
        }
        activity.runOnUiThread(() -> activity.requestPermissions(new String[]{permission}, code));
        long until = System.currentTimeMillis() + 40_000;
        synchronized (permLock) {
            while (permAnswered != code && running && System.currentTimeMillis() < until) {
                permLock.wait(Math.max(1, until - System.currentTimeMillis()));
            }
            if (permAnswered == code && permGranted) return true;
        }
        String what = code == REQ_CAMERA ? "la cámara" : "el micrófono";
        say(out, "error: en la tablet no se dio permiso para " + what
                + " (Ajustes → Apps → Encaje → Permisos)");
        return false;
    }

    // ---- Cámara ----

    private void camera(Socket s, boolean front, int width, int height, int fps) throws Exception {
        CameraManager manager = (CameraManager) activity.getSystemService(Activity.CAMERA_SERVICE);
        HandlerThread thread = new HandlerThread("encaje-camara");
        thread.start();
        Handler handler = new Handler(thread.getLooper());
        DataOutputStream out = new DataOutputStream(s.getOutputStream());
        DataInputStream in = new DataInputStream(s.getInputStream());
        Cam cam = new Cam();
        try {
            cam.start(manager, handler, out, s, front, width, height, fps);
            while (true) {
                int type = in.readUnsignedByte();
                if (type != IN_SWITCH) throw new IOException("mensaje desconocido " + type);
                boolean f = in.readUnsignedByte() == 1;
                cam.stop();
                cam = new Cam();
                cam.start(manager, handler, out, s, f, width, height, fps);
            }
        } finally {
            cam.stop();
            thread.quitSafely();
        }
    }

    /** Una apertura de la cámara: Camera2 → MediaCodec (H.264) → socket. */
    private static final class Cam {
        CameraDevice camera;
        CameraCaptureSession session;
        MediaCodec codec;
        Surface surface;

        void start(CameraManager manager, Handler handler, DataOutputStream out, Socket s,
                   boolean front, int width, int height, int fps) throws Exception {
            String id = pick(manager, front);
            CameraCharacteristics c = manager.getCameraCharacteristics(id);
            Size size = size(c, width, height);
            codec = encoder(size.getWidth(), size.getHeight(), fps);
            surface = codec.createInputSurface();
            codec.start();
            synchronized (out) {
                out.writeByte(OUT_INFO);
                out.writeInt(size.getWidth());
                out.writeInt(size.getHeight());
                out.flush();
            }
            MediaCodec mine = codec;
            Thread video = new Thread(() -> pump(mine, out), "encaje-camara-video");
            video.setDaemon(true);
            video.start();

            CountDownLatch opened = new CountDownLatch(1);
            Exception[] failed = {null};
            manager.openCamera(id, new CameraDevice.StateCallback() {
                @Override public void onOpened(CameraDevice d) {
                    camera = d;
                    opened.countDown();
                }
                @Override public void onDisconnected(CameraDevice d) {
                    // Otra app la tomó o el visor pasó a segundo plano: el PC
                    // se entera al cerrarse el socket.
                    d.close();
                    try { s.close(); } catch (IOException ignored) { }
                    opened.countDown();
                }
                @Override public void onError(CameraDevice d, int error) {
                    failed[0] = new IOException("la cámara dio error " + error);
                    d.close();
                    opened.countDown();
                }
            }, handler);
            if (!opened.await(5, TimeUnit.SECONDS)) throw new IOException("la cámara no abrió");
            if (failed[0] != null) throw failed[0];
            if (camera == null) throw new IOException("la cámara está ocupada");

            CountDownLatch configured = new CountDownLatch(1);
            camera.createCaptureSession(Arrays.asList(surface), new CameraCaptureSession.StateCallback() {
                @Override public void onConfigured(CameraCaptureSession cs) {
                    session = cs;
                    try {
                        CaptureRequest.Builder b = camera.createCaptureRequest(CameraDevice.TEMPLATE_RECORD);
                        b.addTarget(surface);
                        b.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, new Range<>(fps, fps));
                        b.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO);
                        cs.setRepeatingRequest(b.build(), null, handler);
                    } catch (Exception e) {
                        android.util.Log.w("Encaje", "cámara: " + e);
                    }
                    configured.countDown();
                }
                @Override public void onConfigureFailed(CameraCaptureSession cs) {
                    configured.countDown();
                }
            }, handler);
            configured.await(5, TimeUnit.SECONDS);
        }

        void stop() {
            try { if (session != null) session.close(); } catch (Exception ignored) { }
            try { if (camera != null) camera.close(); } catch (Exception ignored) { }
            session = null;
            camera = null;
            if (codec != null) {
                try { codec.stop(); } catch (Exception ignored) { }
                try { codec.release(); } catch (Exception ignored) { }
                codec = null;
            }
            if (surface != null) {
                surface.release();
                surface = null;
            }
        }
    }

    private static String facing(CameraCharacteristics c) {
        Integer f = c.get(CameraCharacteristics.LENS_FACING);
        if (f == null) return "otra";
        if (f == CameraCharacteristics.LENS_FACING_FRONT) return "front";
        if (f == CameraCharacteristics.LENS_FACING_BACK) return "back";
        return "otra";
    }

    /** La primera cámara del lado pedido (la principal). */
    private static String pick(CameraManager manager, boolean front) throws Exception {
        for (String id : manager.getCameraIdList()) {
            if (facing(manager.getCameraCharacteristics(id)).equals(front ? "front" : "back")) return id;
        }
        String[] all = manager.getCameraIdList();
        if (all.length == 0) throw new IOException("esta tablet no tiene cámara");
        return all[0];
    }

    /** El tamaño soportado más parecido al pedido, con la misma forma. */
    private static Size size(CameraCharacteristics c, int width, int height) {
        StreamConfigurationMap map = c.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
        Size best = null;
        long want = (long) width * height;
        if (map != null) {
            for (Size s : map.getOutputSizes(MediaCodec.class)) {
                boolean wide = Math.abs((double) s.getWidth() / s.getHeight() - (double) width / height) < 0.02;
                if (!wide || s.getWidth() > 1920) continue;
                long area = (long) s.getWidth() * s.getHeight();
                if (best == null || Math.abs(area - want) < Math.abs((long) best.getWidth() * best.getHeight() - want)) {
                    best = s;
                }
            }
        }
        return best != null ? best : new Size(1280, 720);
    }

    private static MediaCodec encoder(int w, int h, int fps) throws IOException {
        MediaFormat f = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h);
        f.setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
        f.setInteger(MediaFormat.KEY_BIT_RATE, 6_000_000);
        f.setInteger(MediaFormat.KEY_FRAME_RATE, fps);
        f.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2);
        f.setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline);
        f.setInteger(MediaFormat.KEY_LEVEL, MediaCodecInfo.CodecProfileLevel.AVCLevel41);
        f.setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 100_000);
        MediaCodec codec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC);
        codec.configure(f, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
        return codec;
    }

    /** Del códec al socket: [2][config u8][pts u64][largo u32][datos]. */
    private static void pump(MediaCodec codec, DataOutputStream out) {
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
            // Se cerró el socket o el códec.
        }
    }

    // ---- Micrófono ----

    private void microphone(OutputStream out) throws Exception {
        int min = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        AudioRecord rec = new AudioRecord.Builder()
                .setAudioSource(MediaRecorder.AudioSource.VOICE_COMMUNICATION)
                .setAudioFormat(new AudioFormat.Builder()
                        .setSampleRate(RATE)
                        .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .build())
                .setBufferSizeInBytes(Math.max(min, RATE * 2 / 10))
                .build();
        if (rec.getState() != AudioRecord.STATE_INITIALIZED) {
            rec.release();
            throw new IOException("no se pudo abrir el micrófono");
        }
        rec.startRecording();
        byte[] buf = new byte[RATE * 2 * CHUNK_MS / 1000];
        try {
            while (running) {
                int n = rec.read(buf, 0, buf.length);
                if (n < 0) throw new IOException("el micrófono dio error " + n);
                out.write(buf, 0, n);
                out.flush();
            }
        } finally {
            rec.stop();
            rec.release();
        }
    }

    // ---- Parlante ----

    private void speaker(InputStream in) throws Exception {
        int frame = 4; // estéreo, 16 bits
        int min = AudioTrack.getMinBufferSize(RATE, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT);
        AudioTrack.Builder b = new AudioTrack.Builder()
                .setAudioAttributes(new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build())
                .setAudioFormat(new AudioFormat.Builder()
                        .setSampleRate(RATE)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .build())
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setBufferSizeInBytes(Math.max(min, RATE * frame * 40 / 1000));
        if (Build.VERSION.SDK_INT >= 26) b.setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY);
        AudioTrack track = b.build();
        track.play();

        int chunk = RATE * frame * CHUNK_MS / 1000;
        int maxChunks = MAX_QUEUE_MS / CHUNK_MS;
        ArrayDeque<byte[]> queue = new ArrayDeque<>();
        boolean[] done = {false};
        // Un hilo solo lee de la red; si se junta más de 80 ms se tira lo
        // más viejo, así el retraso no crece con los minutos.
        Thread reader = new Thread(() -> {
            try {
                while (true) {
                    byte[] buf = new byte[chunk];
                    int got = 0;
                    while (got < chunk) {
                        int n = in.read(buf, got, chunk - got);
                        if (n < 0) throw new IOException("fin");
                        got += n;
                    }
                    synchronized (queue) {
                        queue.addLast(buf);
                        while (queue.size() > maxChunks) queue.removeFirst();
                        queue.notify();
                    }
                }
            } catch (IOException e) {
                synchronized (queue) {
                    done[0] = true;
                    queue.notify();
                }
            }
        }, "encaje-parlante");
        reader.setDaemon(true);
        reader.start();
        try {
            while (true) {
                byte[] buf;
                synchronized (queue) {
                    while (queue.isEmpty() && !done[0]) queue.wait();
                    if (queue.isEmpty()) break;
                    buf = queue.removeFirst();
                }
                track.write(buf, 0, buf.length);
            }
        } finally {
            track.stop();
            track.release();
        }
    }
}
