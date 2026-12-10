/**
 * 系列分组：「第01卷、第02卷…」在书架里应当是一排卷，而不是十几张互不相干的卡片。
 *
 * 分组完全靠书名推导，不加数据库字段——理由是：
 * 1. 现有库里已经有这些书名，改 schema 要迁移，收益和代价不匹配；
 * 2. 推导错了好改：调这里就行，不需要再迁一次库。
 * 代价是「同一系列但书名写法不一致」会分到两组（比如 `海贼王 第1卷` 与 `ONE PIECE 01`），
 * 这可以接受——总比猜错把两本书并成一本强。
 */

/** 中文数字（够用到 99，漫画卷号不会更大）。 */
const CN_DIGITS: Record<string, number> = {
  零: 0, 〇: 0, 一: 1, 二: 2, 两: 2, 三: 3, 四: 4, 五: 5,
  六: 6, 七: 7, 八: 8, 九: 9,
};
const CN_UNITS: Record<string, number> = { 十: 10, 百: 100 };

/** `十二` → 12、`二十三` → 23、`7` → 7；不是纯数字/中文数字返回 null。 */
export function parseNumber(raw: string): number | null {
  const s = raw.trim();
  if (!s) return null;
  if (/^\d+$/.test(s)) return Number.parseInt(s, 10);
  if (!/^[零〇一二两三四五六七八九十百]+$/.test(s)) return null;
  let total = 0;
  let current = 0;
  for (const ch of s) {
    if (ch in CN_DIGITS) {
      current = CN_DIGITS[ch]!;
      continue;
    }
    const unit = CN_UNITS[ch]!;
    // 「十」开头时前面的 1 被省略：十二 = 12
    total += (current === 0 ? 1 : current) * unit;
    current = 0;
  }
  return total + current;
}

/**
 * 卷号标记。三种常见写法，按优先级匹配：
 * - 中文：`第01卷` / `第十二册` / `第3话`
 * - 英文：`Vol.3` / `vol 12` / `Volume 2`
 * - 纯数字结尾：`海贼王 03`（前面必须有空白或分隔符，避免把 `1984` 当成卷 1984）
 */
const VOLUME_PATTERNS: RegExp[] = [
  /[（(【\[]?\s*第\s*([0-9]+|[零〇一二两三四五六七八九十百]+)\s*[卷册话集部期]\s*[）)】\]]?\s*$/u,
  /[（(【\[]?\s*(?:vol(?:ume)?\.?|v)\s*([0-9]+)\s*[）)】\]]?\s*$/iu,
  /[\s_\-–—·]+([0-9]{1,3})\s*$/u,
];

/** 从书名里拆出卷号；拆不出就是 `null`（单本）。 */
export function volumeOf(title: string): number | null {
  const t = title.trim();
  for (const re of VOLUME_PATTERNS) {
    const m = t.match(re);
    if (m?.[1]) {
      const n = parseNumber(m[1]);
      if (n != null && n > 0) return n;
    }
  }
  return null;
}

/**
 * 系列键：把卷号尾巴砍掉，剩下的当系列名。
 *
 * `null` 表示「这本书不属于任何系列」——没有卷号的单本，或卷号就是标题全部
 * （`第01卷` 单独成书时，砍完什么都不剩，也就没法归组）。
 */
export function seriesKey(title: string): string | null {
  if (volumeOf(title) == null) return null;
  let base = title.trim();
  for (const re of VOLUME_PATTERNS) {
    const next = base.replace(re, "").trim();
    if (next !== base) {
      base = next;
      break;
    }
  }
  // 去掉尾部残留的分隔符与括号
  base = base.replace(/[\s_\-–—·:：,，/|]+$/u, "").trim();
  return base.length > 0 ? base : null;
}

export interface SeriesGroup {
  /** 系列名（单本时就是书名本身） */
  key: string;
  /** 是否是「多卷系列」；单本组也返回，方便界面统一渲染 */
  multi: boolean;
  books: Array<{ id: string; title: string; pages: number; volume: number | null; page: number }>;
  /** 全系列总页数 */
  pages: number;
  /** 系列里读得最远的那一卷（卷号）与其页码，用于「读到第 3 卷第 12 页」 */
  latest: { volume: number | null; title: string; page: number; at: number } | null;
}

/**
 * 分组。入参是书架 + 进度，返回按「最近在读」排好序的组。
 *
 * 组内按卷号升序；解析不出卷号的（同一系列里混了个没编号的）排在最后并按书名，
 * 这样不会出现「第2卷 排在第10卷 前面」这类错乱。
 */
export function groupSeries(
  books: Array<{ id: string; title: string; pages: number }>,
  progress: Array<{ book: string; page: number; updated_at: number }> = [],
): SeriesGroup[] {
  const progressOf = (id: string) => progress.find((p) => p.book === id);
  const buckets = new Map<string, SeriesGroup>();

  for (const b of books) {
    const volume = volumeOf(b.title);
    const key = seriesKey(b.title) ?? b.title;
    const p = progressOf(b.id);
    const group = buckets.get(key) ?? { key, multi: false, books: [], pages: 0, latest: null };
    group.books.push({ id: b.id, title: b.title, pages: b.pages, volume, page: p?.page ?? 0 });
    group.pages += b.pages;
    if (p && p.page > 0 && (!group.latest || p.updated_at > group.latest.at)) {
      group.latest = { volume, title: b.title, page: p.page, at: p.updated_at };
    }
    buckets.set(key, group);
  }

  for (const group of buckets.values()) {
    group.multi = group.books.length > 1;
    group.books.sort((a, b) => {
      if (a.volume != null && b.volume != null) return a.volume - b.volume;
      if (a.volume != null) return -1;
      if (b.volume != null) return 1;
      return a.title.localeCompare(b.title, "zh-Hans-CN", { numeric: true });
    });
  }

  // 组间：最近读过的系列在前；没读过的按系列名
  return [...buckets.values()].sort((a, b) => {
    const at = b.latest?.at ?? 0;
    const bt = a.latest?.at ?? 0;
    if (at !== bt) return at - bt;
    return a.key.localeCompare(b.key, "zh-Hans-CN", { numeric: true });
  });
}
