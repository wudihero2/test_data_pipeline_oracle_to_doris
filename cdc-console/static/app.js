// No inline scripts (the Content-Security-Policy forbids them): behaviour hangs off data- attributes.
document.addEventListener("submit", function (e) {
  var msg = e.target.getAttribute("data-confirm");
  if (msg && !window.confirm(msg)) e.preventDefault();
});
document.addEventListener("change", function (e) {
  if (e.target.hasAttribute("data-autosubmit")) e.target.form.submit();
});
// hover / focus help on the (i) icons
document.querySelectorAll('[data-bs-toggle="tooltip"]').forEach(function (el) {
  new bootstrap.Tooltip(el);
});
// "look up in Oracle": load the fragment into the dialog; "use as UK columns" fills the field
document.addEventListener("click", function (e) {
  var look = e.target.closest("[data-oracle-lookup]");
  if (look) {
    var input = document.getElementById(look.getAttribute("data-oracle-lookup"));
    var body = document.getElementById("oracle-modal-body");
    body.textContent = body.getAttribute("data-loading");
    bootstrap.Modal.getOrCreateInstance(document.getElementById("oracle-modal")).show();
    fetch("/oracle/meta?name=" + encodeURIComponent(input.value.trim()), { credentials: "same-origin" })
      .then(function (r) { return r.text(); })
      .then(function (html) { body.innerHTML = html; })
      .catch(function (err) { body.textContent = String(err); });
    return;
  }
  var fill = e.target.closest("[data-fill-uk]");
  if (fill) {
    var uk = document.getElementById("opt-uk_cols");
    if (uk) uk.value = fill.getAttribute("data-fill-uk");
    bootstrap.Modal.getOrCreateInstance(document.getElementById("oracle-modal")).hide();
    if (uk) uk.focus();
  }
});
// JSON import: read the chosen file into the text box (nothing is sent until "Preview")
document.addEventListener("change", function (e) {
  var target = e.target.getAttribute && e.target.getAttribute("data-json-file");
  if (!target || !e.target.files || !e.target.files[0]) return;
  var reader = new FileReader();
  reader.onload = function () { document.getElementById(target).value = String(reader.result); };
  reader.readAsText(e.target.files[0]);
});
// a confirm on one button of a form with several (approve vs reject / withdraw)
document.addEventListener("click", function (e) {
  var b = e.target.closest("[data-confirm-click]");
  if (b && !window.confirm(b.getAttribute("data-confirm-click"))) e.preventDefault();
});
// Page tour: the header button walks through this page's elements that carry
// data-tour="<order>" data-tour-text="<what it does>", one step at a time. Elements that are
// hidden (no permission, small screen) are skipped; for repeated rows the first one is shown.
(function () {
  var start = document.querySelector("[data-tour-start]");
  if (!start) return;
  function steps() {
    var seen = {}, list = [];
    document.querySelectorAll("[data-tour]").forEach(function (el) {
      var n = el.getAttribute("data-tour");
      if (seen[n] || !el.getClientRects().length) return;
      seen[n] = true;
      list.push(el);
    });
    return list.sort(function (a, b) { return a.getAttribute("data-tour") - b.getAttribute("data-tour"); });
  }
  if (!steps().length) return;
  start.hidden = false;

  var ui = null, list = [], i = 0;
  function el(tag, cls, parent) { var e = document.createElement(tag); e.className = cls; parent.appendChild(e); return e; }
  function place() {
    if (!ui) return;
    var r = list[i].getBoundingClientRect(), pad = 6;
    var ring = ui.ring.style;
    ring.top = (r.top - pad) + "px"; ring.left = (r.left - pad) + "px";
    ring.width = (r.width + pad * 2) + "px"; ring.height = (r.height + pad * 2) + "px";
    var pop = ui.pop, ph = pop.offsetHeight, pw = pop.offsetWidth, gap = 14;
    var top = r.bottom + pad + gap;
    if (top + ph > window.innerHeight - 8) top = Math.max(8, r.top - pad - gap - ph);
    var left = Math.min(Math.max(8, r.left), window.innerWidth - pw - 8);
    pop.style.top = top + "px"; pop.style.left = left + "px";
  }
  function go(n) {
    if (n < 0) return;
    if (n >= list.length) return close();
    i = n;
    list[i].scrollIntoView({ block: "center", behavior: "smooth" });
    ui.text.textContent = list[i].getAttribute("data-tour-text");
    ui.count.textContent = (i + 1) + " / " + list.length;
    ui.prev.disabled = i === 0;
    ui.next.textContent = start.getAttribute(i === list.length - 1 ? "data-done" : "data-next");
    place();
    setTimeout(place, 350);
    ui.next.focus();
  }
  function key(e) {
    if (e.key === "Escape") close();
    else if (e.key === "ArrowRight") go(i + 1);
    else if (e.key === "ArrowLeft") go(i - 1);
  }
  function close() {
    if (!ui) return;
    ui.root.remove();
    ui = null;
    document.removeEventListener("keydown", key);
    window.removeEventListener("resize", place);
    window.removeEventListener("scroll", place, true);
    start.focus();
  }
  start.addEventListener("click", function () {
    if (ui) return;
    list = steps();
    var root = el("div", "cc-tour", document.body);
    el("div", "cc-tour-block", root);
    var ring = el("div", "cc-tour-ring", root);
    var pop = el("div", "cc-tour-pop", root);
    pop.setAttribute("role", "dialog");
    pop.setAttribute("aria-label", start.textContent.trim());
    var x = el("button", "btn-close cc-tour-x", pop);
    x.type = "button";
    x.setAttribute("aria-label", start.getAttribute("data-close"));
    x.title = start.getAttribute("data-close");
    var text = el("p", "cc-tour-text", pop);
    text.setAttribute("aria-live", "polite");
    var foot = el("div", "cc-tour-foot", pop);
    var count = el("span", "cc-tour-count", foot);
    var prev = el("button", "btn btn-sm btn-outline-secondary", foot);
    prev.type = "button";
    prev.textContent = start.getAttribute("data-prev");
    var next = el("button", "btn btn-sm btn-primary", foot);
    next.type = "button";
    ui = { root: root, ring: ring, pop: pop, text: text, count: count, prev: prev, next: next };
    x.addEventListener("click", close);
    prev.addEventListener("click", function () { go(i - 1); });
    next.addEventListener("click", function () { go(i + 1); });
    document.addEventListener("keydown", key);
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, true);
    go(0);
  });
})();
