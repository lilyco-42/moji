/**
 * 后端握手：`/api/boot` 发本次进程的令牌，写操作带上 `X-Kuake-Token`。
 *
 * moji 的前端只有阅读器，所以这里比原来的网盘前端薄得多——没有命令 schema、没有
 * SSE 事件流、没有上传通道。保留的只有「令牌 + 401 自动重握手」这一套，因为
 * 后端每次启动都会换令牌，页面跨进程重启后必须能自愈。
 */

let token = "";

/** 启动握手：令牌只在回环 + 同源下拿得到（后端不设 CORS 头） */
export async function boot(): Promise<{
  token: string;
  name: string;
  version: string;
}> {
  const res = await fetch("/api/boot", { cache: "no-store" });
  if (!res.ok) throw new Error(`无法连接后端 (${res.status})`);
  const data = (await res.json()) as { token: string; name: string; version: string };
  token = data.token;
  return data;
}

export function getToken() {
  return token;
}

/** 写操作的通用重试：401 说明后端换了进程，重新握手再发一次。 */
export async function withTokenRetry(send: () => Promise<Response>): Promise<Response> {
  let res = await send();
  if (res.status === 401) {
    await boot();
    res = await send();
  }
  return res;
}
