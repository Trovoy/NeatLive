package io.github.trovoy.neatlive;

import android.app.Activity;
import android.app.Dialog;
import android.app.NativeActivity;
import android.app.PendingIntent;
import android.app.PictureInPictureParams;
import android.app.RemoteAction;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.res.Configuration;
import android.graphics.Color;
import android.graphics.Rect;
import android.graphics.drawable.Icon;
import android.graphics.drawable.GradientDrawable;
import android.media.AudioManager;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.provider.Settings;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import android.util.Rational;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.webkit.CookieManager;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.util.Collections;
import java.util.concurrent.ConcurrentLinkedQueue;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * The Rust app runs inside NativeActivity; this adds what only Java can do.
 * Rust calls the public methods through JNI from its own thread and reads
 * what happened with takeEvent() (one string per event, fields split by
 * tabs), so nothing here calls back into native code.
 */
public class MainActivity extends NativeActivity {
    private static final ConcurrentLinkedQueue<String> events = new ConcurrentLinkedQueue<>();
    private final Handler main = new Handler(Looper.getMainLooper());
    // For LauncherActivity underneath: whether the app was closed with Back
    // (then it goes too), and the way to close the small window when the app
    // is swiped away from recent apps.
    static boolean closedByBack;
    private static MainActivity current;

    static void closeSmallWindow() {
        MainActivity a = current;
        if (a != null && a.isInPictureInPictureMode()) {
            a.finishAndRemoveTask();
        }
    }

