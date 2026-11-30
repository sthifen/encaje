package dev.encaje;

import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.media.MediaRecorder;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.os.Build;
import android.os.Looper;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayDeque;

/**
 * El micrófono y el parlante de la tablet para el PC.
 *
 * Lo lanza el PC por adb, como {@link CameraServer}. El audio va crudo por el
 * socket, sin marcos: PCM de 16 bits a 48 kHz.
 *
 *   AudioServer SOCKET mic        manda el micrófono (mono) al PC
 *   AudioServer SOCKET speaker    toca lo que manda el PC (estéreo)
 *
 * Los relojes del PC y de la tablet no van exactos: en el parlante, lo que
 * llega se encola y, si se junta más de {@link MAX_QUEUE_MS}, se tira lo más
 * viejo. Así el retraso no crece con los minutos.
 */
public final class AudioServer {
    private static final int RATE = 48000;
    /** 10 ms de audio por lectura. */
    private static final int CHUNK_MS = 10;
    private static final int MAX_QUEUE_MS = 80;

    public static void main(String[] args) throws Exception {
        Looper.prepareMainLooper();
        String socket = args[0];
        boolean mic = args[1].equals("mic");

        LocalServerSocket server = new LocalServerSocket(socket);
        System.out.println("listo");
        LocalSocket client = server.accept();
        server.close();
        try {
            if (mic) {
                microphone(client.getOutputStream());
            } else {
                speaker(client.getInputStream());
            }
        } catch (IOException e) {
            // El PC dejó de usarlo.
        } finally {
            client.close();
        }
        System.exit(0);
    }

    // ---- Micrófono ----

    private static void microphone(OutputStream out) throws Exception {
        int min = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        AudioFormat format = new AudioFormat.Builder()
                .setSampleRate(RATE)
                .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .build();
        AudioRecord.Builder b = new AudioRecord.Builder()
                .setAudioSource(MediaRecorder.AudioSource.VOICE_COMMUNICATION)
                .setAudioFormat(format)
                .setBufferSizeInBytes(Math.max(min, RATE * 2 / 10));
        if (Build.VERSION.SDK_INT >= 31) {
            // Como shell (uid 2000): si no, el servicio de audio no sabe quién pide.
            b.setContext(new AppServer.ShellContext(AppServer.systemContext()));
        }
        AudioRecord rec = b.build();
        if (rec.getState() != AudioRecord.STATE_INITIALIZED) {
            System.out.println("error: no se pudo abrir el micrófono");
            return;
        }
        rec.startRecording();
        System.out.println("micrófono abierto");
        byte[] buf = new byte[RATE * 2 * CHUNK_MS / 1000];
        try {
            while (true) {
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

    private static void speaker(InputStream in) throws Exception {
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
        System.out.println("parlante abierto");

        int chunk = RATE * frame * CHUNK_MS / 1000;
        int maxChunks = MAX_QUEUE_MS / CHUNK_MS;
        ArrayDeque<byte[]> queue = new ArrayDeque<>();
        boolean[] done = {false};

        // Un hilo solo lee del socket (nunca se bloquea por el parlante, así
        // no se llenan los búferes de adb y el retraso no crece).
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
