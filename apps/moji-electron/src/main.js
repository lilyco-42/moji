'use strict';
// moji 阅读器桌面壳。
//
// 分工刻意划清：**Rust 侧仍是唯一后端**（axum 本机 HTTP），Electron 只做三件 WebView2
// 也能做但 Linux 上做得不好的事：稳定的 Chromium 内核、可控的深链、统一的窗口生命周期。
// 也就是说，这里不写业务逻辑，业务逻辑在 Rust 里，三端共用。

const { app, BrowserWindow, ipcMain, shell } = require('electron');
const { spawn } = require('node:child_process');
const path = require('node:path');
const fs = require('node:fs');

// 端口不能写死 8787：开发机 / 另一个实例常常已经占着它，起不来时前端会连到别人的服务上
// （症状是 `/api/reader/shelf` 回来一段 HTML，冒烟只剩 `reader.ok=false`）。这里先挑空位。
let PORT = Number(process.env.MOJI_PORT || 8787);
const BASE = () => `http://127.0.0.1:${PORT}`;
// 仓库里两种触发方式都认：命令行 `--smoke`（开发时 `npm run smoke`）与
// 环境变量 `MOJI_SMOKE=1`（打包后的二进制会把未知开关当参数错，用它更稳）。
const SMOKE = process.argv.includes('--smoke') || process.env.MOJI_SMOKE === '1';
const IS_WIN = process.platform === 'win32';

/** 待派发的深链（启动参数里带 kuake:// 时）。 */
let pendingLink = readLinkFromArgv(process.argv);
/** @type {BrowserWindow | null} */
let win = null;
/** @type {import('node:child_process').ChildProcess | null} */
let backend = null;

/** 从 from 开始找一个能 bind 的本机端口（8787 被占就走 8788、8789…）。 */
async function findFreePort(from) {
  const net = require('node:net');
  for (let p = from; p < from + 50; p += 1) {
    const free = await new Promise((resolve) => {
      const srv = net.createServer();
      srv.once('error', () => resolve(false));
      srv.once('listening', () => srv.close(() => resolve(true)));
      srv.listen(p, '127.0.0.1');
    });
    if (free) return p;
  }
  return from;
}

function readLinkFromArgv(argv) {
  return argv.find((a) => typeof a === 'string' && a.startsWith('kuake://')) || null;
}

/** 找后端可执行文件：环境变量 > 随包 resources > PATH。 */
function resolveBackend() {
  const res = process.resourcesPath || '';
  // 两种文件名都试：CI 在 Windows 上把 kuake-studio.exe 按跨平台固定名 kuake-studio 放进来，
  // 而开发机的 target/release 里一定带 .exe —— 谁的命名习惯都不该让壳找不到后端。
  const candidates = [
    process.env.MOJI_BACKEND,
    path.join(res, 'kuake-studio'),
    path.join(res, 'kuake-studio.exe'),
    path.join(__dirname, '..', '..', '..', 'target', 'release', 'kuake-studio'),
    path.join(__dirname, '..', '..', '..', 'target', 'release', 'kuake-studio.exe'),
  ].filter(Boolean);
  return candidates.find((p) => {
    try {
      fs.accessSync(p, fs.constants.X_OK);
      return true;
    } catch {
      return false;
    }
  }) || null;
}

/** 后端是否已在跑（用户可能先开了命令行版）。 */
async function backendAlive() {
  try {
    const res = await fetch(`${BASE()}/api/boot`, { signal: AbortSignal.timeout(800) });
    return res.ok;
  } catch {
    return false;
  }
}

/// 收掉自己 spawn 的后端。`app.exit()` 不给清理机会，所以退出前必须显式调。
function stopBackend() {
  if (!backend) return;
  try {
    backend.kill('SIGTERM');
  } catch {
    /* 已经退了就算了 */
  }
  backend = null;
}

async function ensureBackend() {
  if (await backendAlive()) return { reused: true };
  if (process.env.MOJI_BACKEND_URL) return { reused: true, external: true };

  const bin = resolveBackend();
  if (!bin) {
    throw new Error('找不到 kuake-studio 后端：设置 MOJI_BACKEND 指向可执行文件，或先手动启动它');
  }
  // 前端 dist 与可执行文件同在 resources/ 下（electron-builder 的 extraResources），
  // 但后端也可能被换成 dev 的 target/release 版本——所以显式把 dist 指给它，别让它猜。
  const distDir = path.join(process.resourcesPath || path.dirname(bin), 'dist');
  const env = { ...process.env, KUAKE_STUDIO_NO_OPEN: '1' };
  if (fs.existsSync(path.join(distDir, 'index.html'))) env.KUAKE_STUDIO_DIST = distDir;
  backend = spawn(bin, ['--port', String(PORT), '--no-open'], {
    stdio: ['ignore', 'pipe', 'pipe'],
    env,
  });
  backend.stdout.on('data', (b) => process.stdout.write(`[backend] ${b}`));
  backend.stderr.on('data', (b) => process.stderr.write(`[backend] ${b}`));
  backend.on('exit', (code) => {
    backend = null;
    if (!app.isQuiting && code !== 0) console.error(`[backend] 退出码 ${code}`);
  });

  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    if (await backendAlive()) return { reused: false };
    await new Promise((r) => setTimeout(r, 250));
  }
  throw new Error('后端 20 秒内没有起来');
}

