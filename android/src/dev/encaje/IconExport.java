package dev.encaje;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.drawable.Drawable;

import java.io.File;
import java.io.FileOutputStream;
import java.util.List;

/**
 * Guarda el icono de cada app del cajón para que el PC los muestre (el menú
 * de apps del notch, los accesos directos). Lo pide el PC por adb:
 *
 *   am broadcast -n dev.encaje/.IconExport
 *
 * Desde el servidor de shell (app_process) los recursos de las apps no
 * cargan; desde una app normal, sí. Deja los PNG (128 px) en
 * Android/data/dev.encaje/files/icons/, que adb puede leer, y al final un
 * archivo ".listo". Sólo lo puede llamar quien tenga DUMP: adb, no otras apps.
 */
public final class IconExport extends BroadcastReceiver {
    private static final int SIZE = 128;

    @Override
    public void onReceive(Context context, Intent intent) {
        final PendingResult done = goAsync();
        final Context app = context.getApplicationContext();
        new Thread(() -> {
            try {
                export(app);
            } catch (Exception e) {
                android.util.Log.w("Encaje", "iconos: " + e);
            } finally {
                done.finish();
            }
        }, "encaje-iconos").start();
    }

    private static void export(Context context) throws Exception {
        File dir = new File(context.getExternalFilesDir(null), "icons");
        File ready = new File(dir, ".listo");
        dir.mkdirs();
        ready.delete();
        PackageManager pm = context.getPackageManager();
        Intent main = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER);
        List<ResolveInfo> apps = pm.queryIntentActivities(main, 0);
        for (ResolveInfo r : apps) {
            String pkg = r.activityInfo.packageName;
            try {
                save(r.loadIcon(pm), new File(dir, pkg + ".png"));
            } catch (Exception e) {
                android.util.Log.w("Encaje", "icono de " + pkg + ": " + e);
            }
        }
        new FileOutputStream(ready).close();
    }

    private static void save(Drawable d, File to) throws Exception {
        Bitmap bmp = Bitmap.createBitmap(SIZE, SIZE, Bitmap.Config.ARGB_8888);
        Canvas c = new Canvas(bmp);
        d.setBounds(0, 0, SIZE, SIZE);
        d.draw(c);
        try (FileOutputStream out = new FileOutputStream(to)) {
            bmp.compress(Bitmap.CompressFormat.PNG, 100, out);
        }
        bmp.recycle();
    }
}
