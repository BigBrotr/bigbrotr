/* The one script of the web interface (web.md#technology, #status). It refreshes the status page every 10 s, the tick
   of the governor: it fetches the same address and replaces the content of <main> and the context line, and it sets
   the title of the tab, which carries the verdict. A refresh never takes what the reader holds: a tick is skipped
   while the focus is inside <main> or text is selected there, and a disclosure that is open stays open (by its id,
   else by its place). The page is complete and correct without the script; a failed fetch leaves the page as it is,
   with its own "as of". The page /status?refresh=off does not load this file. */
(function () {
  var main = document.querySelector("main");
  if (!main || !window.fetch || !window.DOMParser) return;
  function held() {
    var a = document.activeElement, s = window.getSelection && window.getSelection();
    if (a && a !== main && main.contains(a)) return true;
    return !!(s && !s.isCollapsed && s.anchorNode && main.contains(s.anchorNode));
  }
  function opened(root) {
    var out = {};
    Array.prototype.forEach.call(root.querySelectorAll("details"), function (d, i) { if (d.open) out[d.id || "#" + i] = 1; });
    return out;
  }
  function tick() {
    if (held()) { setTimeout(tick, 10000); return; }
    fetch(location.href, { headers: { accept: "text/html" }, cache: "no-store" })
      .then(function (r) { return r.ok ? r.text() : Promise.reject(r.status); })
      .then(function (text) {
        if (held()) return;
        var next = new DOMParser().parseFromString(text, "text/html");
        var m = next.querySelector("main"), c = next.querySelector(".ctx"), open = opened(main);
        if (!m) return;
        Array.prototype.forEach.call(m.querySelectorAll("details"), function (d, i) { if (open[d.id || "#" + i]) d.open = true; });
        main.replaceChildren.apply(main, Array.prototype.slice.call(m.childNodes));
        if (c) document.querySelector(".ctx").replaceWith(c);
        if (next.title) document.title = next.title;
      })
      .catch(function () {})
      .then(function () { setTimeout(tick, 10000); });
  }
  setTimeout(tick, 10000);
})();
