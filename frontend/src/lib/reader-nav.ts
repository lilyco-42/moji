/**
 * 阅读器的翻页几何：单页/双页、左右方向、点击分区。
 *
 * 为什么单独抽出来：这几条规则全是「差一」和「镜像」的活——日漫右翻时
 * 偶数页该在左边还是右边、双页模式翻两页还是翻一页、点屏幕左三分之一是上一页还是下一页。
 * 放在组件里没人能验证，抽出来就能一条一条钉住。
 */

/** 翻页方向：`ltr` 是先左后右（欧美/国漫），`rtl` 是右翻（日漫）。 */
export type Dir = "ltr" | "rtl";

/** 一屏上要画的页（`null` 表示这一侧空着，比如双页模式的最后一页）。 */
export interface Spread {
  /** 视觉左侧那页 */
  left: number | null;
  /** 视觉右侧那页 */
  right: number | null;
}

/**
 * 当前页在屏幕上该摆在哪。
 *
 * 双页模式按「一对」对齐：`(page, page+1)`，且**永远是较小页在前**，
 * 再由 `dir` 决定它落在视觉左侧还是右侧。翻页从奇数页起（1、3、5…），
 * 这样 2 页一组不会因为从偶数页进入而错位——错位是双页模式最常见的 bug。
 */
export function spreadOf(page: number, total: number, double: boolean, dir: Dir): Spread {
  if (!double) {
    return dir === "rtl" ? { left: null, right: page } : { left: page, right: null };
  }
  const first = page % 2 === 1 ? page : page - 1;
  const second = first + 1 <= total ? first + 1 : null;
  const pair = [first, second] as const;
  return dir === "rtl"
    ? { left: pair[1], right: pair[0] }
    : { left: pair[0], right: pair[1] };
}

/** 下一页：双页走两页，单页走一页；到末页就停住（不循环，漫画里循环会让人 confuse）。 */
export function nextPage(page: number, total: number, double: boolean): number {
  return Math.min(total, page + (double ? 2 : 1));
}

/** 上一页。从第 2 页往上退时，双页模式要退到「前一对」的第一页。 */
export function prevPage(page: number, total: number, double: boolean): number {
  if (!double) return Math.max(1, page - 1);
  // 当前对的第一页减二：1 → 1（停住），3 → 1，5 → 3
  const first = page % 2 === 1 ? page : page - 1;
  return Math.max(1, Math.min(total, first - 2));
}

/** 点屏幕哪块算「下一页」。右翻模式下这一块在左边。 */
export type Zone = "prev" | "next" | "none";

export function hitZone(x: number, width: number, dir: Dir): Zone {
  if (width <= 0) return "none";
  const ratio = x / width;
  if (ratio < 0.35) return dir === "rtl" ? "next" : "prev";
  if (ratio > 0.65) return dir === "rtl" ? "prev" : "next";
  return "none";
}

/** 方向键 → 语义。右翻模式下 → 是「上一页」。 */
export function keyToTurn(key: string, dir: Dir): "prev" | "next" | null {
  if (key !== "ArrowLeft" && key !== "ArrowRight") return null;
  const forward = key === "ArrowRight";
  if (dir === "rtl") return forward ? "prev" : "next";
  return forward ? "next" : "prev";
}

// ---------------------------------------------------------------- 滚动模式

/** 阅读模式：整页翻（paged），还是上下连着滚（scroll，条漫）。 */
export type Mode = "paged" | "scroll";

export function modeOf(raw: unknown): Mode {
  return raw === "scroll" ? "scroll" : "paged";
}

/**
 * 滚动模式下「现在读到第几页」。
 *
 * 判据取**视口中线**落在哪一页的纵向区间里，而不是「哪页在屏幕最上面」——
 * 翻到半页时最上面那页往往只剩一条边，按它算会稳定地慢半页。
 * `tops` 是每页在滚动内容里的 offsetTop（升序），返回 1 基页码。
 */
export function pageAtCenter(tops: number[], scrollTop: number, viewportHeight: number): number {
  if (tops.length === 0) return 1;
  const center = scrollTop + viewportHeight / 2;
  // 二分找最后一个 top <= center 的页；center 在首屏之上就是第 1 页
  let lo = 0;
  let hi = tops.length - 1;
  let found = 0;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (tops[mid] <= center) {
      found = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  return found + 1;
}
