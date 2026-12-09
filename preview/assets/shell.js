// The product preview frame: the violet top bar with the logo, and the chapter index.
(function () {
  var PAGES = [
    { g: "The product" },
    { f: "index.html", n: "00", t: "Map" },
    { f: "product.html", n: "01", t: "Vision, users, principles" },
    { f: "system.html", n: "02", t: "How it works" },
    { g: "The technical core" },
    { f: "collect.html", n: "03", t: "Collection and sync" },
    { f: "flow.html", n: "04", t: "Queues and bottlenecks" },
    { f: "data.html", n: "05", t: "Data model and storage" },
    { f: "config.html", n: "06", t: "Configuration" },
    { f: "census.html", n: "07", t: "Discovery and monitoring" },
    { g: "Using it" },
    { f: "cli.html", n: "08", t: "Command line" },
    { f: "web.html", n: "09", t: "Web interface" },
    { f: "api.html", n: "10", t: "SQL, API, export, relay, MCP" },
    { f: "deploy.html", n: "11", t: "Install and operate" },
    { g: "Building it" },
    { f: "code.html", n: "12", t: "Code, modules and tests" },
    { f: "roadmap.html", n: "13", t: "Releases and critical path" },
    { f: "choices.html", n: "14", t: "All choices" }
  ];
  var here = location.pathname.split("/").pop() || "index.html";
  if (!PAGES.some(function (p) { return p.f === here; })) here = "index.html";
  var cur = PAGES.filter(function (p) { return p.f === here; })[0];

  var bar = document.createElement("header");
  bar.className = "topbar";
  bar.innerHTML = '<a class="brand" href="index.html"><img src="../brand/svg/mark.svg" alt=""><b>BigBrotr</b></a>' +
    '<span class="where">Product preview · ' + (cur ? cur.n + " " + cur.t : "") + '</span>' +
    '<a class="xlink" href="../style/index.html">Design system →</a>' +
    '<a class="xlink" style="margin-left:8px" href="../plan/index.html">Plan →</a>' +
    '<span class="live"><span class="recdot blink" aria-hidden="true"></span>Design · draft</span>';
  document.body.insertBefore(bar, document.body.firstChild);

  var side = document.querySelector(".side");
  if (!side) return;
  var html = "<nav>";
  PAGES.forEach(function (p) {
    if (p.g) { html += '<div class="grp">' + p.g + "</div>"; return; }
    var on = p.f === here;
    html += '<a class="pg' + (on ? " on" : "") + '" href="' + p.f + '"' + (on ? ' aria-current="page"' : "") +
      '><span class="n">' + p.n + "</span><span>" + p.t + "</span></a>";
    if (on) {
      var hs = document.querySelectorAll("main section.s[id] > h2");
      if (hs.length) {
        html += '<ul class="toc">';
        hs.forEach(function (h) { html += '<li><a href="#' + h.parentElement.id + '">' + h.textContent + "</a></li>"; });
        html += "</ul>";
      }
    }
  });
  side.innerHTML = html + "</nav>";

  var i = PAGES.indexOf(cur), main = document.querySelector("main.page");
  if (main && i >= 0) {
    var prev = null, next = null;
    for (var a = i - 1; a >= 0; a--) if (PAGES[a].f) { prev = PAGES[a]; break; }
    for (var b = i + 1; b < PAGES.length; b++) if (PAGES[b].f) { next = PAGES[b]; break; }
    var d = document.createElement("div"); d.className = "next";
    d.innerHTML = (prev ? '<a href="' + prev.f + '">← ' + prev.t + "</a>" : "<span></span>") +
      (next ? '<a href="' + next.f + '">' + next.t + " →</a>" : "<span></span>");
    main.appendChild(d);
  }
})();
