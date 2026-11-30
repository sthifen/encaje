package dev.encaje;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.InterfaceAddress;
import java.net.NetworkInterface;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Busca PCs con Encaje en la red de la tablet, para no tener que escribir
 * ninguna dirección: prueba el puerto del servidor en cada equipo de la
 * subred. Usa el mismo puerto TCP que el visor, así que si el visor pasa el
 * cortafuegos, la búsqueda también (y no depende de multicast, que muchos
 * routers filtran).
 */
final class PcFinder {
    private static final int THREADS = 32;
    private static final int CONNECT_MS = 350, READ_MS = 800;

    private final Map<String, JSONObject> found = Collections.synchronizedMap(new LinkedHashMap<>());
    private volatile boolean scanning;

    /** Empieza una pasada, salvo que ya haya una en marcha. */
    synchronized void start(int port) {
        if (scanning) return;
        scanning = true;
        new Thread(() -> {
            try {
                scan(port);
            } finally {
                scanning = false;
            }
        }, "encaje-buscar").start();
    }

    /** {@code {"scanning":bool,"pcs":[{host,port,name,id,owner,extend,width,height}…]}} */
    String state() {
        JSONArray pcs = new JSONArray();
        synchronized (found) {
            for (JSONObject pc : found.values()) pcs.put(pc);
        }
        try {
            return new JSONObject().put("scanning", scanning).put("pcs", pcs).toString();
        } catch (JSONException e) {
            return "{\"scanning\":false,\"pcs\":[]}";
        }
    }

    private void scan(int port) {
        List<String> hosts = candidates();
        Set<String> alive = Collections.synchronizedSet(new LinkedHashSet<>());
        ExecutorService pool = Executors.newFixedThreadPool(THREADS);
        for (String host : hosts) {
            pool.execute(() -> {
                JSONObject pc = probe(host, port);
                if (pc != null) {
                    alive.add(host);
                    found.put(host, pc);
                }
            });
        }
        pool.shutdown();
        try {
            pool.awaitTermination(30, TimeUnit.SECONDS);
        } catch (InterruptedException e) {
            pool.shutdownNow();
        }
        // Los que dejaron de responder (el PC se apagó) salen de la lista.
        found.keySet().retainAll(alive);
    }

    /** Las direcciones de la /24 de cada red local, sin la propia. */
    private static List<String> candidates() {
        List<String> out = new ArrayList<>();
        try {
            for (NetworkInterface ni : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                if (!ni.isUp() || ni.isLoopback()) continue;
                for (InterfaceAddress ia : ni.getInterfaceAddresses()) {
                    InetAddress a = ia.getAddress();
                    if (!(a instanceof Inet4Address) || !a.isSiteLocalAddress()) continue;
                    byte[] b = a.getAddress();
                    String prefix = (b[0] & 0xff) + "." + (b[1] & 0xff) + "." + (b[2] & 0xff) + ".";
                    int self = b[3] & 0xff;
                    for (int i = 1; i < 255; i++) {
                        if (i != self) out.add(prefix + i);
                    }
                }
            }
        } catch (IOException e) {
            android.util.Log.w("Encaje", "buscar PCs: " + e);
        }
        return out;
    }

    /** Pide /info; {@code null} si ahí no hay un servidor de Encaje. */
    private static JSONObject probe(String host, int port) {
        try {
            JSONObject info = info(host, port, CONNECT_MS, READ_MS);
            if (info == null) return null;
            return new JSONObject()
                    .put("host", host)
                    .put("port", port)
                    .put("name", info.optString("name", host))
                    .put("id", info.optString("id", host))
                    .put("owner", info.optString("owner", ""))
                    .put("extend", info.optBoolean("extend"))
                    .put("width", info.optInt("width"))
                    .put("height", info.optInt("height"));
        } catch (JSONException e) {
            return null;
        }
    }

