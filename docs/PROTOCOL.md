# kuake:// 统一协议

三端（Windows / Linux / Android）共用的链接格式。解析实现只有一份：
`crates/kuake-protocol`，桌面走 Rust、Android 走同一份代码导出的 C ABI。

## 为什么要有统一协议

网页、二维码、分享文本、P2P 邀请，最后都要变成「打开某个资源的某个位置」这一个动作。
如果不统一，每个端各写一套解析，就会出现「网页能开、手机打不开」这类只在真机上暴露的 bug。
统一到一份 crate 后，新增一个端只需要接 C ABI，不需要重写解析。

## 链接表

| 链接 | 含义 |
| --- | --- |
| `kuake://book/<id>?c=<chapter>&p=<page>` | 打开书架的某本书，定位到第 c 章第 p 页 |
| `kuake://share/<share_id>?pwd=<4位>` | 打开一个夸克分享（提取码可选） |
| `kuake://swap/<room>?tp=<token>&role=host\|peer` | 加入一次 P2P 交换房间 |
| `https://pan.quark.cn/s/<share_id>?pwd=<4位>` | 用户直接粘贴的夸克分享链接，等价于上面第二行 |

规则：

- `book` / `share` 的 id 必须以字母数字开头，只含 `[A-Za-z0-9_-]`，长度 1..=64；
- `c` / `p` 缺省为 1，取值 1..=100000，0 或越界直接报错（不静默夹取）；
- `pwd` 必须是 4 位字母或数字；
- `tp`（token）长度 16..=128，只含 `[A-Za-z0-9_-]`；
- **白名单式解析**：出现任何未列出的目标类型或查询参数都拒绝，
  这样 `?redirect=` 之类的注入参数没有立足点。

## C ABI

```c
char *kuake_protocol_parse(const char *input); /* JSON，调用后必须 free */
void  kuake_protocol_free(char *ptr);
int   kuake_protocol_check(const char *input); /* 0 合法 / 1 协议错 / 2 入参非法 */
```

成功返回：

```json
{"ok":true,"kind":"book","target":{"book":"onepiece","chapter":3,"page":12,"kind":"book"}}
```

失败返回：

```json
{"ok":false,"error":"缺少必需参数：tp"}
```

跨语言只传 JSON 字符串，不传结构体：结构体内存布局随编译器和 ABI 变化，
而 JSON 在 Kotlin / C# / C 里都能解析，出错也只表现为「解析失败」而不是内存踩踏。

## 各端注册

| 平台 | 位置 | 文件 |
| --- | --- | --- |
| Windows | `HKCU\Software\Classes\kuake`（WiX 安装时写入） | `wix/main.wxs` → `KuakeProtocolComp` |
| Linux | `~/.local/share/applications/kuake-handler.desktop` + `xdg-mime` | `install/register-protocol.sh` |
| Android | `<intent-filter>` `android:scheme="kuake"` | `android/app/AndroidManifest.xml` |

## 构建

```bash
cd crates/kuake-protocol
cargo test --offline --features ffi          # 11 个测试
cargo build --release --offline --features ffi
# 产物：libkuake_protocol.so / .dll / libkuake_protocol.a（Android 静态链接）
```

头文件：`crates/kuake-protocol/include/kuake_protocol.h`
