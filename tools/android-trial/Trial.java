package app.meldow.mobiletrial;

import android.app.Activity;
import android.os.Bundle;
import android.webkit.WebSettings;
import android.webkit.WebView;

// Runs the unmodified mobile viewer on Android System WebView. No native bridge.
public final class Trial extends Activity {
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
        setContentView(view);
        // The emulator's loopback alias deliberately exercises an HTTP LAN origin.
        view.loadUrl("http://10.0.2.2:" + port + "/#" + new String(new char[43]).replace('\0', 'A'));
    }
}
