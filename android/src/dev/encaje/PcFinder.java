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
        Set<String> alive = Collections.synchronizedSet(new LinkedHashSet<>());
        // Primero por broadcast: en redes grandes es lo único que llega a tiempo.
        for (Map.Entry<String, JSONObject> e : broadcast(port, 1200).entrySet()) {
            JSONObject pc = probe(e.getKey(), e.getValue().optInt("port", port));
            if (pc != null) {
                alive.add(e.getKey());
                found.put(e.getKey(), pc);
            }
        }
        List<String> hosts = candidates();
        hosts.removeAll(alive);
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

    /** Más grande no: tardaría minutos. Para eso está el broadcast. */
    private static final int MAX_PREFIX_BITS = 22;

    /**
     * Las direcciones de cada red local, sin la propia. Se mira la red de
     * verdad (/24, /23, /22…), hasta /22 (1022 equipos) alrededor de la
     * tablet; antes solo la /24, y en redes /22 o más grandes (universidad,
     * oficina, algunos routers) el PC quedaba fuera.
     */
    private static List<String> candidates() {
        List<String> out = new ArrayList<>();
        try {
            for (NetworkInterface ni : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                if (!ni.isUp() || ni.isLoopback()) continue;
                for (InterfaceAddress ia : ni.getInterfaceAddresses()) {
                    InetAddress a = ia.getAddress();
                    if (!(a instanceof Inet4Address) || !a.isSiteLocalAddress()) continue;
                    int bits = ia.getNetworkPrefixLength();
                    if (bits <= 0 || bits > 30) bits = 24;
                    bits = Math.max(bits, MAX_PREFIX_BITS);
                    byte[] b = a.getAddress();
                    int self = ((b[0] & 0xff) << 24) | ((b[1] & 0xff) << 16) | ((b[2] & 0xff) << 8) | (b[3] & 0xff);
                    int mask = bits == 0 ? 0 : -1 << (32 - bits);
                    int net = self & mask, size = 1 << (32 - bits);
                    // Primero la /24 propia (lo más probable), después el resto.
                    int near = self & 0xffffff00;
                    for (int i = 1; i < 255; i++) {
                        int ip = near | i;
                        if (ip != self && (ip & mask) == net) out.add(ip(ip));
                    }
                    for (int i = 1; i < size - 1; i++) {
                        int ip = net | i;
                        if (ip != self && (ip & 0xffffff00) != near) out.add(ip(ip));
                    }
                }
            }
        } catch (IOException e) {
            android.util.Log.w("Encaje", "buscar PCs: " + e);
        }
        return out;
    }

    private static String ip(int v) {
        return ((v >>> 24) & 0xff) + "." + ((v >>> 16) & 0xff) + "." + ((v >>> 8) & 0xff) + "." + (v & 0xff);
    }

    /**
     * Pregunta «¿hay un Encaje?» por broadcast UDP al puerto del visor y
     * junta las respuestas durante {@code waitMs}: IP → {@code {id,name,port}}.
     * Vacío si la red filtra el broadcast o el PC es de una versión anterior.
     */
    static Map<String, JSONObject> broadcast(int port, int waitMs) {
        Map<String, JSONObject> out = new LinkedHashMap<>();
        try (java.net.DatagramSocket s = new java.net.DatagramSocket()) {
            s.setBroadcast(true);
            byte[] ask = "ENCAJE?".getBytes(StandardCharsets.US_ASCII);
            Set<InetAddress> targets = new LinkedHashSet<>();
            targets.add(InetAddress.getByName("255.255.255.255"));
            for (NetworkInterface ni : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                if (!ni.isUp() || ni.isLoopback()) continue;
                for (InterfaceAddress ia : ni.getInterfaceAddresses()) {
                    if (ia.getBroadcast() != null) targets.add(ia.getBroadcast());
                }
            }
            // Dos rondas: el primer paquete a veces se pierde con la WiFi dormida.
            for (int round = 0; round < 2; round++) {
                for (InetAddress t : targets) {
                    try {
                        s.send(new java.net.DatagramPacket(ask, ask.length, t, port));
                    } catch (IOException ignored) { }
                }
            }
            long until = android.os.SystemClock.elapsedRealtime() + waitMs;
            byte[] buf = new byte[1024];
            while (true) {
                long left = until - android.os.SystemClock.elapsedRealtime();
                if (left <= 0) break;
                s.setSoTimeout((int) left);
                java.net.DatagramPacket p = new java.net.DatagramPacket(buf, buf.length);
                try {
                    s.receive(p);
                } catch (java.net.SocketTimeoutException e) {
                    break;
                }
                try {
                    JSONObject reply = new JSONObject(new String(p.getData(), 0, p.getLength(), StandardCharsets.UTF_8));
                    if (reply.optInt("encaje") == 1) out.put(p.getAddress().getHostAddress(), reply);
                } catch (JSONException ignored) { }
            }
        } catch (IOException e) {
            android.util.Log.i("Encaje", "broadcast: " + e);
        }
        return out;
    }

    /**
     * Busca el PC {@code id} en la red de ahora (para cuando la tablet o el
     * PC cambiaron de red y su IP ya no es la de antes). Prueba primero las
     * direcciones de {@code hints}, después el broadcast y al final la red
     * equipo por equipo. Devuelve la IP o {@code null}.
     */
    static String locate(String id, int port, List<String> hints) {
        if (id == null || id.isEmpty()) return null;
        for (String h : hints) {
            JSONObject info = info(h, port, 700, 1200);
            if (info != null && id.equals(info.optString("id"))) return h;
        }
        for (Map.Entry<String, JSONObject> e : broadcast(port, 1500).entrySet()) {
            if (id.equals(e.getValue().optString("id"))) return e.getKey();
        }
        List<String> hosts = candidates();
        java.util.concurrent.atomic.AtomicReference<String> hit = new java.util.concurrent.atomic.AtomicReference<>();
        ExecutorService pool = Executors.newFixedThreadPool(THREADS);
        for (String host : hosts) {
            pool.execute(() -> {
                if (hit.get() != null) return;
                JSONObject info = info(host, port, CONNECT_MS, READ_MS);
                if (info != null && id.equals(info.optString("id"))) hit.compareAndSet(null, host);
            });
        }
        pool.shutdown();
        try {
            pool.awaitTermination(40, TimeUnit.SECONDS);
        } catch (InterruptedException e) {
            pool.shutdownNow();
        }
        return hit.get();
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
