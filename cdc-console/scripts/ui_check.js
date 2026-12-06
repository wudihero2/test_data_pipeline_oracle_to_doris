// Browser check of Doris Loader with Playwright: language switching on every page, sign-in time
// for each role, versioned stylesheets, no console errors. Same accounts as scripts/e2e.sh.
//   npm i playwright-core   (in a scratch directory; uses the installed Google Chrome)
//   NODE_PATH=<scratch>/node_modules node scripts/ui_check.js
// Writes zh_list.png / en_list.png into the current directory.
const { chromium } = require('playwright-core');
const U = 'http://127.0.0.1:18080';
(async () => {
  const browser = await chromium.launch({ channel: 'chrome' });
  const problems = [];
  const report = (ok, what) => { console.log((ok ? 'ok   ' : 'FAIL ') + what); if (!ok) problems.push(what); };
  for (const [user, role] of [['admin1', 'admin'], ['editor1', 'editor'], ['viewer1', 'viewer']]) {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 860 }, locale: 'zh-TW' });
    const page = await ctx.newPage();
    page.on('console', m => { if (['error', 'warning'].includes(m.type()) && !/status of 400/.test(m.text())) problems.push(`${user} console: ${m.text()}`); });
    // a failed save answers 400 with the form on purpose
    page.on('response', r => { if (r.status() >= 400 && !r.url().endsWith('/save')) problems.push(`${user} HTTP ${r.status()} ${r.url()}`); });
    await page.goto(U + '/login');
    // stylesheet URLs carry the content hash, and the switcher is styled
    const css = await page.$$eval('link[rel=stylesheet]', ls => ls.map(l => l.getAttribute('href')));
    report(css.every(h => /\?v=[0-9a-f]{12}$/.test(h)), `${user}: stylesheet URLs versioned ${css.join(' ')}`);
    const disp = await page.$eval('.cc-login-lang', e => getComputedStyle(e).display);
    // absolutely positioned, so inline-flex computes as flex
    report(disp === 'flex' || disp === 'inline-flex', `${user}: language switcher styled (display=${disp})`);
    // switch to English on the login page, then sign in
    await page.click('.cc-login-lang >> text=English');
    report(await page.textContent('h2') === 'Sign in', `${user}: login page switched to English`);
    await page.fill('#user', user); await page.fill('#password', `pass-${user}-123456`);
    const t0 = Date.now();
    await Promise.all([page.waitForURL(U + '/'), page.click('button.btn-primary')]);
    const ms = Date.now() - t0;
    report(ms < 1000, `${user}: sign-in + first page ${ms} ms`);
    report((await page.textContent('.cc-nav-link.active')).trim() === 'Sync tables', `${user}: list in English after sign-in`);
    // switch language on each page and check we stay on it
    // a table that exists (any: the first in the list)
    const first = await page.$eval('a[href^="/table?name="]', a => a.getAttribute('href')).catch(() => null);
    const existing = first ? decodeURIComponent(first.split('name=')[1]) : null;
    const pages = ['/', '/account'].concat(first ? [first] : [], role === 'viewer' ? [] : ['/new']);
    for (const path of pages) {
      for (const [label, lang] of [['中文', 'zh-Hant'], ['English', 'en']]) {
        await page.goto(U + path);
        await page.click(`.cc-lang-links >> text=${label}`);
        await page.waitForLoadState();
        const stay = page.url() === U + path;
        const htmlLang = await page.getAttribute('html', 'lang');
        report(stay && htmlLang === lang, `${user}: ${path} -> ${label}: url ${page.url().replace(U, '')}, lang ${htmlLang}`);
      }
    }
    // after a failed save the page URL is /save (POST only): switching must not break
    if (role !== 'viewer') {
      await page.goto(U + '/new');
      // an existing name: the server refuses it and shows the form again at /save
      await page.fill('#name', existing || 'ERP.ORDERS');
      await page.fill('#opt-uk_cols', 'ORDER_ID');
      await page.fill('#opt-retention_days', '30');
      await page.click('button:has-text("Send request")');
      await page.waitForLoadState();
      report(page.url() === U + '/save', `${user}: failed save shows the form at /save`);
      await page.click('.cc-lang-links >> text=中文');
      await page.waitForLoadState();
      report(page.url() === U + '/' && (await page.textContent('.cc-nav-link.active')).trim() === '同步表管理', `${user}: language switch after failed save -> ${page.url().replace(U, '')}`);
    }
    // time zone menu: stays on the page, and the shown time moves by the zone difference
    if (role === 'admin') {
      await page.goto(U + '/');
      const before = (await page.textContent('td.cc-updated')).trim();
      report((await page.inputValue('select.cc-tz')) === 'Asia/Taipei', `${user}: default display zone Asia/Taipei`);
      await Promise.all([page.waitForNavigation(), page.selectOption('select.cc-tz', 'UTC')]);
      const after = (await page.textContent('td.cc-updated')).trim();
      const hours = (Date.parse(before.replace(' ', 'T') + 'Z') - Date.parse(after.replace(' ', 'T') + 'Z')) / 3600e3;
      report(page.url() === U + '/' && hours === 8, `${user}: switch to UTC: ${before} -> ${after} (${hours} h)`);
      await Promise.all([page.waitForNavigation(), page.selectOption('select.cc-tz', 'Asia/Taipei')]);
    }
    if (user === 'editor1') {
      await page.goto(U + '/');
      await page.screenshot({ path: 'zh_list.png' });
      await page.click('.cc-lang-links >> text=English');
      await page.screenshot({ path: 'en_list.png' });
    }
    await ctx.close();
  }
  await browser.close();
  console.log(problems.length ? `\n${problems.length} problem(s):\n` + problems.join('\n') : '\nno problems');
})();
