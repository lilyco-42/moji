/* kuake-protocol C ABI —— Windows / Linux / Android 共用。
 * 生成命令：cargo build --release --features ffi
 * 产物：target/release/libkuake_protocol.{so,dll,a}
 */
#ifndef KUAKE_PROTOCOL_H
#define KUAKE_PROTOCOL_H

#ifdef __cplusplus
extern "C" {
#endif

/* 解析 kuake:// / 夸克分享链接。
 * 成功 -> JSON 字符串，形如 {"ok":true,"kind":"book","target":{...}}
 * 失败 -> JSON 字符串，形如 {"ok":false,"error":"..."}
 * 入参为空指针或非 UTF-8 -> NULL
 * 返回值必须交给 kuake_protocol_free 释放。 */
char *kuake_protocol_parse(const char *input);

/* 释放 kuake_protocol_parse 的返回值；传 NULL 安全。 */
void kuake_protocol_free(char *ptr);

/* 快速校验：0 = 合法，1 = 协议错误，2 = 入参非法。不分配内存。 */
int kuake_protocol_check(const char *input);

#ifdef __cplusplus
}
#endif
#endif /* KUAKE_PROTOCOL_H */
