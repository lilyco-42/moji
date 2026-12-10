// 由 locales/messages.toml 生成 src/lib/i18n-dict.ts。
// TOML 是唯一数据源：改文案只改 TOML，再跑 `bun run i18n:gen`。
// 生成物提交进仓库，所以运行时与 vite 打包都不需要 TOML 插件。
import messages from "../locales/messages.toml";

type Row = { key: string; zh: string; en: string };
const rows = (messages as { message?: Row[] }).message ?? [];

if (rows.length === 0) {
  throw new Error("locales/messages.toml 里没有 [[message]] 条目");
}

const seen = new Set<string>();
for (const r of rows) {
  if (seen.has(r.key)) throw new Error(`重复的 key: ${r.key}`);
  seen.add(r.key);
  for (const field of ["key", "zh", "en"] as const) {
    if (typeof r[field] !== "string" || r[field].length === 0) {
      throw new Error(`${r.key} 缺字段 ${field}`);
    }
  }
}

const quote = (s: string) => JSON.stringify(s);

const body = rows
  .map((r) => `  [${quote(r.key)}, ${quote(r.zh)}, ${quote(r.en)}],`)
  .join("\n");

const out = `/**
 * 本文件由 \`locales/messages.toml\` 生成，**不要手改**。
 * 改文案：编辑 frontend/locales/messages.toml → \`bun run i18n:gen\`。
 * 每行 [key, 中文, English]；zh / en 字典由此派生，键集天然一致。
 * 约束：中英文的 {占位符} 必须一致；英文值不得含中文（见 i18n-dict.test.ts）。
 */
export const ROWS: ReadonlyArray<readonly [string, string, string]> = [
${body}
];

export const zh: Record<string, string> = Object.fromEntries(ROWS.map(([k, z]) => [k, z]));
export const en: Record<string, string> = Object.fromEntries(ROWS.map(([k, , e]) => [k, e]));
`;

const target = "src/lib/i18n-dict.ts";
const prev = await Bun.file(target).text().catch(() => "");
await Bun.write(target, out);
console.log(
  prev === out
    ? `${target} 已是最新（${rows.length} 行）`
    : `${target} 已更新（${rows.length} 行）`,
);
