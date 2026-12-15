package io.github.trovoy.neatlive;

import android.app.Activity;
import android.content.Intent;
import android.graphics.drawable.ColorDrawable;
import android.os.Bundle;

/**
 * The app's entry, kept underneath MainActivity in the same task. When the
 * video goes into the picture-in-picture window, Android moves only
 * MainActivity into it; this stays behind, so the app is still in the
 * recent apps list. Opening it from there (or from the app icon) brings the
 * player back; swiping it away closes the small window too.
 */
public class LauncherActivity extends Activity {
    private boolean started;
    private boolean leaving;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        getWindow().setBackgroundDrawable(new ColorDrawable(0xFF0E0F12));
        started = saved != null && saved.getBoolean("started");
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (!started || !MainActivity.closedByBack) {
            started = true;
            startActivity(new Intent(this, MainActivity.class));
            overridePendingTransition(0, 0);
        } else {
            // The app was closed from inside: nothing to stay for.
            leaving = true;
            finish();
            overridePendingTransition(0, 0);
        }
    }

    @Override
    protected void onSaveInstanceState(Bundle out) {
        super.onSaveInstanceState(out);
        out.putBoolean("started", started);
    }

    @Override
    protected void onDestroy() {
        // Swiped away in the recent apps list: the small window goes with it.
        if (!leaving && isFinishing()) {
            MainActivity.closeSmallWindow();
        }
        super.onDestroy();
    }
}