    @Override
    protected void onPause() {
        // Closing (Back on the home page): the entry underneath goes too.
        if (isFinishing()) closedByBack = true;
        else enterPip();
        super.onPause();
    }

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        closedByBack = false;
        current = this;
        fastestRefresh();
    }

    // Without asking, the system runs the app at 60Hz even on a 120/165Hz
    // screen: ask for the fastest mode at the current resolution.
    private float refresh;

    // The drawing surface asks for that rate as well. ColorOS goes by its own
    // high-refresh list instead: an app on it runs at the screen's top rate.
    @Override
    public void surfaceChanged(android.view.SurfaceHolder holder, int format, int width, int height) {
        super.surfaceChanged(holder, format, width, height);
        if (Build.VERSION.SDK_INT >= 30 && refresh > 0) {
            try {
                holder.getSurface().setFrameRate(refresh, android.view.Surface.FRAME_RATE_COMPATIBILITY_DEFAULT);
            } catch (RuntimeException e) {
                android.util.Log.w("NeatLive", "setFrameRate: " + e);
            }
        }
    }

    @SuppressWarnings("deprecation")
    private void fastestRefresh() {
        android.view.Display d = getWindowManager().getDefaultDisplay();
        android.view.Display.Mode cur = d.getMode();
        android.view.Display.Mode best = null;
        for (android.view.Display.Mode m : d.getSupportedModes()) {
            if (m.getPhysicalWidth() == cur.getPhysicalWidth() && m.getPhysicalHeight() == cur.getPhysicalHeight()
                    // Up to 165Hz: faster modes (185Hz on some phones) are for games.
                    && m.getRefreshRate() < 166f && (best == null || m.getRefreshRate() > best.getRefreshRate())) best = m;
        }
        if (best == null) best = cur;
        refresh = best.getRefreshRate();
        android.util.Log.i("NeatLive", "refresh " + refresh + "Hz (screen at " + cur.getRefreshRate() + "Hz)");
        WindowManager.LayoutParams p = getWindow().getAttributes();
        p.preferredDisplayModeId = best.getModeId();
        p.preferredRefreshRate = best.getRefreshRate();
        getWindow().setAttributes(p);
    }
    private volatile boolean pipWanted;
    private Dialog login;

    public String takeEvent() {
        return events.poll();
    }

    // ------------------------------------------------ picture in picture

    // The window takes the video's shape, grows out of where the video is
    // on screen, and carries a play / pause button. All on the main thread.
    private static final String PIP_ACTION = "io.github.trovoy.neatlive.PIP_PLAY";
    private int pipW = 16, pipH = 9;
    private final Rect pipFrom = new Rect();
    private boolean pipPaused;
    private BroadcastReceiver pipReceiver;

    /** Whether leaving the app now should shrink the video into a window. */
    public void setPipWanted(boolean on) {
        main.post(() -> {
            pipWanted = on;
            applyPip();
        });
    }

    /** The video's size, and where it is in the window (pixels). */
    public void setPipVideo(int w, int h, int left, int top, int right, int bottom) {
        main.post(() -> {
            if (w > 0 && h > 0) {
                pipW = w;
                pipH = h;
            }
            pipFrom.set(left, top, right, bottom);
            applyPip();
        });
    }

    public void setPipPaused(boolean paused) {
        main.post(() -> {
            pipPaused = paused;
            applyPip();
        });
    }

    private PictureInPictureParams pipParams() {
        // Android takes ratios between 1:2.39 and 2.39:1 only.
        float r = Math.max(1 / 2.39f, Math.min(2.39f, pipW / (float) pipH));
        PictureInPictureParams.Builder b = new PictureInPictureParams.Builder()
                .setAspectRatio(new Rational(Math.round(r * 1000), 1000));
        if (!pipFrom.isEmpty()) {
            b.setSourceRectHint(new Rect(pipFrom));
        }
        if (pipReceiver == null) {
            pipReceiver = new BroadcastReceiver() {
                @Override
                public void onReceive(Context c, Intent i) {
                    events.add("pip-play");
                }
            };
            IntentFilter filter = new IntentFilter(PIP_ACTION);
            if (Build.VERSION.SDK_INT >= 33) {
                registerReceiver(pipReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
            } else {
                registerReceiver(pipReceiver, filter);
            }
        }
        PendingIntent pi = PendingIntent.getBroadcast(this, 0,
                new Intent(PIP_ACTION).setPackage(getPackageName()), PendingIntent.FLAG_IMMUTABLE);
        String label = pipPaused ? "播放" : "暂停";
        Icon icon = Icon.createWithResource(this, pipPaused ? android.R.drawable.ic_media_play : android.R.drawable.ic_media_pause);
        b.setActions(Collections.singletonList(new RemoteAction(icon, label, label, pi)));
        if (Build.VERSION.SDK_INT >= 31) {
            b.setAutoEnterEnabled(pipWanted).setSeamlessResizeEnabled(false);
        }
        return b.build();
    }

    private void applyPip() {
        try {
            setPictureInPictureParams(pipParams());
        } catch (RuntimeException e) {
            events.add("log\tpip params: " + e);
        }
    }

    // Android 12+ enters by itself (setAutoEnterEnabled) when the user goes
    // home, but not on every way out: from the recent apps list, a tap on its
    // empty space leads home without it. So the app asks as well, whenever
    // the user leaves and whenever it is paused.
    @Override
    protected void onUserLeaveHint() {
        super.onUserLeaveHint();
        enterPip();
    }

    private void enterPip() {
        if (!pipWanted || isInPictureInPictureMode() || isFinishing()) return;
        // Not when the screen is going off: that is not leaving.
        if (!getSystemService(PowerManager.class).isInteractive()) return;
        try {
            enterPictureInPictureMode(pipParams());
        } catch (RuntimeException e) {
            events.add("log\tpip: " + e);
        }
    }

    @Override
    protected void onDestroy() {
        if (current == this) current = null;
        if (pipReceiver != null) {
            unregisterReceiver(pipReceiver);
            pipReceiver = null;
        }
        super.onDestroy();
    }

    @Override
    public void onPictureInPictureModeChanged(boolean in, Configuration config) {
        super.onPictureInPictureModeChanged(in, config);
        events.add(in ? "pip\t1" : "pip\t0");
        if (!in && stopped) closeDismissed();
    }

    // The small window closed by the user: the video has stopped, and the
    // player is done. It goes with its own task, so recent apps keep the one
    // entry underneath (LauncherActivity), which opens the app again.
    private boolean stopped;

    @Override
    protected void onStart() {
        super.onStart();
        stopped = false;
    }

    @Override
    protected void onStop() {
        super.onStop();
        stopped = true;
        // The screen going off stops the small window as well; that is not closing it.
        if (isInPictureInPictureMode() && getSystemService(PowerManager.class).isInteractive()) {
            closeDismissed();
        }
    }

    private void closeDismissed() {
        if (!isFinishing()) finishAndRemoveTask();
    }

    // Some ways back from the small window skip the call above; the window
    // changing size, or coming back into focus, says it just as well.
    @Override
    public void onConfigurationChanged(Configuration config) {
        super.onConfigurationChanged(config);
        events.add(isInPictureInPictureMode() ? "pip\t1" : "pip\t0");
    }

    // ------------------------------------------------ brightness and volume

    /** This window's brightness 0..1; the system setting when it has none. */
    public float getBrightness() {
        float b = getWindow().getAttributes().screenBrightness;
        if (b >= 0) return b;
        try {
            return Settings.System.getInt(getContentResolver(), Settings.System.SCREEN_BRIGHTNESS) / 255f;
        } catch (Settings.SettingNotFoundException e) {
            return 0.5f;
        }
    }

    /** Only this window, and only until the app leaves; -1 follows the system again. */
    // Fullscreen video: the status bar and the gesture bar are hidden; a
    // swipe from an edge shows them for a moment.
    private boolean immersive;
    private int uiBefore;

    public void setImmersive(boolean on) {
        main.post(() -> {
            if (immersive == on) return;
            immersive = on;
            applyImmersive();
        });
    }

    @SuppressWarnings("deprecation")
    private void applyImmersive() {
        Window w = getWindow();
        if (Build.VERSION.SDK_INT >= 30) {
            android.view.WindowInsetsController c = w.getInsetsController();
            if (c == null) return;
            if (immersive) {
                c.setSystemBarsBehavior(android.view.WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                c.hide(android.view.WindowInsets.Type.systemBars());
            } else {
                c.show(android.view.WindowInsets.Type.systemBars());
            }
        } else {
            View d = w.getDecorView();
            if (immersive) {
                uiBefore = d.getSystemUiVisibility();
                d.setSystemUiVisibility(uiBefore | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                        | View.SYSTEM_UI_FLAG_FULLSCREEN | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                        | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN);
            } else {
                d.setSystemUiVisibility(uiBefore);
            }
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus && !isInPictureInPictureMode()) events.add("pip\t0");
        // Back from another app or a dialog: hide the bars again.
        if (hasFocus && immersive) applyImmersive();
    }

    /** Window flags (WindowManager.LayoutParams.FLAG_*), set on the UI thread. */
    public void setWindowFlags(int add, int remove) {
        main.post(() -> {
            Window w = getWindow();
            w.clearFlags(remove);
            w.addFlags(add);
        });
    }

    public void setBrightness(float b) {
        main.post(() -> {
            Window w = getWindow();
            WindowManager.LayoutParams p = w.getAttributes();
            p.screenBrightness = b < 0 ? WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE : Math.max(0.01f, Math.min(1f, b));
            w.setAttributes(p);
        });
    }

    /** Media volume 0..1. */
    public float getVolume() {
        AudioManager a = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
        int max = a.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
        return max > 0 ? (float) a.getStreamVolume(AudioManager.STREAM_MUSIC) / max : 0f;
    }

    public void setVolume(float v) {
        AudioManager a = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
        int max = a.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
        a.setStreamVolume(AudioManager.STREAM_MUSIC, Math.round(Math.max(0f, Math.min(1f, v)) * max), 0);
    }

    // ------------------------------------------------ LAN sync

    public String deviceName() {
        String m = Build.MODEL == null ? "" : Build.MODEL;
        String b = Build.MANUFACTURER == null ? "" : Build.MANUFACTURER;
        return m.toLowerCase().startsWith(b.toLowerCase()) ? m : (b + " " + m).trim();
    }

    private android.net.wifi.WifiManager.MulticastLock multicast;

    /** Wi-Fi drops broadcast packets to save power unless this is held. */
    public void setMulticast(boolean on) {
        try {
            if (multicast == null) {
                android.net.wifi.WifiManager w = (android.net.wifi.WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
                multicast = w.createMulticastLock("neatlive-sync");
                multicast.setReferenceCounted(false);
            }
            if (on) multicast.acquire(); else multicast.release();
        } catch (RuntimeException e) {
            events.add("log\tmulticast: " + e);
        }
    }

    // ------------------------------------------------ secrets

    private static final String KEY = "neatlive-secrets";

    private static SecretKey key() throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        if (ks.containsAlias(KEY)) {
            return ((KeyStore.SecretKeyEntry) ks.getEntry(KEY, null)).getSecretKey();
        }
        KeyGenerator g = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        g.init(new KeyGenParameterSpec.Builder(KEY, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return g.generateKey();
    }

    /** Encrypted with a key that never leaves this phone's keystore; null on failure. */
    public String seal(String plain) {
        try {
            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.ENCRYPT_MODE, key());
            byte[] out = c.doFinal(plain.getBytes(StandardCharsets.UTF_8));
            return Base64.encodeToString(c.getIV(), Base64.NO_WRAP) + "." + Base64.encodeToString(out, Base64.NO_WRAP);
        } catch (Exception e) {
            events.add("log\tseal: " + e);
            return null;
        }
    }

    public String unseal(String sealed) {
        try {
            int dot = sealed.indexOf('.');
            byte[] iv = Base64.decode(sealed.substring(0, dot), Base64.NO_WRAP);
            byte[] data = Base64.decode(sealed.substring(dot + 1), Base64.NO_WRAP);
            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, iv));
            return new String(c.doFinal(data), StandardCharsets.UTF_8);
        } catch (Exception e) {
            events.add("log\tunseal: " + e);
            return null;
        }
    }

    // ------------------------------------------------ web login

    private int dp(float v) {
        return Math.round(TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, v, getResources().getDisplayMetrics()));
    }

    private TextView label(String text, float sp, boolean bold, int color) {
        TextView t = new TextView(this);
        t.setText(text);
        t.setTextSize(TypedValue.COMPLEX_UNIT_SP, sp);
        t.setTextColor(color);
        if (bold) t.setTypeface(android.graphics.Typeface.DEFAULT_BOLD);
        t.setGravity(Gravity.CENTER_VERTICAL);
        return t;
    }

    /**
     * The platform's own login page, full screen. Done when doneKey shows up
     * among the cookies sent to any of cookieUrls (split by spaces), or when
     * 完成 is tapped. Reports "login\t<site>\t<cookie>" or "login\t<site>\t"
     * when closed without one. The WebView keeps no cookies afterwards.
     */
    public void openLogin(String site, String title, String url, String cookieUrls, String doneKey, String userAgent, String script, boolean hidden) {
        main.post(() -> {
            if (login != null) return;
            CookieManager cm = CookieManager.getInstance();

            Dialog d = new Dialog(this, android.R.style.Theme_DeviceDefault_NoActionBar_Fullscreen);
            login = d;
            int bg = Color.rgb(0x11, 0x12, 0x15);
            LinearLayout root = new LinearLayout(this);
            root.setOrientation(LinearLayout.VERTICAL);
            root.setBackgroundColor(bg);
            root.setFitsSystemWindows(true);

            // Header as in the app: back, title, 完成 capsule.
            LinearLayout bar = new LinearLayout(this);
            bar.setGravity(Gravity.CENTER_VERTICAL);
            bar.setPadding(dp(4), 0, dp(16), 0);
            TextView back = label("‹", 30, false, Color.rgb(0xF6, 0xF6, 0xF7));
            back.setGravity(Gravity.CENTER);
            back.setPadding(0, 0, 0, dp(4));
            bar.addView(back, new LinearLayout.LayoutParams(dp(44), dp(44)));
            TextView head = label(title, 18, true, Color.rgb(0xF6, 0xF6, 0xF7));
            bar.addView(head, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
            TextView done = label("完成", 14, true, Color.rgb(0x24, 0x14, 0x08));
            done.setGravity(Gravity.CENTER);
            done.setPadding(dp(16), 0, dp(16), 0);
            GradientDrawable pill = new GradientDrawable();
            pill.setColor(Color.rgb(0xFF, 0x90, 0x53));
            pill.setCornerRadius(dp(17));
            done.setBackground(pill);
            bar.addView(done, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, dp(34)));
            root.addView(bar, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(56)));

            // Sites that also log in by QR code: the same switch as the app's
            // QR page, with 网页登录 picked.
            TextView toQr = null;
            if (hidden || site.equals("bilibili") || site.equals("douyu")) {
                LinearLayout seg = new LinearLayout(this);
                seg.setPadding(dp(3), dp(3), dp(3), dp(3));
                GradientDrawable segBg = new GradientDrawable();
                segBg.setColor(bg);
                segBg.setStroke(dp(1), Color.argb(0x14, 0xFF, 0xFF, 0xFF));
                segBg.setCornerRadius(dp(10));
                seg.setBackground(segBg);
                toQr = label("扫码登录", 13, false, Color.rgb(0x99, 0x9C, 0xA7));
                toQr.setGravity(Gravity.CENTER);
                seg.addView(toQr, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f));
                TextView webTab = label("网页登录", 13, true, Color.rgb(0xF6, 0xF6, 0xF7));
                webTab.setGravity(Gravity.CENTER);
                GradientDrawable on = new GradientDrawable();
                on.setColor(Color.rgb(0x26, 0x27, 0x2C));
                on.setCornerRadius(dp(7));
                webTab.setBackground(on);
                LinearLayout.LayoutParams wp = new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f);
                wp.leftMargin = dp(2);
                seg.addView(webTab, wp);
                LinearLayout.LayoutParams sp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(36));
                sp.setMargins(dp(16), dp(4), dp(16), dp(10));
                root.addView(seg, sp);
            }

            WebView web = new WebView(this);
            WebSettings s = web.getSettings();
            s.setJavaScriptEnabled(true);
            s.setDomStorageEnabled(true);
            s.setMediaPlaybackRequiresUserGesture(true);
            s.setUseWideViewPort(true);
            s.setLoadWithOverviewMode(true);
            s.setBuiltInZoomControls(true);
            s.setDisplayZoomControls(false);
            if (userAgent != null && !userAgent.isEmpty()) s.setUserAgentString(userAgent);
            cm.setAcceptCookie(true);
            cm.setAcceptThirdPartyCookies(web, true);
            if (hidden) {
                // The page runs the site's QR login for the app's QR page and
                // reports here: pictures are saved as files, the rest is JSON.
                web.addJavascriptInterface(new Object() {
                    @android.webkit.JavascriptInterface
                    public void qr(String data) {
                        int comma = data.indexOf(',');
                        if (!data.startsWith("data:image/") || comma < 0) return;
                        try {
                            byte[] png = Base64.decode(data.substring(comma + 1), Base64.DEFAULT);
                            java.io.File file = new java.io.File(getCacheDir(), "login-qr-" + (++qrCount) + ".png");
                            try (java.io.FileOutputStream out = new java.io.FileOutputStream(file)) { out.write(png); }
                            new java.io.File(getCacheDir(), "login-qr-" + (qrCount - 2) + ".png").delete();
                            events.add("qrimg\t" + site + "\t" + file.getAbsolutePath());
                        } catch (Exception e) {
                            events.add("log\tqr picture: " + e);
                        }
                    }
                    @android.webkit.JavascriptInterface
                    public void post(String json) {
                        events.add("qrpage\t" + site + "\t" + json.replace('\t', ' ').replace('\n', ' '));
                    }
                }, "NeatLiveQr");
            }
            boolean desktop = userAgent != null && userAgent.contains("Windows");
            web.setWebViewClient(new WebViewClient() {
                @Override
                public void onPageStarted(WebView view, String u, android.graphics.Bitmap icon) {
                    if (desktop) view.evaluateJavascript(DESKTOP_TRAITS, null);
                }
                @Override
                public void onPageFinished(WebView view, String u) {
                    if (desktop) view.evaluateJavascript(DESKTOP_TRAITS, null);
                    if (script != null && !script.isEmpty()) view.evaluateJavascript(script, null);
                }
            });
            root.addView(web, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

            TextView hint = label("在平台的网页上登录，登好后会自动返回，也可以点右上角「完成」。\n登录信息用系统密钥库加密，只存在这台手机上，同步时不会发出去。", 12, false, Color.rgb(0x99, 0x9C, 0xA7));
            hint.setGravity(Gravity.CENTER);
            hint.setPadding(dp(20), dp(12), dp(20), dp(16));
            hint.setLineSpacing(0, 1.3f);
            root.addView(hint, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

            String[] urls = cookieUrls.split(" ");
            final boolean[] finished = {false};
            Runnable finish = () -> {
                if (finished[0]) return;
                finished[0] = true;
                StringBuilder all = new StringBuilder();
                java.util.HashSet<String> seen = new java.util.HashSet<>();
                for (String u : urls) {
                    String c = cm.getCookie(u);
                    if (c == null) continue;
                    for (String part : c.split(";")) {
                        String p = part.trim();
                        int eq = p.indexOf('=');
                        if (eq <= 0 || !seen.add(p.substring(0, eq))) continue;
                        if (all.length() > 0) all.append("; ");
                        all.append(p);
                    }
                }
                String cookie = all.toString();
                boolean ok = false;
                for (String part : cookie.split("; ")) {
                    if (part.startsWith(doneKey + "=") && part.length() > doneKey.length() + 1) ok = true;
                }
                events.add("login\t" + site + "\t" + (ok ? cookie : ""));
                resetCookies(KEEP_DOUYIN, null);
                web.stopLoading();
                web.destroy();
                d.dismiss();
                login = null;
            };
            Runnable poll = new Runnable() {
                @Override
                public void run() {
                    if (finished[0]) return;
                    for (String u : urls) {
                        String c = cm.getCookie(u);
                        if (c != null && (c.startsWith(doneKey + "=") || c.contains("; " + doneKey + "="))) {
                            // Let the page finish setting the rest.
                            main.postDelayed(finish, 1500);
                            return;
                        }
                    }
                    main.postDelayed(this, 1000);
                }
            };
            if (toQr != null) {
                toQr.setOnClickListener(v -> {
                    if (finished[0]) return;
                    if (hidden) {
                        setLoginShown(d, false);
                        return;
                    }
                    finished[0] = true;
                    events.add("qr\t" + site);
                    resetCookies(KEEP_DOUYIN, null);
                    web.stopLoading();
                    web.destroy();
                    d.dismiss();
                    login = null;
                });
            }
            done.setOnClickListener(v -> finish.run());
            if (hidden) {
                // Shown over the app's QR page: back goes back to it.
                back.setOnClickListener(v -> setLoginShown(d, false));
                d.setOnKeyListener((dlg, key, ev) -> {
                    if (key != android.view.KeyEvent.KEYCODE_BACK) return false;
                    if (ev.getAction() == android.view.KeyEvent.ACTION_UP) setLoginShown(d, false);
                    return true;
                });
            } else {
                back.setOnClickListener(v -> finish.run());
            }
            d.setOnCancelListener(x -> finish.run());
            loginWeb = web;
            loginClose = () -> {
                if (finished[0]) return;
                finished[0] = true;
                resetCookies(KEEP_DOUYIN, null);
                web.stopLoading();
                web.destroy();
                d.dismiss();
                login = null;
                loginWeb = null;
            };
            d.setContentView(root);
            Window w = d.getWindow();
            if (w != null) {
                w.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);
                w.setStatusBarColor(bg);
                w.setNavigationBarColor(bg);
                w.clearFlags(WindowManager.LayoutParams.FLAG_FULLSCREEN);
            }
            if (hidden) setLoginShown(d, false);
            d.show();
            // A fresh page: other sites' sessions go, Douyin keeps its device
            // (logging in again there drops only the old login).
            resetCookies(site.equals("douyin") ? DROP_DOUYIN_LOGIN : KEEP_DOUYIN, () -> {
                if (finished[0]) return;
                web.loadUrl(url);
                main.postDelayed(poll, 1000);
            });
        });
    }

    /**
     * Save a QR code (n×n modules, 1 = dark) to Pictures/NeatLive, white with
     * a quiet zone so a scanner reads it from the photo. Android 10 and later
     * need no permission for this; older ones are refused.
     */
    public boolean saveQr(byte[] dark, int n, String name) {
        if (Build.VERSION.SDK_INT < 29) return false;
        int scale = 12, size = (n + 8) * scale;
        int[] px = new int[size * size];
        java.util.Arrays.fill(px, Color.WHITE);
        for (int y = 0; y < n; y++)
            for (int x = 0; x < n; x++)
                if (dark[y * n + x] != 0)
                    for (int dy = 0; dy < scale; dy++)
                        java.util.Arrays.fill(px, (4 * scale + y * scale + dy) * size + 4 * scale + x * scale, (4 * scale + y * scale + dy) * size + 4 * scale + (x + 1) * scale, Color.BLACK);
        android.graphics.Bitmap bmp = android.graphics.Bitmap.createBitmap(px, size, size, android.graphics.Bitmap.Config.ARGB_8888);
        android.content.ContentValues v = new android.content.ContentValues();
        v.put(android.provider.MediaStore.Images.Media.DISPLAY_NAME, name);
        v.put(android.provider.MediaStore.Images.Media.MIME_TYPE, "image/png");
        v.put(android.provider.MediaStore.Images.Media.RELATIVE_PATH, "Pictures/NeatLive");
        android.content.ContentResolver cr = getContentResolver();
        android.net.Uri uri = cr.insert(android.provider.MediaStore.Images.Media.EXTERNAL_CONTENT_URI, v);
        if (uri == null) return false;
        try (java.io.OutputStream out = cr.openOutputStream(uri)) {
            return out != null && bmp.compress(android.graphics.Bitmap.CompressFormat.PNG, 100, out);
        } catch (java.io.IOException e) {
            cr.delete(uri, null, null);
            return false;
        }
    }

    /** Save a video frame (RGBA, top row first) to the phone's pictures. */
    public boolean saveFrame(byte[] rgba, int w, int h, String name) {
        if (Build.VERSION.SDK_INT < 29) return false;
        android.graphics.Bitmap bmp = android.graphics.Bitmap.createBitmap(w, h, android.graphics.Bitmap.Config.ARGB_8888);
        bmp.copyPixelsFromBuffer(java.nio.ByteBuffer.wrap(rgba));
        android.content.ContentValues v = new android.content.ContentValues();
        v.put(android.provider.MediaStore.Images.Media.DISPLAY_NAME, name);
        v.put(android.provider.MediaStore.Images.Media.MIME_TYPE, "image/jpeg");
        v.put(android.provider.MediaStore.Images.Media.RELATIVE_PATH, "Pictures/NeatLive");
        android.content.ContentResolver cr = getContentResolver();
        android.net.Uri uri = cr.insert(android.provider.MediaStore.Images.Media.EXTERNAL_CONTENT_URI, v);
        if (uri == null) return false;
        try (java.io.OutputStream out = cr.openOutputStream(uri)) {
            return out != null && bmp.compress(android.graphics.Bitmap.CompressFormat.JPEG, 92, out);
        } catch (java.io.IOException e) {
            cr.delete(uri, null, null);
            return false;
        } finally {
            bmp.recycle();
        }
    }

    private int qrCount;
    private Runnable loginClose;
    private WebView loginWeb;

    /** A hidden login page sits invisible above the app and lets touches through. */
    private void setLoginShown(Dialog d, boolean shown) {
        Window w = d.getWindow();
        if (w == null) return;
        WindowManager.LayoutParams p = w.getAttributes();
        p.alpha = shown ? 1f : 0f;
        p.dimAmount = 0f;
        w.setAttributes(p);
        int pass = WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE | WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE;
        if (shown) w.clearFlags(pass); else w.addFlags(pass);
        w.clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND);
    }

    /** Show the hidden login page (网页登录, or the site wants more than a scan). */
    public void showLogin(String script) {
        main.post(() -> {
            if (login == null) return;
            setLoginShown(login, true);
            if (loginWeb != null && script != null && !script.isEmpty()) loginWeb.evaluateJavascript(script, null);
        });
    }

    /** Run a script in the login page. */
    public void evalLogin(String script) {
        main.post(() -> { if (login != null && loginWeb != null) loginWeb.evaluateJavascript(script, null); });
    }

    /** Close the login page without reporting anything. */
    public void closeLogin() {
        main.post(() -> { if (loginClose != null && login != null) loginClose.run(); });
    }

    /** Copy a picture into Pictures/NeatLive, with a white margin for scanners. */
    public boolean savePicture(String path, String name) {
        if (Build.VERSION.SDK_INT < 29) return false;
        android.graphics.Bitmap src = android.graphics.BitmapFactory.decodeFile(path);
        if (src == null) return false;
        int pad = Math.max(src.getWidth(), src.getHeight()) / 8;
        android.graphics.Bitmap bmp = android.graphics.Bitmap.createBitmap(src.getWidth() + pad * 2, src.getHeight() + pad * 2, android.graphics.Bitmap.Config.ARGB_8888);
        android.graphics.Canvas c = new android.graphics.Canvas(bmp);
        c.drawColor(Color.WHITE);
        c.drawBitmap(src, pad, pad, null);
        android.content.ContentValues v = new android.content.ContentValues();
        v.put(android.provider.MediaStore.Images.Media.DISPLAY_NAME, name);
        v.put(android.provider.MediaStore.Images.Media.MIME_TYPE, "image/png");
        v.put(android.provider.MediaStore.Images.Media.RELATIVE_PATH, "Pictures/NeatLive");
        android.content.ContentResolver cr = getContentResolver();
        android.net.Uri uri = cr.insert(android.provider.MediaStore.Images.Media.EXTERNAL_CONTENT_URI, v);
        if (uri == null) return false;
        try (java.io.OutputStream out = cr.openOutputStream(uri)) {
            return out != null && bmp.compress(android.graphics.Bitmap.CompressFormat.PNG, 100, out);
        } catch (java.io.IOException e) {
            cr.delete(uri, null, null);
            return false;
        }
    }

    /** A web page, in the phone's browser. */
    public void openUrl(String url) {
        main.post(() -> {
            try {
                startActivity(new android.content.Intent(android.content.Intent.ACTION_VIEW, android.net.Uri.parse(url)));
            } catch (android.content.ActivityNotFoundException e) {
                // No browser: nothing to do.
            }
        });
    }

    /** Forget a site's web session (logging out). */
    public void clearWebCookies(String site) {
        main.post(() -> resetCookies(site.equals("douyin") ? DROP_DOUYIN : KEEP_DOUYIN, null));
    }

    // Douyin judges a login by the device it comes from: a browser it has
    // never seen asks for more checks. Its cookies stay across logins (only
    // the login itself is dropped to log in again), until logging out.
    private static final int KEEP_DOUYIN = 0, DROP_DOUYIN_LOGIN = 1, DROP_DOUYIN = 2;
    private static final String[] DOUYIN_URLS = { "https://www.douyin.com/", "https://live.douyin.com/" };
    private static final java.util.Set<String> DOUYIN_LOGIN = new java.util.HashSet<>(java.util.Arrays.asList(
            "sessionid", "sessionid_ss", "sid_tt", "sid_guard", "uid_tt", "uid_tt_ss", "sid_ucp_v1", "ssid_ucp_v1",
            "passport_auth_status", "passport_auth_status_ss", "odin_tt", "n_mh", "login_time", "passport_assist_user",
            "d_ticket", "toutiao_sso_user", "toutiao_sso_user_ss", "sso_uid_tt", "sso_uid_tt_ss", "LOGIN_STATUS",
            "_bd_ticket_crypt_cookie", "is_staff_user", "store-region", "store-region-src"));

    private static java.util.LinkedHashMap<String, String> cookiePairs(String all, java.util.LinkedHashMap<String, String> into) {
        if (all == null) return into;
        for (String part : all.split(";")) {
            String p = part.trim();
            int eq = p.indexOf('=');
            if (eq > 0) into.putIfAbsent(p.substring(0, eq), p);
        }
        return into;
    }

    private static void setDouyinCookie(CookieManager cm, String pair) {
        cm.setCookie("https://www.douyin.com/", pair + "; Domain=.douyin.com; Path=/; Max-Age=31536000; Secure");
    }

    /** Clears the web pages' cookies, keeping Douyin's as asked; then runs then. */
    private void resetCookies(int douyin, Runnable then) {
        CookieManager cm = CookieManager.getInstance();
        java.util.LinkedHashMap<String, String> keep = new java.util.LinkedHashMap<>();
        if (douyin != DROP_DOUYIN) {
            for (String u : DOUYIN_URLS) cookiePairs(cm.getCookie(u), keep);
            if (douyin == DROP_DOUYIN_LOGIN) keep.keySet().removeAll(DOUYIN_LOGIN);
        }
        cm.removeAllCookies(done -> {
            for (String p : keep.values()) setDouyinCookie(cm, p);
            cm.flush();
            if (then != null) then.run();
        });
    }

    // The login pages claim a Windows browser (sites show their QR login to
    // computers): the page sees a computer's traits too, not a phone's.
    private static final String DESKTOP_TRAITS = "(function(){try{"
            + "var d=function(o,k,v){try{Object.defineProperty(o,k,{get:function(){return v},configurable:true})}catch(e){}};"
            + "var N=Navigator.prototype;d(N,'platform','Win32');d(N,'maxTouchPoints',0);"
            + "var b=[{brand:'Google Chrome',version:'131'},{brand:'Chromium',version:'131'},{brand:'Not_A Brand',version:'24'}];"
            + "if('userAgentData' in navigator){var h={brands:b,mobile:false,platform:'Windows',platformVersion:'10.0.0',architecture:'x86',bitness:'64',model:'',uaFullVersion:'131.0.0.0',fullVersionList:b};"
            + "d(N,'userAgentData',{brands:b,mobile:false,platform:'Windows',getHighEntropyValues:function(){return Promise.resolve(h)},toJSON:function(){return {brands:b,mobile:false,platform:'Windows'}}});}"
            + "}catch(e){}})();";

    /**
     * Douyin's own page with this login, to solve the captcha it asks for
     * before searching; closing it reports the cookies as "verified".
     */
    public void openVerify(String site, String title, String url, String cookie, String userAgent) {
        main.post(() -> {
            if (login != null) return;
            CookieManager cm = CookieManager.getInstance();
            Dialog d = new Dialog(this, android.R.style.Theme_DeviceDefault_NoActionBar_Fullscreen);
            login = d;
            int bg = Color.rgb(0x11, 0x12, 0x15);
            LinearLayout root = new LinearLayout(this);
            root.setOrientation(LinearLayout.VERTICAL);
            root.setBackgroundColor(bg);
            root.setFitsSystemWindows(true);
            LinearLayout bar = new LinearLayout(this);
            bar.setGravity(Gravity.CENTER_VERTICAL);
            bar.setPadding(dp(4), 0, dp(16), 0);
            TextView back = label("‹", 30, false, Color.rgb(0xF6, 0xF6, 0xF7));
            back.setGravity(Gravity.CENTER);
            back.setPadding(0, 0, 0, dp(4));
            bar.addView(back, new LinearLayout.LayoutParams(dp(44), dp(44)));
            TextView head = label(title, 18, true, Color.rgb(0xF6, 0xF6, 0xF7));
            bar.addView(head, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
            TextView done = label("完成", 14, true, Color.rgb(0x24, 0x14, 0x08));
            done.setGravity(Gravity.CENTER);
            done.setPadding(dp(16), 0, dp(16), 0);
            GradientDrawable pill = new GradientDrawable();
            pill.setColor(Color.rgb(0xFF, 0x90, 0x53));
            pill.setCornerRadius(dp(17));
            done.setBackground(pill);
            bar.addView(done, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, dp(34)));
            root.addView(bar, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(56)));

            WebView web = new WebView(this);
            WebSettings s = web.getSettings();
            s.setJavaScriptEnabled(true);
            s.setDomStorageEnabled(true);
            s.setMediaPlaybackRequiresUserGesture(true);
            s.setUseWideViewPort(true);
            s.setLoadWithOverviewMode(true);
            s.setBuiltInZoomControls(true);
            s.setDisplayZoomControls(false);
            s.setUserAgentString(userAgent);
            cm.setAcceptCookie(true);
            cm.setAcceptThirdPartyCookies(web, true);
            web.setWebViewClient(new WebViewClient() {
                @Override
                public void onPageStarted(WebView view, String u, android.graphics.Bitmap icon) {
                    view.evaluateJavascript(DESKTOP_TRAITS, null);
                }
                @Override
                public void onPageFinished(WebView view, String u) {
                    view.evaluateJavascript(DESKTOP_TRAITS, null);
                }
            });
            root.addView(web, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

            final boolean[] finished = {false};
            Runnable finish = () -> {
                if (finished[0]) return;
                finished[0] = true;
                java.util.LinkedHashMap<String, String> all = new java.util.LinkedHashMap<>();
                for (String u : DOUYIN_URLS) cookiePairs(cm.getCookie(u), all);
                events.add("verified\t" + site + "\t" + String.join("; ", all.values()));
                cm.flush();
                web.stopLoading();
                web.destroy();
                d.dismiss();
                login = null;
                loginWeb = null;
            };
            done.setOnClickListener(v -> finish.run());
            back.setOnClickListener(v -> finish.run());
            d.setOnCancelListener(x -> finish.run());
            loginWeb = web;
            loginClose = finish;
            d.setContentView(root);
            Window w = d.getWindow();
            if (w != null) {
                w.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);
                w.setStatusBarColor(bg);
                w.setNavigationBarColor(bg);
                w.clearFlags(WindowManager.LayoutParams.FLAG_FULLSCREEN);
            }
            d.show();
            // The page carries this login: cookies the app has and the page
            // lacks (a login from before they were kept) are filled in.
            resetCookies(KEEP_DOUYIN, () -> {
                java.util.LinkedHashMap<String, String> have = new java.util.LinkedHashMap<>();
                for (String u : DOUYIN_URLS) cookiePairs(cm.getCookie(u), have);
                for (java.util.Map.Entry<String, String> e : cookiePairs(cookie, new java.util.LinkedHashMap<>()).entrySet()) {
                    if (!have.containsKey(e.getKey())) setDouyinCookie(cm, e.getValue());
                }
                cm.flush();
                if (!finished[0]) web.loadUrl(url);
            });
        });
    }
}
