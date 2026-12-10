/**
 * 书架排序与过滤。
 *
 * 抽出来是为了能单测：`localeCompare(zh-Hans-CN, {numeric:true})` 的行为值得钉住——
 * 「第2卷」要排在「第10卷」前面，中文名按拼音而不是码点。
 */
import type { Book, Progress } from "@/lib/moji";

export type SortMode = "recent" | "title" | "pages";

/** 中文用拼音序、数字段按数值比；en 环境下同一份实现也能给英文名排序。 */
export function compareTitles(a: string, b: string): number {
  return a.localeCompare(b, "zh-Hans-CN", { numeric: true, sensitivity: "base" });
}

export function lastReadAt(progress: Progress[] | undefined, id: string): number {
  return progress?.find((p) => p.book === id)?.updated_at ?? 0;
}

/**
 * 过滤 + 排序，返回新数组（不改入参）。
 *
 * `recent` 里没有进度的书排在最后，但彼此之间仍按书名排——否则「没读过的书」
 * 顺序会随 SQLite 返回顺序抖动，界面看着像随机。
 */
export function arrangeBooks(
  books: Book[],
  opts: { query?: string; sort?: SortMode; progress?: Progress[] },
): Book[] {
  const query = (opts.query ?? "").trim().toLowerCase();
  const sort = opts.sort ?? "recent";
  const picked = query
    ? books.filter((b) => b.title.toLowerCase().includes(query))
    : books.slice();

  picked.sort((a, b) => {
    if (sort === "title") return compareTitles(a.title, b.title);
    if (sort === "pages") {
      const diff = b.pages - a.pages;
      return diff !== 0 ? diff : compareTitles(a.title, b.title);
    }
    const diff = lastReadAt(opts.progress, b.id) - lastReadAt(opts.progress, a.id);
    return diff !== 0 ? diff : compareTitles(a.title, b.title);
  });
  return picked;
}
