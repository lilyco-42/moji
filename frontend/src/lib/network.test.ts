import { expect, test } from "bun:test";
import { cleanIndex } from "./network";
const item = {
  id: "book",
  title: "Book",
  pages: 3,
  quarkUrl: "https://pan.quark.cn/s/abC1",
};
test("valid public mirror only", () => {
  expect(
    cleanIndex([
      item,
      { ...item, quarkUrl: "https://pan.quark.cn.example/s/abc" },
      { ...item, pages: -1 },
    ]),
  ).toEqual([item]);
});
test("unavailable catalog must not masquerade as online", () => {
  expect(() => cleanIndex({ error: "unavailable" })).toThrow();
  expect(() =>
    cleanIndex([{ ...item, quarkUrl: "javascript:alert(1)" }]),
  ).toThrow();
});
