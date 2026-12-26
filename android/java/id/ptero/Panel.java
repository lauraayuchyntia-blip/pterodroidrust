package id.ptero;
import android.app.*;
import android.content.Intent;
import android.os.IBinder;
import android.system.Os;
import java.io.*;

public class Panel extends Service {
    static volatile String url;
    private Process process;
    public IBinder onBind(Intent i) { return null; }
    public int onStartCommand(Intent i, int flags, int id) {
        getSystemService(NotificationManager.class).createNotificationChannel(
            new NotificationChannel("p", "Panel", NotificationManager.IMPORTANCE_LOW));
        startForeground(1, new Notification.Builder(this, "p").setContentTitle("Panel berjalan")
            .setSmallIcon(android.R.drawable.ic_menu_manage).build());
        if (process == null) new Thread(this::run).start();
        return START_STICKY;
    }
    private void run() {
        try {
            String lib = getApplicationInfo().nativeLibraryDir;
            File talloc = new File(getFilesDir(), "libtalloc.so.2");
            talloc.delete();
            Os.symlink(lib + "/libtalloc.so", talloc.getPath());
            ProcessBuilder b = new ProcessBuilder(lib + "/libpanel.so").redirectErrorStream(true);
            b.environment().put("PTERO_ROOT", new File(getFilesDir(), "servers").getPath());
            b.environment().put("PROOT", lib + "/libproot.so");
            b.environment().put("PROOT_LOADER", lib + "/libloader.so");
            b.environment().put("LD_LIBRARY_PATH", getFilesDir() + ":" + lib);
            process = b.start();
            BufferedReader r = new BufferedReader(new InputStreamReader(process.getInputStream()));
            for (String line; (line = r.readLine()) != null; )
                if (line.startsWith("Buka: ")) url = line.substring(6);
        } catch (Exception e) { android.util.Log.e("ptero", "gagal", e); }
    }
    public void onDestroy() { if (process != null) process.destroy(); url = null; }
}
