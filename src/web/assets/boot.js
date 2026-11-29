// Boot progress for the saniwalens dashboard.
//
// Loaded as a plain (non-module) script from the body end, before the app
// module: `script-src 'self'` forbids inline script bodies, so this logic
// lives in an external file to stay runnable under the strict CSP (PBI 22).
// It must keep working with zero dependencies while app.js is still loading.
(function () {
  var el = document.querySelector(".boot-loading");
  if (!el) return;
  var text = document.getElementById("boot-phase-text");
  var hint = document.getElementById("boot-slow-hint");
  var reload = document.getElementById("boot-reload-link");
  if (reload) {
    reload.addEventListener("click", function (ev) {
      ev.preventDefault();
      window.location.reload();
    });
  }
  var nav = (navigator.language || "").toLowerCase().startsWith("ja");
  var started = Date.now();
  var phases = nav
    ? ["接続中...", "起動符号を交換中...", "画面を読込中..."]
    : ["Connecting...", "Exchanging launch code...", "Loading views..."];
  var names = ["connect", "exchange", "views"];
  var i = 0;
  function paint() {
    if (!document.body.contains(el)) return false;
    var elapsed = Math.floor((Date.now() - started) / 1000);
    if (text) text.textContent = phases[i] + " (" + elapsed + "s)";
    el.setAttribute("data-boot-phase", names[i]);
    return true;
  }
  paint();
  var tick = setInterval(function () {
    if (!paint()) {
      clearInterval(timer);
      clearInterval(tick);
    }
  }, 1000);
  var timer = setInterval(function () {
    if (!document.body.contains(el)) {
      clearInterval(timer);
      clearInterval(tick);
      return;
    }
    i = (i + 1) % phases.length;
    paint();
  }, 4000);
  setTimeout(function () {
    if (document.body.contains(el) && hint) hint.hidden = false;
  }, 15000);
})();
