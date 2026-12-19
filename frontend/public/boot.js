// Theme & language boot — runs synchronously before first paint so neither theme flashes
// while allowing a strict `script-src 'self'` Content-Security-Policy (no inline scripts).
// Keep the two hex values in sync with --bg in src/styles.css and THEME_COLORS in src/theme.ts.
(function () {
  // Let the interface paint with local fallbacks while the optional fonts load.
  document.addEventListener("load", function activateFonts(event) {
    if (event.target.id !== "typefaces") return;
    document.removeEventListener("load", activateFonts, true);
    event.target.media = "all";
  }, true);
  try {
    var t = localStorage.getItem("nami-theme");
    if (t !== "light" && t !== "dark") {
      t =
        window.matchMedia && window.matchMedia("(prefers-color-scheme: light)").matches
          ? "light"
          : "dark";
    }
    document.documentElement.dataset.theme = t;
    var m = document.querySelector('meta[name="theme-color"]');
    if (m) m.setAttribute("content", t === "light" ? "#f5f3ee" : "#080b10");
    var langParam = new URLSearchParams(window.location.search).get("lang");
    var lang =
      langParam === "ja" || langParam === "en" ? langParam : localStorage.getItem("nami-lang");
    if (lang === "ja" || lang === "en") {
      document.documentElement.lang = lang;
    }
  } catch {
    document.documentElement.dataset.theme = "dark";
  }
})();
