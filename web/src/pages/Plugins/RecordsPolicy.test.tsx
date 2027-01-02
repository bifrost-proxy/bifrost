import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { RecordsPolicy, type Policy } from "./RecordsPolicy";

it("distinguishes shared data, default deny, and scoped field grants", () => {
  const view = (policy?: Policy, zh = false) =>
    renderToStaticMarkup(<RecordsPolicy zh={zh} policy={policy} />);
  expect(view()).toContain("Invalid collection scope");
  expect(renderToStaticMarkup(<RecordsPolicy zh={false} shared />)).toContain(
    "Shared collection",
  );
  expect(
    renderToStaticMarkup(
      <RecordsPolicy zh shared policy={{ owner: "member", rules: [] }} />,
    ),
  ).toContain("集合授权声明无效");
  expect(view({ owner: "member", rules: [] })).toContain("Center owner only");
  const rules: Policy["rules"] = [
    {
      permission: "browse",
      scope: "own",
      read: ["delta", "note"],
      write: [],
      remove: false,
    },
    {
      permission: "manage",
      scope: "all",
      read: ["review"],
      write: ["review"],
      remove: true,
    },
  ];
  const html = view({ owner: "member", rules });
  for (const label of [
    "Own rows",
    "All rows",
    "delta, note",
    "Write · None",
    "manage",
    "Can delete",
  ])
    expect(html).toContain(label);
  const zh = view({ owner: "member", rules }, true);
  for (const label of ["默认拒绝", "本人记录", "全部记录", "允许删除"])
    expect(zh).toContain(label);
});
