import { describe, expect, test } from "bun:test";

import { groupSeries, parseNumber, seriesKey, volumeOf } from "@/lib/series";

describe("parseNumber", () => {
  test("阿拉伯数字与中文数字", () => {
    expect(parseNumber("7")).toBe(7);
    expect(parseNumber("07")).toBe(7);
    expect(parseNumber("十二")).toBe(12);
    expect(parseNumber("二十三")).toBe(23);
    expect(parseNumber("一百")).toBe(100);
    expect(parseNumber("十")).toBe(10);
  });

  test("不是数字就 null", () => {
    expect(parseNumber("")).toBeNull();
    expect(parseNumber("abc")).toBeNull();
    expect(parseNumber("第1")).toBeNull();
  });
});

describe("volumeOf", () => {
  test("中文卷号", () => {
    expect(volumeOf("海贼王 第01卷")).toBe(1);
    expect(volumeOf("灌篮高手 第12卷")).toBe(12);
    expect(volumeOf("进击的巨人 第十二卷")).toBe(12);
    expect(volumeOf("火影忍者 第3话")).toBe(3);
  });

  test("全角括号与空格都认", () => {
    expect(volumeOf("海贼王（第2卷）")).toBe(2);
    expect(volumeOf("死神  第 4 册")).toBe(4);
  });

  test("英文写法", () => {
    expect(volumeOf("One Piece Vol.3")).toBe(3);
    expect(volumeOf("Berserk volume 12")).toBe(12);
    expect(volumeOf("Naruto v2")).toBe(2);
  });

  test("纯数字结尾（有分隔符才算）", () => {
    expect(volumeOf("海贼王 03")).toBe(3);
    expect(volumeOf("Berserk_12")).toBe(12);
    expect(volumeOf("One Piece - 5")).toBe(5);
  });

  test("没有卷号 / 不该误判的", () => {
    expect(volumeOf("航海日志")).toBeNull();
    expect(volumeOf("1984")).toBeNull(); // 标题本身是数字，不当作卷号
    expect(volumeOf("Level 2 读者")).toBeNull(); // 数字后面还有字
  });
});

describe("seriesKey", () => {
  test("砍掉卷号尾巴", () => {
    expect(seriesKey("海贼王 第01卷")).toBe("海贼王");
    expect(seriesKey("One Piece Vol.3")).toBe("One Piece");
    expect(seriesKey("海贼王 03")).toBe("海贼王");
  });

  test("没有卷号 = 不属于系列", () => {
    expect(seriesKey("航海日志")).toBeNull();
  });

  test("卷号就是标题全部时也不归组", () => {
    expect(seriesKey("第01卷")).toBeNull();
  });
});

describe("groupSeries", () => {
  const books = [
    { id: "a1", title: "海贼王 第01卷", pages: 100 },
    { id: "a2", title: "海贼王 第02卷", pages: 110 },
    { id: "a10", title: "海贼王 第10卷", pages: 120 },
    { id: "s1", title: "航海日志", pages: 30 },
    { id: "b1", title: "Berserk Vol.1", pages: 50 },
  ];

  test("同一系列归一组，组内按卷号升序（2 在 10 前面）", () => {
    const groups = groupSeries(books);
    const onePiece = groups.find((g) => g.key === "海贼王")!;
    expect(onePiece.multi).toBe(true);
    expect(onePiece.books.map((b) => b.id)).toEqual(["a1", "a2", "a10"]);
    expect(onePiece.pages).toBe(330);
  });

  test("单本自成一组，multi=false，key 就是书名", () => {
    const groups = groupSeries(books);
    const single = groups.find((g) => g.key === "航海日志")!;
    expect(single.multi).toBe(false);
    expect(single.books).toHaveLength(1);
  });

  test("组间最近读过的在前，没读过的按名字", () => {
    const groups = groupSeries(books, [
      { book: "s1", page: 5, updated_at: 900 },
      { book: "a2", page: 7, updated_at: 100 },
    ]);
    expect(groups.map((g) => g.key)).toEqual(["航海日志", "海贼王", "Berserk"]);
  });

  test("latest 记录该系列读得最远那卷的页码与时间", () => {
    const groups = groupSeries(books, [
      { book: "a1", page: 99, updated_at: 100 },
      { book: "a2", page: 3, updated_at: 500 },
    ]);
    const onePiece = groups.find((g) => g.key === "海贼王")!;
    expect(onePiece.latest).toEqual({ volume: 2, title: "海贼王 第02卷", page: 3, at: 500 });
  });

  test("没有进度的组 latest 为 null", () => {
    const groups = groupSeries(books);
    expect(groups.every((g) => g.latest === null)).toBe(true);
  });

  test("没有卷号的书不硬塞进系列，自成一组", () => {
    // 「海贼王 番外篇」猜不出属不属于海贼王系列，宁可单列也不要合并错
    const groups = groupSeries([
      { id: "x2", title: "海贼王 第02卷", pages: 10 },
      { id: "x0", title: "海贼王 番外篇", pages: 10 },
    ]);
    expect(groups.map((g) => g.key).sort()).toEqual(["海贼王", "海贼王 番外篇"]);
    expect(groups.find((g) => g.key === "海贼王")!.books.map((b) => b.id)).toEqual(["x2"]);
  });
});
