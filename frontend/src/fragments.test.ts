import { applyFields } from "./fragments";
import { describe, expect, it } from "bun:test";

describe("applyFields", () => {
  it("fills a data-field element with the escaped value between the tags", () => {
    expect(applyFields(`<span data-field="title"></span>`, { title: "A & B" })).toBe(
      `<span data-field="title">A &amp; B</span>`,
    );
  });
  it("escapes markup-significant characters (&, <, >) — quotes are inert in text content", () => {
    expect(
      applyFields(`<span data-field="t"></span>`, { t: `&<>"'` }),
    ).toBe(`<span data-field="t">&amp;&lt;&gt;"'</span>`);
  });
  it("leaves unknown fields untouched (empty host element unchanged)", () => {
    expect(applyFields(`<span data-field="x"></span>`, {})).toBe(
      `<span data-field="x"></span>`,
    );
  });
  it("fills two different fields in one template", () => {
    const html = `<li><span data-field="title"></span> <span data-field="date"></span></li>`;
    expect(applyFields(html, { title: "A & B", date: "2026" })).toBe(
      `<li><span data-field="title">A &amp; B</span> <span data-field="date">2026</span></li>`,
    );
  });
});
