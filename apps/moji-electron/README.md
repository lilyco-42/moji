# moji-electron

moji 阅读器的 Windows / Linux 桌面壳。**不含业务逻辑**：业务在 Rust（`kuake-studio` 的 axum 后端），
这里只负责「找到后端 → 开窗 → 派发 kuake:// 深链 → 干净退出」。

为什么是 Electron、成本多大、哪里不用它：见 `../../docs/ELECTRON.md`。

## 跑起来

```bash
npm install
env -u ELECTRON_RUN_AS_NODE npm start        # 会自己 spawn ../../target/release/kuake-studio
```

后端不在默认位置时：

```bash
MOJI_BACKEND=/abs/path/kuake-studio MOJI_PORT=8787 npm start
# 或者完全不 spawn，直接连一个已经在跑的后端
MOJI_BACKEND_URL=http://127.0.0.1:8787 npm start
```

## 冒烟（无显示器环境）

```bash
(cd .smoke && python3 -m http.server 18790 &)
env -u ELECTRON_RUN_AS_NODE MOJI_BACKEND_URL=http://127.0.0.1:18790 \
  xvfb-run -a ./node_modules/electron/dist/electron . --smoke --no-sandbox
# [smoke] {"hasBridge":true,"title":"moji stub","links":[]}
```

`--smoke` 加载首帧后打印页面里 `window.moji` 是否存在、标题、收到的深链，然后退出；
退出码 0 = 桥接正常。

## 环境变量

| 变量 | 作用 |
| --- | --- |
| `MOJI_PORT` | 后端端口，默认 8787 |
| `MOJI_BACKEND` | 后端可执行文件路径（优先于随包资源） |
| `MOJI_BACKEND_URL` | 已有后端时直接连接，跳过 spawn |
