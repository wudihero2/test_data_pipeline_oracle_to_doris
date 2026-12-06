// No inline scripts (the Content-Security-Policy forbids them): behaviour hangs off data- attributes.
//
// Page rules (AGENTS.md, checked by tests/ui_rules.rs and scripts/e2e_ui.js):
// - a button that does not go to another page of the sidebar opens in a dialog (data-modal);
// - questions use our own dialog (data-confirm / data-confirm-click), never the browser's confirm().
(function () {
  var L = document.body.dataset;
  // pages of the sidebar menu (and sign-in): links to them navigate, everything else opens in a dialog
  var NAV = ["/", "/requests", "/audit", "/account", "/login"];
  function path(u) { return new URL(u, location.href).pathname; }
  function isNav(u) { return NAV.indexOf(path(u)) >= 0; }
  function el(tag, cls, parent, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = text;
    if (parent) parent.appendChild(e);
    return e;
  }
  function button(cls, parent, text) { var b = el("button", cls, parent, text); b.type = "button"; return b; }
  function closeButton(parent, onClick) {
    var x = button("btn-close", parent);
    x.setAttribute("aria-label", L.close);
    x.title = L.close;
    x.addEventListener("click", onClick);
    return x;
  }
  function tooltips(root, container) {
    root.querySelectorAll('[data-bs-toggle="tooltip"]').forEach(function (t) {
      new bootstrap.Tooltip(t, container ? { container: container } : {});
    });
  }

  // ---------- our confirm dialog ----------
  function ask(message, danger) {
    return new Promise(function (resolve) {
      var d = el("dialog", "cc-dialog cc-dialog-confirm", document.body);
      d.setAttribute("aria-label", message);
      var f = el("form", "m-0", d);
      f.method = "dialog";
      el("p", "cc-confirm-text", f, message);
      var foot = el("div", "cc-confirm-foot", f);
      var no = el("button", "btn btn-outline-secondary", foot, L.cancel);
      no.value = "cancel";
      var ok = el("button", danger ? "btn btn-danger" : "btn btn-primary", foot, L.ok);
      ok.value = "ok";
      ok.setAttribute("data-confirm-ok", "");
      d.addEventListener("close", function () { resolve(d.returnValue === "ok"); d.remove(); });
      d.showModal();
      ok.focus();
    });
  }

  // ---------- the page dialog: sub-pages load here instead of replacing the page ----------
  var dlg = null, stack = [], dirty = false;
  function pageDialog() {
    if (dlg) return dlg;
    var d = el("dialog", "cc-dialog cc-dialog-page", document.body);
    var head = el("div", "cc-dlg-head", d);
    var back = button("btn btn-sm btn-outline-secondary cc-dlg-back", head, "← " + L.back);
    back.hidden = true;
    var title = el("h2", "cc-dlg-title", head);
    title.tabIndex = -1; // focus lands on the title, not on the first button
    var actions = el("div", "cc-dlg-actions", head);
    var tour = button("btn btn-sm btn-outline-secondary cc-dlg-tour", head, L.tourLabel);
    tour.hidden = true;
    closeButton(head, function () { d.close(); });
    var body = el("div", "cc-dlg-body", d);
    back.addEventListener("click", function () {
      if (stack.length > 1) { stack.pop(); load(stack[stack.length - 1], { replace: true }); }
    });
    tour.addEventListener("click", function () { startTour(body, d); });
    d.addEventListener("close", function () {
      body.replaceChildren();
      stack = [];
      if (dirty) location.reload();
    });
    dlg = { d: d, back: back, title: title, actions: actions, tour: tour, body: body };
    return dlg;
  }
  function load(url, opt) {
    opt = opt || {};
    var g = pageDialog();
    if (!g.d.open) {
      g.title.textContent = L.loading;
      g.actions.replaceChildren();
      g.body.replaceChildren();
      g.d.showModal();
    }
    g.body.setAttribute("aria-busy", "true");
    var init = { credentials: "same-origin", method: opt.method || "GET" };
    if (opt.body) init.body = opt.body;
    return fetch(url, init).then(function (r) {
      var type = r.headers.get("content-type") || "";
      if (isNav(r.url) || type.indexOf("text/html") < 0) { location.href = r.url; return; }
      return r.text().then(function (html) {
        var doc = new DOMParser().parseFromString(html, "text/html");
        var main = doc.querySelector(".cc-main");
        if (!main) { location.href = r.url; return; }
        g.title.textContent = doc.title.split(" ｜ ")[0];
        var acts = doc.querySelector(".cc-pagebar-actions");
        g.actions.replaceChildren.apply(g.actions, acts ? Array.prototype.slice.call(acts.childNodes) : []);
        g.body.replaceChildren.apply(g.body, Array.prototype.slice.call(main.childNodes));
        g.body.removeAttribute("aria-busy");
        g.body.scrollTop = 0;
        g.title.focus();
        if (opt.replace && stack.length) stack[stack.length - 1] = r.url; else stack.push(r.url);
        g.back.hidden = stack.length < 2;
        g.tour.hidden = !steps(g.body).length;
        tooltips(g.d, g.d);
      });
    }).catch(function () { location.href = url; });
  }
  function inDialog(node) { return !!(dlg && dlg.d.contains(node)); }

  // links: data-modal opens in the dialog; inside it, a link back to the page underneath just closes it
  document.addEventListener("click", function (e) {
    var a = e.target.closest("a[href]");
    if (!a || e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    if (a.hasAttribute("data-modal")) {
      e.preventDefault();
      if (!inDialog(a)) stack = [];
      load(a.href);
    } else if (inDialog(a) && isNav(a.href) && path(a.href) === location.pathname) {
      e.preventDefault();
      dlg.d.close();
    }
  });

  // forms: our confirm first; forms in the dialog (or marked data-modal) send without leaving the page
  function send(form, submitter) {
    var params = new URLSearchParams();
    new FormData(form).forEach(function (v, k) { if (typeof v === "string") params.append(k, v); });
    if (submitter && submitter.name) params.append(submitter.name, submitter.value);
    var post = (form.getAttribute("method") || "get").toLowerCase() === "post";
    var keep = inDialog(form);
    if (!keep) stack = [];
    form.querySelectorAll("button").forEach(function (b) { b.disabled = true; });
    if (!post) return load(form.action.split("?")[0] + "?" + params.toString(), { replace: false });
    dirty = true;
    return load(form.action, { method: "POST", body: params, replace: keep });
  }
  document.addEventListener("submit", function (e) {
    var form = e.target;
    if ((form.getAttribute("method") || "").toLowerCase() === "dialog") return;
    var sub = e.submitter;
    var ajax = inDialog(form) || form.hasAttribute("data-modal");
    var msg = (sub && sub.getAttribute("data-confirm-click")) || form.getAttribute("data-confirm");
    if (form._ccConfirmed) { form._ccConfirmed = false; msg = null; }
    if (!msg && !ajax) return;
    e.preventDefault();
    var go = function () {
      if (ajax) send(form, sub);
      else { form._ccConfirmed = true; form.requestSubmit(sub || undefined); }
    };
    if (!msg) return go();
    var danger = form.hasAttribute("data-danger") || !!(sub && sub.hasAttribute("data-danger"));
    ask(msg, danger).then(function (ok) { if (ok) go(); });
  });

  document.addEventListener("change", function (e) {
    if (e.target.hasAttribute("data-autosubmit")) e.target.form.submit();
  });
  tooltips(document);

  // "look up in Oracle": load the fragment into its dialog; "use as UK columns" fills the field
  document.addEventListener("click", function (e) {
    var look = e.target.closest("[data-oracle-lookup]");
    if (look) {
      var root = look.closest(".cc-dlg-body") || document;
      var input = root.querySelector("#" + look.getAttribute("data-oracle-lookup"));
      var box = root.querySelector("#oracle-modal");
      var body = box.querySelector("#oracle-modal-body");
      body.textContent = body.getAttribute("data-loading");
      box.showModal();
      fetch("/oracle/meta?name=" + encodeURIComponent(input.value.trim()), { credentials: "same-origin" })
        .then(function (r) { return r.text(); })
        .then(function (html) { body.innerHTML = html; })
        .catch(function (err) { body.textContent = String(err); });
      return;
    }
    var fill = e.target.closest("[data-fill-uk]");
    if (fill) {
      var dialog = fill.closest("dialog");
      var scope = (dialog && dialog.parentElement) || document;
      var uk = scope.querySelector("#opt-uk_cols");
      if (uk) uk.value = fill.getAttribute("data-fill-uk");
      if (dialog) dialog.close();
      if (uk) uk.focus();
    }
  });

  // JSON import: read the chosen file into the text box (nothing is sent until "Preview")
  document.addEventListener("change", function (e) {
    var target = e.target.getAttribute && e.target.getAttribute("data-json-file");
    if (!target || !e.target.files || !e.target.files[0]) return;
    var box = (e.target.form || document).querySelector("#" + target);
    var reader = new FileReader();
    reader.onload = function () { box.value = String(reader.result); };
    reader.readAsText(e.target.files[0]);
  });

  // ---------- page tour ----------
  // Walks through the elements under `root` that carry data-tour="<order>" data-tour-text="...",
  // one at a time. Hidden ones (no permission, small screen) are skipped; for repeated rows the
  // first one is shown. The overlay goes into `container` (the page, or the open dialog).
  function steps(root) {
    var seen = {}, list = [];
    root.querySelectorAll("[data-tour]").forEach(function (t) {
      var n = t.getAttribute("data-tour");
      if (seen[n] || !t.getClientRects().length || (t.closest("dialog") && !root.closest("dialog"))) return;
      seen[n] = true;
      list.push(t);
    });
    return list.sort(function (a, b) { return a.getAttribute("data-tour") - b.getAttribute("data-tour"); });
  }
  var tour = null;
  function startTour(root, container, from) {
    if (tour) return;
    var list = steps(root), i = 0;
    if (!list.length) return;
    var box = el("div", "cc-tour", container);
    el("div", "cc-tour-block", box);
    var ring = el("div", "cc-tour-ring", box);
    var pop = el("div", "cc-tour-pop", box);
    pop.setAttribute("role", "dialog");
    pop.setAttribute("aria-label", L.tourLabel);
    var x = closeButton(pop, close);
    x.classList.add("cc-tour-x");
    x.setAttribute("aria-label", L.tourClose);
    x.title = L.tourClose;
    var text = el("p", "cc-tour-text", pop);
    text.setAttribute("aria-live", "polite");
    var foot = el("div", "cc-tour-foot", pop);
    var count = el("span", "cc-tour-count", foot);
    var prev = button("btn btn-sm btn-outline-secondary", foot, L.tourPrev);
    var next = button("btn btn-sm btn-primary", foot);
    function place() {
      var r = list[i].getBoundingClientRect(), pad = 6, gap = 14;
      ring.style.top = (r.top - pad) + "px"; ring.style.left = (r.left - pad) + "px";
      ring.style.width = (r.width + pad * 2) + "px"; ring.style.height = (r.height + pad * 2) + "px";
      var ph = pop.offsetHeight, pw = pop.offsetWidth;
      var top = r.bottom + pad + gap;
      if (top + ph > window.innerHeight - 8) top = Math.max(8, r.top - pad - gap - ph);
      pop.style.top = top + "px";
      pop.style.left = Math.min(Math.max(8, r.left), window.innerWidth - pw - 8) + "px";
    }
    function go(n) {
      if (n < 0) return;
      if (n >= list.length) return close();
      i = n;
      list[i].scrollIntoView({ block: "center", behavior: "smooth" });
      text.textContent = list[i].getAttribute("data-tour-text");
      count.textContent = (i + 1) + " / " + list.length;
      prev.disabled = i === 0;
      next.textContent = i === list.length - 1 ? L.tourDone : L.tourNext;
      place();
      setTimeout(place, 350);
      next.focus();
    }
    function key(e) {
      if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); close(); }
      else if (e.key === "ArrowRight") go(i + 1);
      else if (e.key === "ArrowLeft") go(i - 1);
    }
    function close() {
      box.remove();
      tour = null;
      document.removeEventListener("keydown", key, true);
      window.removeEventListener("resize", place);
      window.removeEventListener("scroll", place, true);
      if (from) from.focus();
    }
    prev.addEventListener("click", function () { go(i - 1); });
    next.addEventListener("click", function () { go(i + 1); });
    document.addEventListener("keydown", key, true);
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, true);
    tour = { close: close };
    go(0);
  }
  var start = document.querySelector("[data-tour-start]");
  var shell = document.querySelector(".cc-shell");
  if (start && shell && steps(shell).length) {
    start.hidden = false;
    start.addEventListener("click", function () { startTour(shell, document.body, start); });
  }
})();
