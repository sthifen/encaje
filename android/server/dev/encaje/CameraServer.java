package dev.encaje;

import android.content.Context;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.MediaCodec;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.util.Range;
import android.util.Size;
import android.view.Surface;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.util.Arrays;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * La cámara del celular como webcam del PC.
 *
 * Lo lanza el PC por adb, como {@link AppServer}: abre la cámara con Camera2
 * (como shell, sin que se vea nada en el celular), la codifica en H.264
 * Baseline y la manda por el mismo protocolo (1 info, 2 vídeo). El PC la
 * escribe en una cámara virtual (v4l2loopback) que ven Meet, Zoom o Discord.
 *
 *   CameraServer --list                lista las cámaras: id, frontal/trasera, tamaños
 *   CameraServer SOCKET back|front ANCHO ALTO FPS
 *
 * Del PC: 6 cambiar de cámara (u8 0 trasera, 1 frontal).
 */
public final class CameraServer {
    private static final int OUT_INFO = 1;
    private static final int IN_SWITCH = 6;

    private static CameraManager manager;
    private static Handler handler;
    private static CameraDevice camera;
    private static CameraCaptureSession session;
    private static MediaCodec codec;
    private static Surface surface;
    private static DataOutputStream out;
    private static int width, height, fps;

    public static void main(String[] args) throws Exception {
        Looper.prepareMainLooper();
        Context context = new AppServer.ShellContext(AppServer.systemContext());
        // Con el contexto de shell (no el del sistema): si no, el servicio de
        // cámara ve al cliente como «android» y no entrega imagen.
        java.lang.reflect.Constructor<CameraManager> ctor = CameraManager.class.getDeclaredConstructor(Context.class);
        ctor.setAccessible(true);
        manager = ctor.newInstance(context);
        HandlerThread thread = new HandlerThread("encaje-camara");
        thread.start();
        handler = new Handler(thread.getLooper());

        if (args.length >= 1 && args[0].equals("--list")) {
            for (String id : manager.getCameraIdList()) {
                CameraCharacteristics c = manager.getCameraCharacteristics(id);
                StreamConfigurationMap map = c.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
                System.out.println(id + "\t" + facing(c) + "\t" + Arrays.toString(map.getOutputSizes(MediaCodec.class)));
            }
            System.exit(0);
        }

        String socket = args[0];
        boolean front = args[1].equals("front");
        width = Integer.parseInt(args[2]);
        height = Integer.parseInt(args[3]);
        fps = Integer.parseInt(args[4]);

        LocalServerSocket server = new LocalServerSocket(socket);
        System.out.println("listo");
        LocalSocket client = server.accept();
        server.close();
        out = new DataOutputStream(client.getOutputStream());
        DataInputStream in = new DataInputStream(client.getInputStream());

        try {
            start(front);
            while (true) {
                int type = in.readUnsignedByte();
                if (type == IN_SWITCH) {
                    boolean f = in.readUnsignedByte() == 1;
                    stop();
                    start(f);
                } else {
                    throw new IOException("mensaje desconocido " + type);
                }
            }
        } catch (IOException e) {
            // El PC dejó de usar la cámara.
        } finally {
            stop();
            client.close();
        }
        System.exit(0);
    }

    private static String facing(CameraCharacteristics c) {
        Integer f = c.get(CameraCharacteristics.LENS_FACING);
        return f == null ? "otra" : f == CameraCharacteristics.LENS_FACING_FRONT ? "front" : f == CameraCharacteristics.LENS_FACING_BACK ? "back" : "otra";
    }

    /** La primera cámara del lado pedido (la principal: las demás son gran angular, macro…). */
    private static String pick(boolean front) throws Exception {
        for (String id : manager.getCameraIdList()) {
            if (facing(manager.getCameraCharacteristics(id)).equals(front ? "front" : "back")) return id;
        }
        return manager.getCameraIdList()[0];
    }

    /** El tamaño soportado más parecido al pedido, con la misma forma (16:9). */
    private static Size size(CameraCharacteristics c) {
        StreamConfigurationMap map = c.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
        Size best = null;
        long want = (long) width * height;
        for (Size s : map.getOutputSizes(MediaCodec.class)) {
            boolean wide = Math.abs((double) s.getWidth() / s.getHeight() - (double) width / height) < 0.02;
            if (!wide || s.getWidth() > 1920) continue;
            if (best == null || Math.abs((long) s.getWidth() * s.getHeight() - want) < Math.abs((long) best.getWidth() * best.getHeight() - want)) {
                best = s;
            }
        }
        return best != null ? best : new Size(1280, 720);
    }

    private static void start(boolean front) throws Exception {
        String id = pick(front);
        CameraCharacteristics c = manager.getCameraCharacteristics(id);
        Size s = size(c);
        System.out.println("cámara " + id + " (" + (front ? "frontal" : "trasera") + ") " + s);

        codec = AppServer.encoder(s.getWidth(), s.getHeight());
        surface = codec.createInputSurface();
        codec.start();
        synchronized (out) {
            out.writeByte(OUT_INFO);
            out.writeInt(s.getWidth());
            out.writeInt(s.getHeight());
            out.flush();
        }
        MediaCodec mine = codec;
        Thread video = new Thread(() -> AppServer.pump(mine, out), "encaje-video");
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
                System.out.println("otra app tomó la cámara");
                d.close();
            }
            @Override public void onError(CameraDevice d, int error) {
                failed[0] = new IOException("la cámara dio error " + error);
                d.close();
                opened.countDown();
            }
        }, handler);
        if (!opened.await(5, TimeUnit.SECONDS)) throw new IOException("la cámara no abrió");
        if (failed[0] != null) throw failed[0];
        System.out.println("cámara abierta");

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
                    System.out.println("grabando");
                } catch (Exception e) {
                    System.out.println("no se pudo empezar a grabar: " + e);
                }
                configured.countDown();
            }
            @Override public void onConfigureFailed(CameraCaptureSession cs) {
                System.out.println("la cámara no aceptó la configuración");
                configured.countDown();
            }
        }, handler);
        if (!configured.await(5, TimeUnit.SECONDS)) System.out.println("la cámara no respondió al configurarla");
    }

    private static void stop() {
        try { if (session != null) session.close(); } catch (Exception ignored) { }
        try { if (camera != null) camera.close(); } catch (Exception ignored) { }
        session = null;
        camera = null;
        if (codec != null) {
            try { codec.stop(); } catch (Exception ignored) { }
            codec.release();
            codec = null;
        }
        if (surface != null) {
            surface.release();
            surface = null;
        }
    }
}
