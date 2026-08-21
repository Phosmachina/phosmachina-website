/// <template>-based dynamic fragments (spec §8, decision 15) — no HTMX.

function escapeText(s: string): string {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

/// Pure, DOM-free core (bun-testable): fill every `data-field="x"` element
/// in `html` with `data[x]`, text-escaped. Unknown fields left untouched.
export function applyFields(html: string, data: Record<string, string>): string {
  return html.replace(/data-field="([^"]*)"[^>]*></g, (whole, field: string) => {
    const value = Object.prototype.hasOwnProperty.call(data, field) ? escapeText(data[field]) : "";
    // `whole` ends with the closing tag's `<` (the regex consumed it): strip
    // it, emit the escaped value between the tags, restore the `<`. An empty
    // value reproduces `whole` verbatim — unknown fields stay untouched.
    return `${whole.slice(0, -1)}${value}${whole.slice(-1)}`;
  });
}

export function fillTemplate(
  tpl: HTMLTemplateElement,
  data: Record<string, string>,
): DocumentFragment {
  const frag = tpl.content.cloneNode(true) as DocumentFragment;
  for (const el of frag.querySelectorAll<HTMLElement>("[data-field]")) {
    const field = el.dataset.field;
    if (field && field in data) el.textContent = data[field];
  }
  return frag;
}

export async function loadFragment(url: string, templateId: string, target: HTMLElement): Promise<void> {
  const [html, tpl] = await Promise.all([
    fetch(url).then((r) => { if (!r.ok) throw new Error(`${r.status}`); return r.text(); }),
    Promise.resolve(document.getElementById(templateId) as HTMLTemplateElement | null),
  ]);
  if (!tpl) throw new Error(`no template #${templateId}`);
  const scratch = document.createElement("div");
  scratch.innerHTML = html;
  const source = scratch.querySelector("template");
  target.replaceChildren(source ? fillTemplate(tpl, {}) : document.createTextNode(""));
}
