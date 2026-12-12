// Injected into the Tauri build's page by `capture.ts`, after the bench's
// `page.js`: what records the reference the GPUI port is held against —
// the layout tree with every element's box and computed style.
// Nothing here ships with the app.
(() => {
  if (window.__wfd) return "already";
  const round = (n) => Math.round(n * 100) / 100;

  // The properties a flat, box-drawn skin is made of: layout, box,
  // paint, type. Everything the Studio stylesheet writes is among them.
  const PROPS = [
    "display",
    "position",
    "boxSizing",
    "flexDirection",
    "flexWrap",
    "flexGrow",
    "flexShrink",
    "flexBasis",
    "alignItems",
    "alignSelf",
    "justifyContent",
    "rowGap",
    "columnGap",
    "width",
    "height",
    "minWidth",
    "minHeight",
    "maxWidth",
    "maxHeight",
    "paddingTop",
    "paddingRight",
    "paddingBottom",
    "paddingLeft",
    "marginTop",
    "marginRight",
    "marginBottom",
    "marginLeft",
    "color",
    "backgroundColor",
    "backgroundImage",
    "borderTopWidth",
    "borderRightWidth",
    "borderBottomWidth",
    "borderLeftWidth",
    "borderTopStyle",
    "borderTopColor",
    "borderRightColor",
    "borderBottomColor",
    "borderLeftColor",
    "borderTopLeftRadius",
    "borderTopRightRadius",
    "borderBottomRightRadius",
    "borderBottomLeftRadius",
    "boxShadow",
    "opacity",
    "overflowX",
    "overflowY",
    "fontFamily",
    "fontSize",
    "fontWeight",
    "fontStyle",
    "lineHeight",
    "letterSpacing",
    "textTransform",
    "textAlign",
    "textOverflow",
    "whiteSpace",
    "transform",
    "zIndex",
    "objectFit",
    "outlineStyle",
    "outlineWidth",
    "outlineColor",
    "outlineOffset",
  ];
  const KEPT_ATTRS = new Set([
    "role",
    "title",
    "placeholder",
    "alt",
    "dir",
    "type",
    "tabindex",
    "viewbox",
    "fill",
    "stroke",
    "stroke-width",
    "stroke-linecap",
    "stroke-linejoin",
    "width",
    "height",
    "x",
    "y",
  ]);

  function record(el) {
    const cs = getComputedStyle(el);
    if (cs.display === "none" || cs.visibility === "hidden") return null;
    if (cs.opacity === "0") return null;
    const r = el.getBoundingClientRect();
    const tag = el.tagName.toLowerCase();
    if (tag === "script" || tag === "style" || tag === "template") return null;
    if (r.width < 0.5 && r.height < 0.5) return null;

    const attrs = {};
    for (const a of el.attributes) {
      const name = a.name.toLowerCase();
      if (
        name.startsWith("data-") ||
        KEPT_ATTRS.has(name) ||
        name.startsWith("aria-")
      ) {
        attrs[name] = a.value;
      }
    }
    if (tag === "img" && el.currentSrc)
      attrs.src = el.currentSrc.replace(/^.*?\/([^/]+)$/, "$1");

    const own = [...el.childNodes]
      .filter((n) => n.nodeType === 3)
      .map((n) => n.textContent)
      .join(" ")
      .replace(/\s+/g, " ")
      .trim();

    const node = {
      tag,
      attrs: Object.keys(attrs).length ? attrs : undefined,
      cls: el.getAttribute("class") || undefined,
      rect: [round(r.x), round(r.y), round(r.width), round(r.height)],
      text: own || undefined,
    };

    if (tag === "svg") {
      // The icon itself, whole: its paths are how it is told from another.
      node.svg = el.outerHTML;
      return node;
    }
    if (el.namespaceURI === "http://www.w3.org/2000/svg") return null;

    const style = {};
    for (const p of PROPS) style[p] = cs[p];
    node.style = style;

    const children = [];
    for (const c of el.children) {
      const rec = record(c);
      if (rec) children.push(rec);
    }
    if (children.length) node.children = children;
    return node;
  }

  /** The first committed fibre value that has `key` as a function. */
  function findContext(key) {
    const rootEl = document.getElementById("root");
    const k = Object.keys(rootEl).find((x) =>
      x.startsWith("__reactContainer$"),
    );
    const stack = [rootEl[k].stateNode.current];
    while (stack.length) {
      const f = stack.pop();
      if (!f) continue;
      const v = f.memoizedProps && f.memoizedProps.value;
      if (v && typeof v[key] === "function") return v;
      if (f.child) stack.push(f.child);
      if (f.sibling) stack.push(f.sibling);
    }
    return null;
  }

  window.__wfd = {
    /** The tree under `selector` (`#root` by default), as JSON text. */
    tree(selector = "#root") {
      const root = document.querySelector(selector);
      if (!root) return "null";
      const tree = record(root);
      const meta = {
        vw: innerWidth,
        vh: innerHeight,
        dpr: devicePixelRatio,
        active: document.activeElement && document.activeElement.tagName,
        hover: [...document.querySelectorAll(":hover")].length - 1,
        focus: [...document.querySelectorAll(":focus-visible")].map(
          (e) => `${e.tagName.toLowerCase()}[${e.getAttribute("aria-label") || e.getAttribute("data-nav-item") !== null ? "data-nav-item" : ""}]`,
        ),
      };
      return JSON.stringify({ meta, tree });
    },
    findContext,
    sleep: (ms) => new Promise((r) => setTimeout(r, ms)),
    /** Click the first element `selector` matches. */
    click(selector, index = 0) {
      const els = document.querySelectorAll(selector);
      const el = els[index];
      if (!el) throw new Error(`no ${selector}[${index}]`);
      el.click();
      return `clicked ${selector}[${index}]`;
    },
    /** No element answers the pointer, and no rule paints a hover: the
     *  pointer sits wherever it sits over the window, so a capture that
     *  kept `:hover` would hold whatever it rests on. Every rule whose
     *  selector asks for a hover is taken out of its stylesheet. */
    noHover() {
      if (document.getElementById("__wfd-nohover")) return "already";
      const s = document.createElement("style");
      s.id = "__wfd-nohover";
      s.textContent = "*,*::before,*::after{pointer-events:none !important}";
      document.head.appendChild(s);
      let removed = 0;
      const strip = (rules) => {
        for (let i = rules.length - 1; i >= 0; i--) {
          const rule = rules[i];
          if (rule.selectorText && rule.selectorText.includes(":hover")) {
            rules.deleteRule(i);
            removed++;
          } else if (rule.cssRules) {
            strip(rule.cssRules);
          }
        }
      };
      for (const sheet of document.styleSheets) {
        try {
          strip(sheet.cssRules);
        } catch {}
      }
      return removed;
    },
    hover(selector, index = 0) {
      document.getElementById("__wfd-nohover")?.remove();
      const el = document.querySelectorAll(selector)[index];
      if (!el) throw new Error(`no ${selector}[${index}]`);
      const r = el.getBoundingClientRect();
      for (const type of ["pointerover", "pointerenter", "mouseover", "mouseenter", "mousemove"])
        el.dispatchEvent(
          new MouseEvent(type, { bubbles: type.endsWith("over") || type.endsWith("move"), clientX: r.x + r.width / 2, clientY: r.y + r.height / 2 }),
        );
      return "hovered";
    },
  };
  return "installed";
})();
