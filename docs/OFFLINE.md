# 墨页离线阅读（0.1.4 起）

Android 0.1.4 使用独立包名 dev.lilyco.moji。旧版书架不会自动迁移，请保留旧应用与原文件，在新版重新导入。系统授权弹窗应显示「墨页 Moji」。

1. 从 [GitHub Release](https://github.com/lilyco-42/moji/releases/latest) 安装。Windows x64 选择 MSI，Linux x64 选择 AppImage 并允许执行，Apple Silicon 选择 DMG，Android ARM64 选择 APK。请先核对签名状态与 SHA256SUMS.txt。
2. 进入[网盘合集](https://moji.lilyco42.top/#/offline)，也可以直接打开 [Pepper & Carrot](https://pan.quark.cn/s/bca2b943137e) 或 [Miss Lonely](https://pan.quark.cn/s/610a7580be9d)。登录自己的夸克，点「保存到网盘」，再从网盘下载到本机。无需解压 CBZ。
3. 回到墨页，点封面阅读。下次打开会恢复页码。

## 电脑

保留 Moji- 文件名前缀并下载到系统下载目录，或在下载目录中新建 Moji 文件夹，将 CBZ / CBR 直接放入。启动、切回书架或点击「扫描并导入」都会检查新增文件。请保留原文件。其他目录可在「从目录批量导入」输入路径后手动扫描。

## Android

单本点「选择漫画文件」。批量导入时，在系统文件管理器中新建一个漫画子目录，例如 Download/Moji。将下载完成的漫画放入该目录，再回到墨页，点「授权漫画文件夹」→ 选择该目录 →「使用此文件夹」→「允许」。

应用只读取选中的文件或目录内的 CBZ / CBR，不会请求所有文件权限。每次返回应用时会把新增文件复制到应用私有存储，不扫描子目录。点「取消目录授权」可以停止同步，已复制的文件保留。若夸克的缓存目录无法选择，请先把漫画导出到上述公共子目录。单个文件上限 512 MiB，请确保还有至少 64 MiB 余量。

## 故障排除

- 没有新书时，确认漫画确实已下载到设备，并且扩展名为 .cbz 或 .cbr。仅转存、HTML 和未完成的下载不会导入。
- Linux 缺少 FUSE 时，可在终端运行 AppImage 并附加 --appimage-extract-and-run。系统需安装 GTK 3 和 WebKitGTK 4.1。
