const SCENES: Record<string, () => Promise<unknown>> = {
  landing: () => import("./scenes/landing.ts"),
  blog: () => import("./scenes/blog.ts"),
  docs: () => import("./scenes/docs.ts"),
  art: () => import("./scenes/art.ts"),
};

const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
const io = new IntersectionObserver((entries) => {
  for (const e of entries) {
    if (!e.isIntersecting) continue;
    io.unobserve(e.target);
    const scene = (e.target as HTMLElement).dataset.scene ?? "";
    const load = SCENES[scene];
    if (!load || reduced) continue; // static fallback: the markup already stands alone
    load().catch((err) => console.warn(`scene ${scene} failed:`, err));
  }
});
for (const el of document.querySelectorAll<HTMLElement>("[data-scene]")) io.observe(el);
