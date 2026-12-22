/* Specimen only: lets a frame of web.html force a theme (product/PAGE.html?theme=dark). The product has no such
   script: a page follows prefers-color-scheme. It is a file, never text in a page, because the content security
   policy of the product allows scripts from its own origin only (script-src 'self'). */
(function () {
  var t = new URLSearchParams(location.search).get("theme");
  if (t === "light" || t === "dark") document.documentElement.dataset.theme = t;
})();
