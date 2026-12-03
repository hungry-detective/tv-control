package com.tvcontrol.mirror;

import android.app.Activity;
import android.content.Context;
import android.os.Bundle;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.drawable.Drawable;

import java.io.File;
import java.io.FileOutputStream;
import java.io.OutputStreamWriter;
import java.io.Writer;

/**
 * Writes the icon and name of every TV app to the app's files/icons (read with run-as),
 * so TV Control on the laptop can show real app icons:
 * adb shell am start -W -n com.tvcontrol.mirror/.IconExporter   (invisible; closes at once)
 */
public class IconExporter extends Activity {
    static final int SIZE = 96;

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        export(this);
        finish();
    }

    static void export(Context ctx) {
        PackageManager pm = ctx.getPackageManager();
        File dir = new File(ctx.getFilesDir(), "icons");
        dir.mkdirs();
        Intent q = new Intent(Intent.ACTION_MAIN);
        q.addCategory(Intent.CATEGORY_LEANBACK_LAUNCHER);
        int n = 0;
        try (Writer names = new OutputStreamWriter(new FileOutputStream(new File(dir, "names.txt")), "UTF-8")) {
            for (ResolveInfo ri : pm.queryIntentActivities(q, 0)) {
                String pkg = ri.activityInfo.packageName;
                try {
                    names.write(pkg + "\t" + ri.loadLabel(pm) + "\n");
                    Drawable d = ri.activityInfo.loadIcon(pm);
                    Bitmap b = Bitmap.createBitmap(SIZE, SIZE, Bitmap.Config.ARGB_8888);
                    d.setBounds(0, 0, SIZE, SIZE);
                    d.draw(new Canvas(b));
                    try (FileOutputStream out = new FileOutputStream(new File(dir, pkg + ".png"))) {
                        b.compress(Bitmap.CompressFormat.PNG, 100, out);
                    }
                    b.recycle();
                    n++;
                } catch (Exception ignored) {
                    // one broken app must not stop the rest
                }
            }
        } catch (Exception ignored) {
        }
    }
}
