// Wiki helpers for the mdBook build (book.toml). The Markdown pages need
// neither: GitHub renders their Mermaid blocks and relative links itself.
//
// 1. Mermaid: ```mermaid blocks become diagrams, redrawn on a theme switch.
// 2. Repo links: a relative link that leaves docs/ (e.g. ../apps/edge/README.md)
//    points at the file on GitHub, since the book only contains docs/.
(() => {
  const REPO = "https://github.com/gavriktonio/atrium";
  const MERMAID = "https://cdn.jsdelivr.net/npm/mermaid@11.4.1/dist/mermaid.esm.min.mjs";

  const bookRoot = new URL(path_to_root || "./", location.href).href;
  const repoRoot = new URL("../", bookRoot).href;

  for (const a of document.querySelectorAll("#mdbook-content a[href], main a[href]")) {
    const href = a.getAttribute("href");
    if (/^([a-z]+:|#|\/)/i.test(href)) continue;
    const url = new URL(href, location.href);
    if (url.href.startsWith(bookRoot) || !url.href.startsWith(repoRoot)) continue;
    // mdBook turned `.md` into `.html`; GitHub has the Markdown.
    const path = url.pathname.slice(new URL(repoRoot).pathname.length).replace(/\.html$/, ".md");
    const kind = path === "" || path.endsWith("/") ? "tree" : "blob";
    a.href = `${REPO}/${kind}/main/${path}${url.hash}`;
  }

  const blocks = [...document.querySelectorAll("code.language-mermaid")];
  if (blocks.length === 0) return;
  const diagrams = blocks.map((code) => {
    const div = document.createElement("div");
    div.className = "mermaid-diagram";
    div.dataset.source = code.textContent;
    code.closest("pre").replaceWith(div);
    return div;
  });

  const dark = () => /\b(coal|navy|ayu)\b/.test(document.documentElement.className);
  import(MERMAID).then(({ default: mermaid }) => {
    let n = 0;
    const draw = async () => {
      mermaid.initialize({ startOnLoad: false, theme: dark() ? "dark" : "default" });
      for (const div of diagrams) {
        try {
          const { svg } = await mermaid.render(`mermaid-${n++}`, div.dataset.source);
          div.innerHTML = svg;
        } catch (e) {
          div.textContent = div.dataset.source;
          div.classList.add("mermaid-error");
        }
      }
    };
    draw();
    let wasDark = dark();
    new MutationObserver(() => {
      if (dark() !== wasDark) {
        wasDark = dark();
        draw();
      }
    }).observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
  });
})();
