package dev.encaje;

import android.content.Context;
import android.net.wifi.WifiManager;
import android.os.Build;

/** Mientras se ve el monitor, la WiFi del aparato no entra en ahorro de
 *  energía. Con el ahorro la radio se duerme entre frames y cada paquete
 *  espera al siguiente despertar (picos de 50–150 ms aunque el PC esté al
 *  lado): el PC lo toma por congestión y baja la definición. */
final class WifiPerf {
    private static WifiManager.WifiLock lock;

    static synchronized void acquire(Context ctx) {
        try {
            if (lock == null) {
                WifiManager wm = (WifiManager) ctx.getApplicationContext().getSystemService(Context.WIFI_SERVICE);
                if (wm == null) return;
                // FULL_LOW_LATENCY (Android 10+) quita el ahorro y prioriza la
                // latencia con la pantalla encendida; antes, HIGH_PERF.
                int mode = Build.VERSION.SDK_INT >= 29 ? 4 /* WIFI_MODE_FULL_LOW_LATENCY */
                        : Build.VERSION.SDK_INT >= 12 ? 3 /* WIFI_MODE_FULL_HIGH_PERF */ : 1;
                lock = wm.createWifiLock(mode, "encaje:monitor");
                lock.setReferenceCounted(false);
            }
            if (!lock.isHeld()) lock.acquire();
        } catch (RuntimeException e) {
            // Sin permiso o sin WiFi: el monitor funciona igual.
        }
    }

    static synchronized void release() {
        try {
            if (lock != null && lock.isHeld()) lock.release();
        } catch (RuntimeException ignored) {
        }
    }
}
