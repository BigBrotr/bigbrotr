/* The one script of the web interface (web.md#technology). It refreshes the status page every 10 s, the tick of
   the governor: it fetches the same address and replaces the content of <main> and the context line. The page is
   complete and correct without it; a failed fetch leaves the page as it is, with its own "as of". */
(function () {
  var main = document.querySelector("main");
  if (!main || !window.fetch || !window.DOMParser) return;
  function tick() {
    fetch(location.href, { headers: { accept: "text/html" }, cache: "no-store" })
      .then(function (r) { return r.ok ? r.text() : Promise.reject(r.status); })
      .then(function (text) {
        var next = new DOMParser().parseFromString(text, "text/html");
        var m = next.querySelector("main"), c = next.querySelector(".ctx");
        if (m) main.replaceChildren.apply(main, Array.prototype.slice.call(m.childNodes));
        if (c) document.querySelector(".ctx").replaceWith(c);
      })
      .catch(function () {})
      .then(function () { setTimeout(tick, 10000); });
  }
  setTimeout(tick, 10000);
})();
