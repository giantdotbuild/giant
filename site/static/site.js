// Tables get a box. Code blocks get a file-name header (from ```toml,name=giant.toml) and a copy
// button; `console` blocks are styled as a terminal. Then docs search.
const copyIcon =
  '<svg aria-hidden="true" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7"><rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V4H4v12h4"/></svg>';

function copyButton(label, text) {
  const b = document.createElement("button");
  b.type = "button";
  b.className = "copy";
  b.setAttribute("aria-label", label);
  b.innerHTML = copyIcon;
  b.addEventListener("click", async () => {
    await navigator.clipboard.writeText(text());
    b.dataset.copied = "";
    setTimeout(() => delete b.dataset.copied, 1200);
  });
  return b;
}

// Tables scroll sideways in a bordered box instead of squeezing their columns.
for (const table of document.querySelectorAll(".prose table")) {
  const box = document.createElement("div");
  box.className = "table";
  table.before(box);
  box.append(table);
}

for (const pre of document.querySelectorAll(".prose pre")) {
  const code = pre.querySelector("code");
  const box = document.createElement("div");
  box.className = "code";
  pre.replaceWith(box);
  box.append(pre);
  const terminal = ["console", "shellsession"].includes(code?.dataset.lang);
  // In a terminal, copy only the commands.
  const text = () =>
    terminal
      ? pre.innerText.split("\n").filter((l) => l.startsWith("$ ")).map((l) => l.slice(2)).join("\n")
      : pre.innerText;
  const button = copyButton("Copy code", text);
  if (code?.dataset.name) {
    const head = document.createElement("div");
    head.className = "code-head";
    head.append(code.dataset.name, button);
    box.prepend(head);
  } else {
    box.append(button);
  }
  if (code?.dataset.lang === "toml") {
    for (const line of code.querySelectorAll(".giallo-l")) {
      if (line.textContent.trimStart().startsWith("[")) line.classList.add("dim");
    }
  }
  if (terminal) {
    box.classList.add("is-terminal");
    for (const line of code.querySelectorAll(".giallo-l")) {
      line.innerHTML = line.innerHTML
        .replace(/^(<span[^>]*>)?\$ /, '$1<span class="prompt">$</span> ')
        .replace(/✓/g, '<span class="t-hi">✓</span>');
    }
  }
}

for (const box of document.querySelectorAll("[data-copy]")) {
  box.append(copyButton(box.dataset.copy, () => box.querySelector("code").innerText));
}

const input = document.getElementById("search");
const results = document.getElementById("search-results");
if (input) {
  let index;
  const script = (src) =>
    new Promise((resolve) => {
      const s = document.createElement("script");
      s.src = src;
      s.onload = resolve;
      document.head.append(s);
    });
  const load = () =>
    (index ??= script("/elasticlunr.min.js")
      .then(() => script("/search_index.en.js"))
      .then(() => elasticlunr.Index.load(window.searchIndex)));
  input.addEventListener("focus", load);
  input.addEventListener("input", async () => {
    const q = input.value.trim();
    const idx = await load();
    const hits = q ? idx.search(q, { bool: "AND", expand: true }).slice(0, 8) : [];
    results.replaceChildren(
      ...hits.map(({ ref }) => {
        const doc = idx.documentStore.getDoc(ref);
        const li = document.createElement("li");
        const a = document.createElement("a");
        a.href = ref;
        a.textContent = doc.title;
        const span = document.createElement("span");
        span.textContent = doc.body.slice(0, 90) + "…";
        a.append(span);
        li.append(a);
        return li;
      }),
    );
  });
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") results.querySelector("a")?.click();
    if (e.key === "Escape") { input.value = ""; results.replaceChildren(); input.blur(); }
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "/" && document.activeElement !== input) {
      e.preventDefault();
      input.focus();
    }
  });
}
