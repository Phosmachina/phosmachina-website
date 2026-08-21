import { applyFields } from "./fragments";
import { describe, expect, it } from "bun:test";

describe("applyFields", () => {
  it("fills data-field spans and escapes text", () => {
    const html = `<li><span data-field="title"></span> <span data-field="date"></span></li>`;
    const out = applyFields(html, { title: "A & B", date: "2026" });
    expect(out).toContain("A &amp; B");
    expect(out).toContain("2026");
  });
  it("leaves unknown fields untouched", () => {
    expect(applyFields(`<span data-field="x"></span>`, {})).toContain("data-field=\"x\"");
  });
});
