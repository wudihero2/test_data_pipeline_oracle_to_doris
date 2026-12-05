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