function sendLink(url) {
  if (!url) return;
  if (win && !win.isDestroyed()) {
    win.webContents.send('moji:deep-link', url);
  } else {
    pendingLink = url;
  }
}

function createWindow() {
  win = new BrowserWindow({
    width: 1280,
    height: 900,
    minWidth: 960,
    minHeight: 640,
    backgroundColor: '#0b0b0f',
    title: 'moji',
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      webSecurity: true,
    },
  });

  // 只许导航到本机后端；外部 https 交给系统浏览器，其它一律拒绝。
  win.webContents.setWindowOpenHandler(({ url }) => {
    if (url.startsWith('https://')) shell.openExternal(url);
    return { action: 'deny' };
  });
  win.webContents.on('will-navigate', (event, url) => {
    if (!url.startsWith(BASE())) {
      event.preventDefault();
      if (url.startsWith('https://')) shell.openExternal(url);
    }
  });

  win.webContents.on('did-finish-load', () => {
    sendLink(pendingLink);
    pendingLink = null;
    if (SMOKE) {
      win.webContents
        .executeJavaScript(
          `(async () => {
             const info = { hasBridge: !!window.moji, title: document.title, links: window.__links || [] };
             try {
               // 页面同源调后端：验证的不只是「窗口起来了」，而是「壳 → 真后端 → SQLite」这条链。
               const boot = await fetch('/api/boot').then((r) => r.json());
               const shelf = await fetch('/api/reader/shelf').then((r) => r.json());
               info.reader = {
                 ok: Array.isArray(shelf.books) && Array.isArray(shelf.progress),
                 token: typeof boot.token === 'string' && boot.token.length > 0,
                 books: shelf.books.length,
                 progress: shelf.progress.length,
               };
             } catch (err) {
               info.reader = { ok: false, error: String(err) };
             }
             return info;
           })()`,
        )
        .then((info) => {
          console.log('[smoke] ' + JSON.stringify(info));
          // app.exit() 跳过正常退出流程，不会帮我们收子进程——不收就会留下一个占端口的孤儿后端。
          stopBackend();
          // 桥在 + 后端路由真的通，才算通过；只要求桥在，会把「后端没起来」误判成成功。
          const ok = !!(info.hasBridge && info.reader && info.reader.ok);
          app.isQuiting = true;
          // 必须用 app.exit(code)：先 quit() 再设 process.exitCode 会被 Electron 的退出流程吞掉，
          // 失败时进程仍然返回 0 —— 那样的冒烟在 CI 里永远绿。
          app.exit(ok ? 0 : 1);
        })
        .catch((err) => {
          console.error('[smoke] 失败：' + err.message);
          stopBackend();
          app.isQuiting = true;
          app.exit(1);
        });
    }
  });

  win.on('closed', () => {
    win = null;
  });

  win.loadURL(process.env.MOJI_BACKEND_URL || BASE());
}

// 单实例：第二次启动只是把深链递给已开的窗口，而不是再起一个后端。
if (!app.requestSingleInstanceLock()) {
  app.quit();
} else {
  app.on('second-instance', (_event, argv) => {
    const url = readLinkFromArgv(argv);
    if (win) {
      if (win.isMinimized()) win.restore();
      win.focus();
    }
    sendLink(url);
  });

  app.setAsDefaultProtocolClient('kuake');

  app.whenReady().then(async () => {
    ipcMain.handle('moji:version', () => app.getVersion());
    if (!process.env.MOJI_PORT) PORT = await findFreePort(PORT);
    try {
      await ensureBackend();
    } catch (err) {
      console.error('[moji] ' + err.message);
      // 没有后端也开窗，至少让用户看到错误页而不是「什么都没发生」。
    }
    createWindow();
  });

  app.on('window-all-closed', () => {
    app.isQuiting = true;
    if (backend) backend.kill();
    if (!IS_WIN) app.quit();
  });

  app.on('before-quit', () => {
    app.isQuiting = true;
    if (backend) backend.kill();
  });
}
