// The design-system preview's frame: violet top bar with the logo, and the page index.
(function () {
  var PAGES = [
    { g: "Viewfinder" },
    { f: "index.html", n: "00", t: "In breve" },
    { f: "foundations.html", n: "01", t: "Fondamenti" },
    { f: "components.html", n: "02", t: "Componenti" },
    { f: "data.html", n: "03", t: "Dati e grafici" },
    { g: "Dove si usa" },
    { f: "terminal.html", n: "04", t: "Terminale" },
    { f: "web.html", n: "05", t: "Interfaccia web" },
    { f: "docs.html", n: "06", t: "Documentazione e condivisione" }
  ];
  var here = location.pathname.split("/").pop() || "index.html";
  if (!PAGES.some(function (p) { return p.f === here; })) here = "index.html";
  var cur = PAGES.filter(function (p) { return p.f === here; })[0];
  var bar = document.createElement("header"); bar.className = "topbar";
  bar.innerHTML = '<a class="brand" href="index.html"><img src="assets/brand/mark.svg" alt=""><b>BigBrotr</b></a>' +
    '<span class="where">Sistema di design · ' + (cur ? cur.n + " " + cur.t : "") + '</span>' +
    '<a class="xlink" href="../preview/index.html">Anteprima del prodotto →</a>' +
    '<span class="live"><span class="recdot blink" aria-hidden="true"></span>Viewfinder · proposta</span>';
  document.body.insertBefore(bar, document.body.firstChild);
  var side = document.querySelector(".side"); if (!side) return;
  var html = "<nav>";
  PAGES.forEach(function (p) {
    if (p.g) { html += '<div class="grp">' + p.g + "</div>"; return; }
    var on = p.f === here;
    html += '<a class="pg' + (on ? " on" : "") + '" href="' + p.f + '"><span class="n">' + p.n + "</span><span>" + p.t + "</span></a>";
    if (on) { var hs = document.querySelectorAll("main section.s[id] > h2");
      if (hs.length) { html += '<ul class="toc">'; hs.forEach(function (h) { html += '<li><a href="#' + h.parentElement.id + '">' + h.textContent + "</a></li>"; }); html += "</ul>"; } }
  });
  side.innerHTML = html + "</nav>";
})();
