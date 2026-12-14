package dev.lilyco.kuakestudio;

import android.app.Activity;
import android.database.Cursor;
import android.provider.DocumentsContract;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Environment;
import android.system.Os;
import android.webkit.CookieManager;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebResourceRequest;
import android.webkit.WebViewClient;
import android.widget.Toast;

import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.util.zip.ZipEntry;
import java.util.zip.ZipInputStream;

/**
 * 小白入口：点桌面图标 -> 进程内起同一套 moji 本机服务 -> WebView 打开它。
 * 用户不需要知道 IP / 端口。
 *
 * 与桌面端共享 moji_server::serve() 与同一份前端 dist，唯一区别是这里不唤起外部
 * 浏览器，而是内嵌 WebView。
 */
public class MainActivity extends Activity {
    private static String BASE;
    private static final int REQ_FILE = 1001;
    // 站内搜索/详情留在 App 的 WebView 里（需要登录态与 Cookie 落盘），
    // 其余新窗口/外部链接仍交给系统浏览器，别把应用界面顶掉。
    private static final String SITE_HOST = "moji.lilyco42.top";

    /** android/src/lib.rs 导出的 Java_dev_lilyco_kuakestudio_MainActivity_nativeStart */
    private static native int nativeStart();

    private WebView web;
    private ValueCallback<Uri[]> filePathCallback;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        try {
            prepare();
        } catch (Throwable t) {
            Toast.makeText(this, "初始化失败: " + t.getMessage(), Toast.LENGTH_LONG).show();
            return;
        }