    /**
     * El /info tal cual, o {@code null}. Va por un socket propio y no por el
     * WebView: los WebView recientes (Chrome 142+, «Local Network Access»)
     * bloquean las peticiones de la página local del lanzador a IP privadas.
     */
    static JSONObject info(String host, int port, int connectMs, int readMs) {
        try {
            return fetchInfo(host, port, connectMs, readMs);
        } catch (IOException | JSONException e) {
            return null;
        }
    }

    /**
     * Como {@link #info}, con paciencia: para cuando la persona eligió el PC
     * (QR o dirección escrita). El primer contacto por WiFi puede tardar
     * varios segundos (la tablet saliendo del ahorro de energía, el ARP de un
     * equipo nuevo), así que se reintenta. Si no hay respuesta devuelve
     * {@code {"error": motivo}}: "refused" (el PC está pero Encaje no escucha),
     * "blocked" (un cortafuegos lo rechaza al momento), "absent" (nadie tiene
     * esa IP: el PC cambió de dirección o está en otra red), "timeout" (no
     * contesta: cortafuegos que descarta, o una WiFi que aísla los aparatos),
     * "nonet" (sin red) u "other".
     */
    static JSONObject infoPatient(String host, int port) {
        String why = null;
        int[] waits = {2500, 4000, 6000};
        for (int i = 0; i < waits.length; i++) {
            long start = android.os.SystemClock.elapsedRealtime();
            String now;
            try {
                JSONObject info = fetchInfo(host, port, waits[i], 4000);
                if (info != null) return info;
                why = "other"; // contesta, pero no es Encaje
                break;
            } catch (java.net.SocketTimeoutException e) {
                now = "timeout";
            } catch (java.net.NoRouteToHostException e) {
                now = unreachable(start);
            } catch (java.net.ConnectException e) {
                String m = String.valueOf(e.getMessage());
                if (m.contains("ECONNREFUSED")) now = "refused";
                else if (m.contains("EHOSTUNREACH")) now = unreachable(start);
                else if (m.contains("ENETUNREACH")) now = "nonet";
                else if (m.contains("ETIMEDOUT")) now = "timeout";
                else now = "other";
            } catch (IOException | JSONException e) {
                now = "other";
            }
            android.util.Log.i("Encaje", "probar " + host + ":" + port + " intento " + (i + 1) + ": " + now);
            // Un intento puede fallar por algo genérico después de uno claro: manda el más concreto.
            if (why == null || rank(now) < rank(why)) why = now;
            if (why.equals("refused") || why.equals("nonet")) break; // no va a cambiar
        }
        try {
            return new JSONObject().put("error", why);
        } catch (JSONException e) {
            return null;
        }
    }

    private static int rank(String why) {
        switch (why) {
            case "refused": return 0;
            case "blocked": return 1;
            case "nonet": return 2;
            case "absent": return 3;
            case "timeout": return 4;
            default: return 5;
        }
    }

    /**
     * EHOSTUNREACH sale en dos casos: un cortafuegos que rechaza (ICMP, llega
     * en milisegundos) o una IP sin nadie detrás (falla el ARP, tarda unos
     * segundos). Se distinguen por el tiempo.
     */
    private static String unreachable(long start) {
        return android.os.SystemClock.elapsedRealtime() - start < 1000 ? "blocked" : "absent";
    }

    private static JSONObject fetchInfo(String host, int port, int connectMs, int readMs) throws IOException, JSONException {
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress(host, port), connectMs);
            s.setSoTimeout(readMs);
            OutputStream out = s.getOutputStream();
            out.write(("GET /info HTTP/1.0\r\nHost: " + host + "\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
            out.flush();
            InputStream in = s.getInputStream();
            ByteArrayOutputStream body = new ByteArrayOutputStream();
            byte[] buf = new byte[1024];
            for (int n; body.size() < 8192 && (n = in.read(buf)) > 0; ) body.write(buf, 0, n);
            String text = new String(body.toByteArray(), StandardCharsets.UTF_8);
            int start = text.indexOf("\r\n\r\n");
            if (start < 0) return null;
            JSONObject info = new JSONObject(text.substring(start + 4));
            return info.has("auto_size") ? info : null; // si no, otro servicio en ese puerto
        }
    }
}
