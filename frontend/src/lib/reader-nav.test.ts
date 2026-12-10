import { describe, expect, test } from "bun:test";

import { hitZone, keyToTurn, nextPage, prevPage, spreadOf } from "@/lib/reader-nav";

describe("spreadOf 单页", () => {
  test("ltr 放左边，rtl 放右边", () => {
    expect(spreadOf(3, 10, false, "ltr")).toEqual({ left: 3, right: null });
    expect(spreadOf(3, 10, false, "rtl")).toEqual({ left: null, right: 3 });
  });
});

describe("spreadOf 双页", () => {
  test("从奇数页进入是 (p, p+1)", () => {
    expect(spreadOf(1, 10, true, "ltr")).toEqual({ left: 1, right: 2 });
    expect(spreadOf(5, 10, true, "ltr")).toEqual({ left: 5, right: 6 });
  });

  test("从偶数页进入也对齐到同一对（不会错位）", () => {
    expect(spreadOf(2, 10, true, "ltr")).toEqual({ left: 1, right: 2 });
    expect(spreadOf(6, 10, true, "ltr")).toEqual({ left: 5, right: 6 });
  });

  test("rtl 把小的那页放到视觉右侧", () => {
    expect(spreadOf(5, 10, true, "rtl")).toEqual({ left: 6, right: 5 });
  });

  test("最后一页没有配对时留空", () => {
    expect(spreadOf(9, 9, true, "ltr")).toEqual({ left: 9, right: null });
    expect(spreadOf(9, 9, true, "rtl")).toEqual({ left: null, right: 9 });
  });
});

describe("nextPage / prevPage", () => {
  test("单页步长 1，双页步长 2", () => {
    expect(nextPage(3, 10, false)).toBe(4);
    expect(nextPage(3, 10, true)).toBe(5);
    expect(prevPage(4, 10, false)).toBe(3);
    expect(prevPage(5, 10, true)).toBe(3);
  });

  test("从偶数页往回退也落在前一对的第一页", () => {
    expect(prevPage(6, 10, true)).toBe(3);
    expect(prevPage(2, 10, true)).toBe(1);
  });

  test("两头都不越界", () => {
    expect(prevPage(1, 10, true)).toBe(1);
    expect(prevPage(1, 10, false)).toBe(1);
    expect(nextPage(10, 10, false)).toBe(10);
    expect(nextPage(9, 10, true)).toBe(10);
    expect(nextPage(10, 10, true)).toBe(10);
  });
});

describe("hitZone", () => {
  test("ltr：左三分之一上一页，右三分之一下一页，中间不翻", () => {
    expect(hitZone(10, 100, "ltr")).toBe("prev");
    expect(hitZone(90, 100, "ltr")).toBe("next");
    expect(hitZone(50, 100, "ltr")).toBe("none");
  });

  test("rtl：左右互换", () => {
    expect(hitZone(10, 100, "rtl")).toBe("next");
    expect(hitZone(90, 100, "rtl")).toBe("prev");
  });

  test("宽度为 0 不炸也不翻", () => {
    expect(hitZone(0, 0, "ltr")).toBe("none");
  });
});

describe("keyToTurn", () => {
  test("ltr：→ 下一页", () => {
    expect(keyToTurn("ArrowRight", "ltr")).toBe("next");
    expect(keyToTurn("ArrowLeft", "ltr")).toBe("prev");
  });

  test("rtl：→ 上一页", () => {
    expect(keyToTurn("ArrowRight", "rtl")).toBe("prev");
    expect(keyToTurn("ArrowLeft", "rtl")).toBe("next");
  });

  test("别的键不管", () => {
    expect(keyToTurn("Enter", "ltr")).toBeNull();
  });
});
