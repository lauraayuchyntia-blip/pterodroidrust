package id.ptero;
import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.*;
import android.webkit.*;

public class Main extends Activity {
    private ValueCallback<Uri[]> picker;
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        startForegroundService(new Intent(this, Panel.class));
        final WebView web = new WebView(this);
        web.getSettings().setJavaScriptEnabled(true);
        web.setWebViewClient(new WebViewClient());
        web.setWebChromeClient(new WebChromeClient() {
            public boolean onShowFileChooser(WebView v, ValueCallback<Uri[]> cb, FileChooserParams p) {
                picker = cb;
                startActivityForResult(p.createIntent().setType("*/*"), 1);
                return true;
            }
        });
        web.setDownloadListener((url, agent, disposition, mime, length) -> {
            String path = Uri.parse(url).getQueryParameter("path");
            String name = path.substring(path.lastIndexOf('/') + 1);
            new Thread(() -> save(url, name)).start();
        });
        setContentView(web);
        final Handler h = new Handler(Looper.getMainLooper());
        h.post(new Runnable() { public void run() {
            if (Panel.url != null) web.loadUrl(Panel.url); else h.postDelayed(this, 300);
        }});
    }
    private void save(String url, String name) {
        String msg;
        try (java.io.InputStream in = new java.net.URL(url).openStream()) {
            java.io.OutputStream out;
            if (Build.VERSION.SDK_INT >= 29) {
                android.content.ContentValues v = new android.content.ContentValues();
                v.put(android.provider.MediaStore.Downloads.DISPLAY_NAME, name);
                out = getContentResolver().openOutputStream(getContentResolver().insert(android.provider.MediaStore.Downloads.EXTERNAL_CONTENT_URI, v));
                msg = "Tersimpan di Download: " + name;
            } else {
                java.io.File f = new java.io.File(getExternalFilesDir(null), name);
                out = new java.io.FileOutputStream(f);
                msg = "Tersimpan: " + f;
            }
            try (java.io.OutputStream o = out) {
                byte[] buf = new byte[65536];
                for (int n; (n = in.read(buf)) > 0; ) o.write(buf, 0, n);
            }
        } catch (Exception e) { msg = "Gagal unduh: " + e; }
        final String text = msg;
        runOnUiThread(() -> android.widget.Toast.makeText(this, text, android.widget.Toast.LENGTH_LONG).show());
    }
    protected void onActivityResult(int req, int res, Intent data) {
        if (picker != null) picker.onReceiveValue(WebChromeClient.FileChooserParams.parseResult(res, data));
        picker = null;
    }
}
