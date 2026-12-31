package app.meldow.mobiletrial;

import android.app.Activity;
import android.os.Bundle;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import java.io.IOException;
import java.net.HttpURLConnection;
import java.net.Proxy;
import java.net.URL;

// Runs the unmodified mobile viewer on Android System WebView. No native bridge.
public final class Trial extends Activity {
    private static boolean reachable(String origin) {
        try {
            HttpURLConnection request = (HttpURLConnection) new URL(origin + "/health").openConnection(Proxy.NO_PROXY);
            request.setConnectTimeout(1500);
            request.setReadTimeout(1500);
            request.setInstanceFollowRedirects(false);
            try {
                return request.getResponseCode() == 204;
            } finally {
                request.disconnect();
            }
        } catch (IOException error) {
            return false;
        }
    }

    // Android can letterbox the whole activity around a cutout. ADB coordinates
    // include that inset; CSS coordinates begin at the WebView itself.
    private static void reportOrigin(WebView view) {
        int[] xy = new int[2];
        view.getLocationOnScreen(xy);
        view.evaluateJavascript("window.trialOrigin=[" + xy[0] + "," + xy[1] + "]", null);
    }

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        int port = getIntent().getIntExtra("port", -1);
        if (port < 1024 || port > 65535) throw new IllegalArgumentException("port");
        WebView view = new WebView(this);
        WebSettings settings = view.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setUseWideViewPort(true);
        settings.setMediaPlaybackRequiresUserGesture(false);
        view.setWebViewClient(new WebViewClient() {
            @Override public void onPageFinished(WebView browser, String url) {
                reportOrigin(browser);
            }
        });
        view.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> reportOrigin(view));
        setContentView(view);
        // On a fresh boot the emulator may lack a route to the host alias.
        // ADB reverse forwards just the fixture port if that route is down.
        new Thread(() -> {
            String lan = "http://10.0.2.2:" + port;
            String tunnel = "http://127.0.0.1:" + port;
            for (int attempt = 0; attempt < 4; attempt++) {
                String origin = reachable(lan) ? lan : reachable(tunnel) ? tunnel : null;
                if (origin != null) {
                    String url = origin + "/#" + new String(new char[43]).replace('\0', 'A');
                    runOnUiThread(() -> view.loadUrl(url));
                    return;
                }
                android.os.SystemClock.sleep(1000);
            }
        }).start();
    }
}
