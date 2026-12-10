import { describe, expect, test } from "bun:test";

import { arrangeBooks, compareTitles, lastReadAt } from "@/lib/shelf-sort";
import type { Book, Progress } from "@/lib/moji";

const book = (id: string, title: string, pages = 10): Book =>
  ({ id, title, pages, kind: "comic" }) as Book;

const prog = (book: string, updated_at: number): Progress =>
  ({ book, page: 1, updated_at }) as Progress;

describe("compareTitles", () => {
  test("数字段按数值比：第2卷在 第10卷 前面", () => {
    expect(compareTitles("海贼王 第2卷", "海贼王 第10卷")).toBeLessThan(0);
  });

  test("中文按拼音：安 在 白 前面", () => {
    expect(compareTitles("安达充", "白鸟").valueOf()).toBeLessThan(0);
  });
});

describe("lastReadAt", () => {
  test("没有进度的书算 0（排最后）", () => {
    expect(lastReadAt(undefined, "x")).toBe(0);
    expect(lastReadAt([prog("y", 5)], "x")).toBe(0);
    expect(lastReadAt([prog("x", 7)], "x")).toBe(7);
  });
});

describe("arrangeBooks", () => {
  const books = [book("a", "白鸟"), book("b", "安达充"), book("c", "海贼王 第10卷")];

  test("recent：读过的按时间倒序，没读过的按书名垫底", () => {
    const out = arrangeBooks(books, {
      sort: "recent",
      progress: [prog("c", 100), prog("a", 50)],
    });
    expect(out.map((b) => b.id)).toEqual(["c", "a", "b"]);
  });

  test("title：中文排序不看入参顺序", () => {
    const out = arrangeBooks(books, { sort: "title" });
    expect(out.map((b) => b.title)).toEqual(["安达充", "白鸟", "海贼王 第10卷"]);
  });

  test("pages：页数多的在前，同页数按书名", () => {
    const out = arrangeBooks(
      [book("x", "乙", 5), book("y", "甲", 30), book("z", "丙", 5)],
      { sort: "pages" },
    );
    expect(out.map((b) => b.id)).toEqual(["y", "z", "x"]);
  });

  test("query 不分大小写、只匹配书名，且不改入参", () => {
    const input = [book("a", "One Piece"), book("b", "火影忍者")];
    const out = arrangeBooks(input, { query: "one" });
    expect(out.map((b) => b.id)).toEqual(["a"]);
    expect(input.map((b) => b.id)).toEqual(["a", "b"]);
  });

  test("空查询返回全部（不是空数组）", () => {
    expect(arrangeBooks(books, { query: "   " }).length).toBe(3);
  });
});
