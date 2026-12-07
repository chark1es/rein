// Applies the saved theme before the page paints. A file of its own, not an
// inline script, because the relay serves the site with `script-src 'self'`.
var t = null;
try {
  t = localStorage.getItem("rein.site.theme");
} catch {}
if (t === "dark" || t === "light") document.documentElement.classList.add(t);
