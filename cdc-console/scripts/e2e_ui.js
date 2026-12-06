// Browser check of the page rules (AGENTS.md "cdc-console page design"), against a running server
// on 127.0.0.1:18080 with the users of e2e.sh (editor1, approver1). Needs playwright-core and Chrome:
//   NODE_PATH=<dir>/node_modules node scripts/e2e_ui.js
// It adds one table (UI.T<random>) through the pages, like a person would.
// Fails if the browser's own confirm/alert ever shows, or if a sub-page replaces the page.
const { chromium } = require("playwright-core");
const U = process.env.U || "http://127.0.0.1:18080";
let pass = 0, failn = 0;
function ok(name, got, want) {
  if (JSON.stringify(got) === JSON.stringify(want)) { pass++; console.log("ok   " + name); }
  else { failn++; console.log(`FAIL ${name}: got [${got}] want [${want}]`); }
}

(async () => {
  const browser = await chromium.launch({ channel: "chrome" });
  const native = [], errors = [];
  async function login(user) {
    const c = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: "zh-TW" });
    const p = await c.newPage();
    p.on("dialog", (d) => { native.push(`${user}: ${d.type()} ${d.message()}`); d.dismiss(); });
    p.on("pageerror", (e) => errors.push(String(e)));
    await p.goto(U + "/login");
    await p.fill("input[name=user]", user);
    await p.fill("input[name=password]", `pass-${user}-123456`);
    await Promise.all([p.waitForURL(U + "/"), p.press("input[name=password]", "Enter")]);
    return p;
  }
  const dialog = ".cc-dialog-page[open]";
  const confirmBox = ".cc-dialog-confirm[open]";
  const title = (p) => p.textContent(".cc-dlg-title");
  async function closeDialog(p) {
    await Promise.all([p.waitForEvent("load"), p.click(`${dialog} .cc-dlg-head .btn-close`)]);
  }

  const name = "UI.T" + Math.floor(Math.random() * 1e6);
  const ed = await login("editor1");

  // new table: the form opens over the list, the result too
  await ed.click('a[href="/new"]');
  await ed.waitForSelector(`${dialog} #name`);
  ok("new: form in a dialog, page stays", ed.url(), U + "/");
  await ed.fill(`${dialog} #name`, name);
  await ed.fill(`${dialog} #opt-uk_cols`, "ID");
  await ed.fill(`${dialog} #opt-retention_days`, "30");
  await ed.click(`${dialog} button.btn-primary.px-4`);
  await ed.waitForSelector(`${dialog} .cc-req-line`);
  ok("new: request shown in the dialog", [ed.url(), (await title(ed)).startsWith("變更申請 #")], [U + "/", true]);
  await closeDialog(ed);

  // approver: review in a dialog, approve through our confirm
  const ap = await login("approver1");
  await ap.goto(U + "/requests");
  await ap.click("a.btn-primary[data-modal]");
  await ap.waitForSelector(`${dialog} #req-approve`);
  ok("review: request in a dialog", ap.url(), U + "/requests");
  await ap.click(`${dialog} #req-approve`);
  await ap.waitForSelector(confirmBox);
  ok("approve: our confirm, not the browser's", await ap.isVisible(`${confirmBox} [data-confirm-ok]`), true);
  await ap.click(`${confirmBox} [data-confirm-ok]`);
  await ap.waitForSelector(`${dialog} .alert-success`);
  ok("approve: applied, still in the dialog", ap.url(), U + "/requests");
  await closeDialog(ap);

  // editor: edit and history open over the list; back returns
  await ed.goto(U + "/");
  const row = `tr:has(td.cc-name:text-is("${name}"))`;
  await ed.click(`${row} a[href^="/table?"]`);
  await ed.waitForSelector(`${dialog} #opt-uk_cols`);
  ok("edit: in a dialog, page stays", [ed.url(), await title(ed)], [U + "/", name]);
  await ed.click(`${dialog} .cc-dlg-actions a[href^="/table/history"]`);
  await ed.waitForSelector(`${dialog} .cc-history`);
  ok("history from edit: same dialog, back button", [(await title(ed)).startsWith("變更歷史"), await ed.isVisible(`${dialog} .cc-dlg-back`)], [true, true]);
  await ed.click(`${dialog} .cc-dlg-back`);
  await ed.waitForSelector(`${dialog} #opt-uk_cols`);
  ok("back: edit again", await title(ed), name);
  await ed.click(`${dialog} a.btn-outline-secondary[href="/"]`);
  ok("cancel closes the dialog", await ed.isVisible(dialog), false);

  // restore asks with our confirm; cancel sends nothing
  await ed.click(`${row} a[href^="/table/history"]`);
  await ed.waitForSelector(`${dialog} .cc-history`);
  await ed.click(`${dialog} form[action="/restore"] button`);
  await ed.waitForSelector(confirmBox);
  ok("restore: our confirm", await ed.isVisible(confirmBox), true);
  await ed.click(`${confirmBox} button[value=cancel]`);
  ok("restore: cancel closes only the question", [await ed.isVisible(confirmBox), await ed.isVisible(`${dialog} .cc-history`)], [false, true]);
  await ed.keyboard.press("Escape");

  // disable from the list: our confirm, then the request in a dialog
  await ed.click(`${row} form[action="/toggle"] button`);
  await ed.waitForSelector(confirmBox);
  await ed.click(`${confirmBox} button[value=cancel]`);
  ok("disable: cancel sends nothing", [await ed.isVisible(confirmBox), await ed.isVisible(dialog)], [false, false]);
  await ed.click(`${row} form[action="/toggle"] button`);
  await ed.click(`${confirmBox} [data-confirm-ok]`);
  await ed.waitForSelector(`${dialog} .cc-req-line`);
  ok("disable: request in a dialog, page stays", ed.url(), U + "/");
  await closeDialog(ed);

  // the page tour runs inside a dialog too
  await ed.click(`${row} a[href^="/table?"]`);
  await ed.waitForSelector(`${dialog} #opt-uk_cols`);
  await ed.click(`${dialog} .cc-dlg-tour`);
  ok("tour inside the dialog", await ed.isVisible(`${dialog} .cc-tour-pop`), true);
  await ed.keyboard.press("Escape");
  ok("Esc ends the tour, dialog stays", [await ed.isVisible(".cc-tour-pop"), await ed.isVisible(dialog)], [false, true]);

  ok("the browser's own confirm/alert never showed", native, []);
  ok("no script errors", errors, []);
  await browser.close();
  console.log(`== ${pass} passed, ${failn} failed`);
  process.exit(failn ? 1 : 0);
})().catch((e) => { console.log("FAIL " + e.message); console.log(`== ${pass} passed, ${failn + 1} failed`); process.exit(1); });