        web = new WebView(this);
        WebSettings s = web.getSettings();
        s.setJavaScriptEnabled(true);
        s.setDomStorageEnabled(true);
        s.setAllowFileAccess(false);
        s.setMediaPlaybackRequiresUserGesture(false);
        CookieManager.getInstance().setAcceptCookie(true);
        CookieManager.getInstance().setAcceptThirdPartyCookies(web, true);
        // 本机 127.0.0.1 的页面与 /api/* 留在 WebView 内；
        // moji.lilyco42.top（在线搜索/登录/作品页）也留在 WebView 内，
        // 否则在线搜索会跳系统浏览器并要求重新登录。
        // 其余外链（微信二维码、作者主页、商城）甩给系统浏览器/对应 App。
        web.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView v, WebResourceRequest req) {
                Uri uri = req.getUrl();
                if (uri.toString().startsWith(BASE + "/moji-native/")) {
                    if (req.isForMainFrame() && req.hasGesture()) pick(uri.getLastPathSegment());
                    return true;
                }
                if (uri.toString().startsWith(BASE + "/")) {
                    return false;
                }
                if (req.isForMainFrame()
                        && "https".equals(uri.getScheme())
                        && SITE_HOST.equalsIgnoreCase(uri.getHost())) {
                    return false;
                }
                if (!"https".equals(uri.getScheme()) || !req.isForMainFrame()) return true;
                try {
                    startActivity(new Intent(Intent.ACTION_VIEW, uri));
                } catch (Exception ignored) {
                    // 没有能处理这个 scheme 的 App：留在原地，别崩
                }
                return true;
            }
        });
        // 前端的上传用 <input type=file>，没有 WebChromeClient 点了没反应
        web.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onShowFileChooser(WebView v, ValueCallback<Uri[]> cb,
                                             WebChromeClient.FileChooserParams params) {
                if (filePathCallback != null) {
                    filePathCallback.onReceiveValue(null);
                }
                filePathCallback = cb;
                try {
                    startActivityForResult(
                            Intent.createChooser(params.createIntent(), "选择文件"), REQ_FILE);
                } catch (Exception e) {
                    filePathCallback = null;
                    Toast.makeText(MainActivity.this, "无法打开文件选择器", Toast.LENGTH_SHORT).show();
                    return false;
                }
                return true;
            }
        });
        android.widget.FrameLayout root = new android.widget.FrameLayout(this);
        root.setBackgroundColor(0xff0b0e13);
        root.setOnApplyWindowInsetsListener(new android.view.View.OnApplyWindowInsetsListener() {
            @Override public android.view.WindowInsets onApplyWindowInsets(
                    android.view.View v, android.view.WindowInsets insets) {
                v.setPadding(insets.getSystemWindowInsetLeft(), insets.getSystemWindowInsetTop(),
                        insets.getSystemWindowInsetRight(), insets.getSystemWindowInsetBottom());
                return insets.consumeSystemWindowInsets();
            }
        });
        root.addView(web);
        setContentView(root);
        waitAndLoad();
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == PICK_FOLDER || requestCode == PICK_BOOK) {
            if (resultCode != RESULT_OK || data == null || data.getData() == null) return;
            Uri uri = data.getData();
            if (!"content".equals(uri.getScheme())) return;
            if (requestCode == PICK_FOLDER) {
                try {
                    getContentResolver().takePersistableUriPermission(uri, READ);
                    if (!uri.toString().equals(getPreferences(0).getString(TREE,null))) forgetFolder();
                    getPreferences(0).edit().putString(TREE,uri.toString()).apply();
                } catch (SecurityException e) { notifyInbox(false); }
            } else copyBooks(uri,false,true);
            return;
        }
        if (requestCode != REQ_FILE || filePathCallback == null) return;
        Uri[] results = WebChromeClient.FileChooserParams.parseResult(resultCode, data);
        filePathCallback.onReceiveValue(results);
        filePathCallback = null;
    }

    @Override
    public void onBackPressed() {
        if (web != null && web.canGoBack()) {
            web.goBack();
        } else {
            super.onBackPressed();
        }
    }

    /**
     * Rust 侧 moji_server::moji_home() 读 HOME/MOJI_HOME，std::env::temp_dir() 读
     * TMPDIR，default_dist() 读 MOJI_DIST。都必须先于 loadLibrary 设好，
     * 否则 JNI 里 OnceLock 已经把服务线程拉起来了。
     */
    private void prepare() throws Exception {
        File files = getFilesDir();
        File cache = getCacheDir();
        File dist = new File(files, "dist");
        unpackDist(dist);

        // 下载落到外部私有目录，用户能在「文件」里看到，而不是藏在 cache
        File downloads = getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS);
        File temp = downloads != null ? downloads : cache;
        if (!temp.isDirectory()) temp.mkdirs();

        Os.setenv("HOME", files.getAbsolutePath(), true);
        Os.setenv("TMPDIR", temp.getAbsolutePath(), true);
        Os.setenv("MOJI_DIST", dist.getAbsolutePath(), true);
        Os.setenv("MOJI_INBOX", new File(files, "inbox").getAbsolutePath(), true);
        Os.setenv("MOJI_HOME", new File(files, ".config/moji").getAbsolutePath(), true);

        System.loadLibrary("moji_android");
        int port = nativeStart();
        if (port <= 0) throw new IllegalStateException("无法启动阅读服务");
        BASE = "http://127.0.0.1:" + port;
    }

    /** assets/dist.zip 每次冷启动重解（约 550K），免去升级后的缓存一致性问题。 */
    private void unpackDist(File dist) throws Exception {
        deleteRecursive(dist);
        if (!dist.mkdirs() && !dist.isDirectory()) {
            throw new IllegalStateException("无法创建 dist 目录");
        }
        byte[] buf = new byte[16384];
        try (InputStream in = getAssets().open("dist.zip");
             ZipInputStream zis = new ZipInputStream(in)) {
            ZipEntry e;
            while ((e = zis.getNextEntry()) != null) {
                String name = e.getName();
                if (name.startsWith("/") || name.contains("..")) {
                    zis.closeEntry();
                    continue;
                }
                File out = new File(dist, name);
                if (e.isDirectory()) {
                    out.mkdirs();
                } else {
                    File parent = out.getParentFile();
                    if (parent != null && !parent.isDirectory() && !parent.mkdirs()) {
                        throw new IllegalStateException("无法创建目录 " + parent);
                    }
                    try (OutputStream os = new FileOutputStream(out)) {
                        int n;
                        while ((n = zis.read(buf)) > 0) os.write(buf, 0, n);
                    }
                }
                zis.closeEntry();
            }
        }
        if (!new File(dist, "index.html").isFile()) {
            throw new IllegalStateException("assets/dist.zip 缺少 index.html");
        }
    }

    private static void deleteRecursive(File f) {
        if (!f.exists()) return;
        File[] kids = f.listFiles();
        if (kids != null) for (File k : kids) deleteRecursive(k);
        f.delete();
    }

    private void waitAndLoad() {
        // 用匿名内部类而非 lambda：纯 javac -bootclasspath android.jar 无 LambdaMetafactory，
        // 避免 invokedynamic 编译失败，也省掉 d8 的 lambda desugar。
        new Thread(new Runnable() {
            @Override public void run() {
                boolean up = false;
                for (int i = 0; i < 80; i++) {
                    if (ping()) { up = true; break; }
                    try { Thread.sleep(250); } catch (InterruptedException ignored) { break; }
                }
                final boolean ok = up;
                web.post(new Runnable() {
                    @Override public void run() {
                        if (ok) {
                            web.loadUrl(BASE + "/");
                        } else {
                            Toast.makeText(MainActivity.this,
                                    "本地服务启动失败，请重启应用", Toast.LENGTH_LONG).show();
                        }
                    }
                });
            }
        }, "kuake-studio-wait").start();
    }

    private static boolean ping() {
        HttpURLConnection c = null;
        try {
            c = (HttpURLConnection) new URL(BASE + "/api/boot").openConnection();
            c.setConnectTimeout(400);
            c.setReadTimeout(400);
            c.setRequestMethod("GET");
            return c.getResponseCode() == 200;
        } catch (Exception e) {
            return false;
        } finally {
            if (c != null) c.disconnect();
        }
    }
    private static final int PICK_BOOK = 1011, PICK_FOLDER = 1012;
    private static final int READ = Intent.FLAG_GRANT_READ_URI_PERMISSION;
    private static final String TREE = "comics-tree";
    private final java.util.concurrent.ExecutorService copier =
            java.util.concurrent.Executors.newSingleThreadExecutor();

    private void pick(String action) {
        if ("stop".equals(action)) {
            forgetFolder();
            Toast.makeText(this, "已取消目录授权 / Folder disconnected", Toast.LENGTH_SHORT).show();
            return;
        }
        if ("scan".equals(action)) { syncFolder(true); return; }
        boolean tree = "folder".equals(action);
        Intent i = new Intent(tree ? Intent.ACTION_OPEN_DOCUMENT_TREE : Intent.ACTION_OPEN_DOCUMENT);
        i.addFlags(READ);
        if (tree) i.addFlags(Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
        else i.addCategory(Intent.CATEGORY_OPENABLE).setType("*/*");
        try { startActivityForResult(i, tree ? PICK_FOLDER : PICK_BOOK); }
        catch (Exception e) { notifyInbox(false); }
    }

    private void forgetFolder() {
        String old = getPreferences(0).getString(TREE, null);
        getPreferences(0).edit().remove(TREE).apply();
        if (old != null) try {
            getContentResolver().releasePersistableUriPermission(Uri.parse(old), READ);
        } catch (SecurityException ignored) {}
    }

    private void notifyInbox(final boolean ok) {
        web.post(new Runnable() {
            public void run() {
                if (isDestroyed() || web.getUrl() == null || !web.getUrl().startsWith(BASE + "/")) return;
                web.evaluateJavascript("window.dispatchEvent(new CustomEvent('moji-inbox',{detail:'"
                        + (ok ? "ready" : "error") + "'}))", null);
            }
        });
    }

    private void syncFolder(boolean manual) {
        String tree = getPreferences(0).getString(TREE, null);
        if (tree != null) copyBooks(Uri.parse(tree), true, manual);
        else if (manual) notifyInbox(true);
    }

    @Override protected void onResume() {
        super.onResume();
        if (web != null) syncFolder(false);
    }

    @Override protected void onPause() {
        super.onPause();
        CookieManager.getInstance().flush();
    }

    @Override protected void onDestroy() {
        copier.shutdownNow();
        super.onDestroy();
    }

    private void copyBooks(final Uri uri, final boolean tree, final boolean manual) {
        copier.execute(new Runnable() {
            @Override public void run() {
                boolean changed = false, failed = false;
                try {
                    Uri query = tree ? DocumentsContract.buildChildDocumentsUriUsingTree(uri,
                            DocumentsContract.getTreeDocumentId(uri)) : uri;
                    String[] columns = tree ? new String[]{"_display_name","_size","document_id"}
                            : new String[]{"_display_name","_size"};
                    try (Cursor c = getContentResolver().query(query, columns, null, null, null)) {
                        if (c == null) throw new java.io.IOException();
                        while (c.moveToNext() && !Thread.currentThread().isInterrupted()) {
                            String name = c.getString(0);
                            if (name == null || !name.matches("(?i)[^/\\\\]{1,170}\\.cb[rz]")) {
                                if (!tree) failed = true;
                                continue;
                            }
                            if (tree && !uri.toString().equals(getPreferences(0).getString(TREE, null))) break;
                            Uri file = tree ? DocumentsContract.buildDocumentUriUsingTree(uri, c.getString(2)) : uri;
                            try { changed |= saveComic(file, name, c.isNull(1) ? -1 : c.getLong(1)); }
                            catch (Exception e) { failed = true; }
                        }
                    }
                } catch (Exception e) { failed = true; }
                if (changed || manual) notifyInbox(true);
                if (failed) notifyInbox(false);
            }
        });
    }

    private boolean saveComic(Uri uri, String name, long size) throws Exception {
        File root = new File(getFilesDir(), "inbox");
        if (!root.isDirectory() && !root.mkdirs()) throw new java.io.IOException();
        String source = DocumentsContract.isDocumentUri(this, uri)
                ? uri.getAuthority() + ":" + DocumentsContract.getDocumentId(uri) : uri.toString();
        String prefix = java.util.UUID.nameUUIDFromBytes(source.getBytes("UTF-8"))
                .toString().replace("-", "").substring(0, 12);
        File dest = new File(root, "saf-" + prefix + "-" + name);
        if (dest.isFile() && (size < 0 || dest.length() == size)) return false;
        long limit = Math.min(512L << 20, root.getUsableSpace() - (64L << 20));
        if (size > limit) throw new java.io.IOException();
        File tmp = File.createTempFile("comic", ".part", root);
        try {
            long total = 0;
            try (InputStream in = getContentResolver().openInputStream(uri);
                 OutputStream out = new FileOutputStream(tmp)) {
                byte[] buf = new byte[65536];
                int n;
                while ((n = in.read(buf)) != -1) {
                    total += n;
                    if (total > limit || Thread.currentThread().isInterrupted()) throw new java.io.IOException();
                    out.write(buf, 0, n);
                }
            }
            if (total == 0 || (size >= 0 && total != size) || !tmp.renameTo(dest)) throw new java.io.IOException();
            return true;
        } finally { tmp.delete(); }
    }
}
