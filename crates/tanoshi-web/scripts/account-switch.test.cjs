// Build first: cd crates/tanoshi-web && dx bundle --web --release -p tanoshi-web --profile wasm-release --debug-symbols false
// Run: node --test crates/tanoshi-web/scripts/account-switch.test.cjs
// Optional: TANOSHI_WEB_DIST=/path/to/dist/public CHROMIUM=/path/to/chromium
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const { after, before, beforeEach, test } = require("node:test");

const dist = path.resolve(process.env.TANOSHI_WEB_DIST || path.join(__dirname, "../dist/public"));
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const tokenOf = (id, key = "", account_id = id) => ["header", Buffer.from(JSON.stringify({ sub: id, key, account_id, exp: 1 })).toString("base64url"), "signature"].join(".");
const userOf = (token) => token ? JSON.parse(Buffer.from(token.split(".")[1], "base64url")).sub : null;
const accounts = { alice: 1, bob: 2 };
const sources = [1, 2].map((id) => ({ id, name: `Source ${id}`, version: "test", icon: "" }));

// Every source lists the same manga, which only Alice has in her library.
let requests, categories, failCategories, ended, offline;
const manga = (userId, title) => [{ id: 7, path: "/manga/7", title, coverUrl: "", isFavorite: userId === 1 }];

function resolve(operation, variables, userId) {
  switch (operation) {
    case "ChangeUserPassword": return { changePassword: tokenOf(userId, "new password") };
    case "UserLogin": return { login: tokenOf(accounts[variables.login.username]) };
    case "FetchServerStatus": return { serverStatus: { activated: true, version: "test", loggedin: userId !== null, isAdmin: userId === 1 } };
    case "FetchMe": return { me: { id: userId, username: "me", isAdmin: userId === 1, telegramChatId: null, pushoverUserKey: null,
      gotifyToken: null, myanimelistStatus: false, anilistStatus: false } };
    case "FetchCategories": return failCategories ? null : { getCategories: [{ id: null, name: "Default", count: 0 }, ...categories[userId]] };
    case "FetchCategoryDetail": {
      const category = categories[userId].find(({ id }) => id === variables.id);
      return category ? { getCategory: category } : null;
    }
    case "BrowseFavorites": return { library: variables.categoryId === null ? [{ id: 7, source: { id: 1 }, title: "Migrate me",
      path: "/manga/7", coverUrl: "", lastReadAt: null, unreadChapterCount: 0 }] : [] };
    case "FetchSources": return { installedSources: sources };
    case "GetPopularManga": return { source: { name: `Source ${variables.sourceId}` }, getPopularManga: manga(userId, "Popular") };
    case "BrowseSource": return { source: { name: `Source ${variables.sourceId}` }, browseSource: manga(userId, `Found ${variables.query}`) };
    default: return null;
  }
}

const server = http.createServer((request, response) => {
  const { pathname } = new URL(request.url, "http://fixture");
  if (pathname === "/graphql") {
    let body = "";
    request.on("data", (chunk) => { body += chunk; });
    request.on("end", () => {
      if (offline) return request.destroy();
      const { operationName, variables } = JSON.parse(body);
      const userId = ended ? null : userOf(request.headers.authorization?.replace("Bearer ", ""));
      requests.push({ operationName, variables, userId });
      const data = resolve(operationName, variables, userId);
      response.writeHead(200, { "Content-Type": "application/json", "Cache-Control": "no-store" });
      response.end(JSON.stringify(data ? { data } : { data: null, errors: [{ message: `${operationName} failed` }] }));
    });
    return;
  }
  let file = path.join(dist, pathname);
  if (!fs.existsSync(file) || !fs.statSync(file).isFile()) file = path.join(dist, "index.html");
  const mime = { ".js": "text/javascript", ".wasm": "application/wasm", ".html": "text/html", ".css": "text/css", ".png": "image/png" };
  response.writeHead(200, { "Content-Type": mime[path.extname(file)] || "application/octet-stream", "Cache-Control": "no-store" });
  fs.createReadStream(file).pipe(response);
});

let origin, browser, profile;
let sequence = 0;
const pending = new Map();
const call = (method, params = {}, sessionId) => new Promise((resolve, reject) => {
  const id = ++sequence;
  pending.set(id, { resolve, reject });
  browser.stdio[3].write(`${JSON.stringify({ id, method, params, sessionId })}\0`);
});

before(async () => {
  assert.ok(fs.existsSync(path.join(dist, "index.html")), "build tanoshi-web before running this test");
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  origin = `http://127.0.0.1:${server.address().port}`;
  profile = fs.mkdtempSync(path.join(os.tmpdir(), "tanoshi-account-switch-test-"));
  browser = spawn(process.env.CHROMIUM || "chromium", [
    "--headless", "--disable-gpu", "--no-first-run", "--remote-debugging-pipe", `--user-data-dir=${profile}`,
  ], { stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"] });
  let buffer = "";
  browser.stdio[4].on("data", (chunk) => {
    buffer += chunk;
    let end;
    while ((end = buffer.indexOf("\0")) >= 0) {
      const { id, error, result } = JSON.parse(buffer.slice(0, end));
      buffer = buffer.slice(end + 1);
      const waiting = pending.get(id);
      pending.delete(id);
      if (error) waiting?.reject(Error(JSON.stringify(error)));
      else waiting?.resolve(result);
    }
  });
});

after(async () => {
  if (browser?.exitCode === null) {
    const exited = new Promise((resolve) => browser.once("exit", resolve));
    browser.kill();
    await exited;
  }
  server.closeAllConnections();
  server.close();
  fs.rmSync(profile, { recursive: true, force: true });
});

beforeEach(() => {
  requests = [];
  categories = { 1: [{ id: 11, name: "Alice's", count: 0 }], 2: [{ id: 22, name: "Bob's", count: 0 }] };
  failCategories = ended = offline = false;
});

/** A browser of its own for each test. Its tabs share local storage. */
async function openBrowser(t) {
  const { browserContextId } = await call("Target.createBrowserContext");
  t.after(() => call("Target.disposeBrowserContext", { browserContextId }));
  return async () => {
    const { targetId } = await call("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await call("Target.attachToTarget", { targetId, flatten: true });
    await call("Page.enable", {}, sessionId);
    return new Tab(sessionId);
  };
}

class Tab {
  constructor(sessionId) { this.sessionId = sessionId; }

  async evaluate(expression) {
    const result = await call("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true }, this.sessionId);
    if (result.exceptionDetails) throw Error(JSON.stringify(result.exceptionDetails));
    return result.result.value;
  }

  async until(condition) {
    for (let i = 0; i < 100; i++) {
      if (await this.evaluate(condition).catch(() => false)) return;
      await delay(50);
    }
    throw Error(`timed out waiting for ${condition}: ${await this.evaluate("location.href + ' ' + document.body.innerText")}`);
  }

  open(url) { return call("Page.navigate", { url: origin + url }, this.sessionId); }

  /** Runs `script` before the app on every page opened from now on. */
  refuse(script) { return call("Page.addScriptToEvaluateOnNewDocument", { source: script }, this.sessionId); }

  /** Follows these links without loading the app again. */
  async follow(...links) {
    for (const href of links) {
      const link = `document.querySelector('a[href="${href}"]')`;
      await this.until(`!!${link}`);
      await this.evaluate(`${link}.click()`);
      await this.until(`location.pathname === '${href}'`);
    }
  }

  async back() {
    const left = await this.evaluate("location.pathname");
    await this.evaluate("history.back()");
    await this.until(`location.pathname !== '${left}'`);
  }

  /** Once the app stays on one page. */
  async settledPath() {
    await this.until("!!document.querySelector('.topbar') && location.pathname !== '/'");
    await delay(300);
    return this.evaluate("location.pathname");
  }

  async click(text) {
    const button = `[...document.querySelectorAll('button')].find((button) => button.textContent.trim() === ${JSON.stringify(text)})`;
    await this.until(`!!${button}`);
    await this.evaluate(`${button}.click()`);
  }

  async type(selector, value) {
    await this.until(`!!document.querySelector(${JSON.stringify(selector)})`);
    await this.evaluate(`{
      const input = document.querySelector(${JSON.stringify(selector)});
      input.value = ${JSON.stringify(value)};
      input.dispatchEvent(new Event('input', { bubbles: true }));
    }`);
  }

  /** Signs in on the login page, which opens the home page. */
  async signIn(username) {
    if (await this.evaluate("location.pathname") !== "/login") await this.open("/login");
    await this.type("input[placeholder=Username]", username);
    await this.type("input[placeholder=Password]", "password");
    await this.click("Login");
    await this.until("location.pathname !== '/login'");
  }

  async signOut() {
    await this.open("/settings/user");
    await this.until("!!document.querySelector('.uninstall-btn')");
    await this.evaluate("document.querySelector('.uninstall-btn').click()");
    await this.until("location.pathname === '/login'");
  }

  /** Whether the only cover of the page shows that it is in the library. */
  async coverIsFavorite() {
    await this.until("document.querySelectorAll('.manga-cover').length === 1");
    return this.evaluate("document.querySelector('.manga-cover').classList.contains('favorite')");
  }

  async pickHome(category) {
    await this.open("/settings/library");
    await this.until(`!!document.querySelector('option[value="${category}"]')`);
    const before = await this.evaluate("JSON.stringify(localStorage)");
    await this.evaluate(`{
      const select = document.querySelector('select');
      select.value = '${category}';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    }`);
    await this.until(`JSON.stringify(localStorage) !== ${JSON.stringify(before)}`);
  }

  stored() { return this.evaluate("JSON.stringify({ ...localStorage, ...sessionStorage })"); }
}

const listed = () => requests.filter(({ operationName }) => operationName === "GetPopularManga").length;

test("each account opens its own home category", async (t) => {
  const tab = await (await openBrowser(t))();
  await tab.signIn("alice");
  assert.equal(await tab.settledPath(), "/libraries");
  await tab.pickHome("11");
  await tab.open("/");
  assert.equal(await tab.settledPath(), "/library/11");

  await tab.signOut();
  await tab.signIn("bob");
  assert.equal(await tab.settledPath(), "/libraries");
  // The built-in category's choice would fit any account.
  await tab.pickHome("default");
  await tab.open("/");
  assert.equal(await tab.settledPath(), "/library");

  await tab.signOut();
  await tab.signIn("alice");
  assert.equal(await tab.settledPath(), "/library/11");
});

test("the category list opens instead of a home category that is gone", async (t) => {
  const tab = await (await openBrowser(t))();
  await tab.signIn("alice");
  await tab.pickHome("11");

  failCategories = true;
  await tab.open("/");
  assert.equal(await tab.settledPath(), "/library/11");

  failCategories = false;
  categories[1] = [{ id: 12, name: "New", count: 0 }];
  requests = [];
  await tab.open("/");
  assert.equal(await tab.settledPath(), "/libraries");
  // One for the check, which the startup fetches early, and one for the list.
  assert.equal(requests.filter(({ operationName }) => operationName === "FetchCategories").length, 2);
});

test("a kept catalogue only opens for the account it was made for", async (t) => {
  const tab = await (await openBrowser(t))();
  await tab.signIn("alice");
  await tab.open("/catalogue/1");
  assert.equal(await tab.coverIsFavorite(), true);
  await tab.until("!!localStorage.getItem('catalogue')");
  await tab.open("/catalogue/1");
  assert.equal(await tab.coverIsFavorite(), true);
  assert.equal(listed(), 1, "the kept page is shown again");

  // Signing in over another session leaves the page behind.
  await tab.evaluate(`localStorage.setItem('token', '${tokenOf(2)}')`);
  await tab.open("/catalogue/1");
  assert.equal(await tab.coverIsFavorite(), false);
  assert.equal(listed(), 2);

  // Nothing is left once the session ends, even without signing out.
  assert.notEqual(await tab.evaluate("localStorage.getItem('catalogue')"), null);
  ended = true;
  await tab.open("/updates");
  await tab.until("location.pathname === '/login' && localStorage.getItem('catalogue') === null");
});

test("a global search only opens for the account that searched", async (t) => {
  const tab = await (await openBrowser(t))();
  await tab.signIn("alice");
  await tab.open("/catalogue");
  await tab.until("document.querySelectorAll('.source-item').length === 2");
  await tab.evaluate("document.querySelector('#search').click()");
  await tab.type(".topbar input", "private words");
  await tab.evaluate("document.querySelector('.topbar input').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))");
  await tab.until("sessionStorage.getItem('catalogue_list')?.includes('Found private words')");
  await tab.open("/catalogue");
  await tab.until("document.body.innerText.includes('Found private words')");

  await tab.evaluate(`localStorage.setItem('token', '${tokenOf(2)}')`);
  await tab.open("/catalogue");
  await tab.until("document.querySelectorAll('.source-item').length === 2");
  assert.doesNotMatch(await tab.evaluate("document.body.innerText"), /private words/);

  // SQLite can give the same row id to a new account.
  await tab.evaluate(`localStorage.setItem('token', '${tokenOf(1, "replacement", 42)}')`);
  await tab.open("/catalogue");
  await tab.until("document.querySelectorAll('.source-item').length === 2");
  assert.doesNotMatch(await tab.evaluate("document.body.innerText"), /private words/);

  // Nothing saved over it, so it is still hers until she signs out.
  await tab.evaluate(`localStorage.setItem('token', '${tokenOf(1)}')`);
  await tab.open("/catalogue");
  await tab.until("document.body.innerText.includes('Found private words')");
  // Also when the server can't confirm it.
  await tab.open("/settings/user");
  await tab.until("!!document.querySelector('.uninstall-btn')");
  offline = true;
  await tab.evaluate("document.querySelector('.uninstall-btn').click()");
  await tab.until("location.pathname === '/login'");
  assert.doesNotMatch(await tab.stored(), /private words/);
  await tab.evaluate("history.back()");
  await delay(300);
  assert.equal(await tab.evaluate("location.pathname"), "/login");
  assert.equal(await tab.evaluate("!!document.querySelector('.uninstall-btn')"), false);
});

test("other tabs forget the previous account too", async (t) => {
  const openTab = await openBrowser(t);
  const [first, second] = [await openTab(), await openTab()];
  await first.signIn("alice");
  await second.open("/catalogue/1");
  assert.equal(await second.coverIsFavorite(), true);
  await second.until("!!localStorage.getItem('catalogue')");
  await second.evaluate("sessionStorage.setItem('catalogue_list', 'left by Alice')");

  await first.signOut();
  await second.until("location.pathname === '/login'");
  await first.signIn("bob");
  await delay(300);
  assert.doesNotMatch(await second.stored(), /left by Alice|"catalogue"/);

  await second.open("/catalogue/1");
  assert.equal(await second.coverIsFavorite(), false);
  // Signing in as someone else without signing out first.
  await first.signIn("alice");
  await second.until("document.querySelector('.manga-cover.favorite') !== null");
});

test("a double click changes the password once", async (t) => {
  const tab = await (await openBrowser(t))();
  await tab.signIn("alice");
  await tab.open("/settings/user");
  for (const field of ["Current", "New", "Confirm"]) await tab.type(`input[placeholder="${field} Password"]`, "new password");
  const submit = "document.querySelector('input[type=submit]')";
  await tab.until(`!${submit}.disabled`);
  await tab.evaluate(`${submit}.click(); ${submit}.click()`);
  await tab.until(`localStorage.getItem('token') === '${tokenOf(1, "new password")}' && !${submit}.disabled`);
  assert.equal(requests.filter(({ operationName }) => operationName === "ChangeUserPassword").length, 1);
});

test("changing the session of the same account keeps its pages", async (t) => {
  const openTab = await openBrowser(t);
  const [first, second] = [await openTab(), await openTab()];
  await first.signIn("alice");
  await second.open("/catalogue/1");
  await second.until("!!localStorage.getItem('catalogue')");
  // Like a password change: a new token for the same user.
  await first.evaluate(`localStorage.setItem('token', '${tokenOf(1, 'new password')}')`);
  await delay(300);
  assert.equal(await second.coverIsFavorite(), true);
  assert.equal(listed(), 1);
});

test("a migration reaches the catalogue it opens and no other", async (t) => {
  const openTab = await openBrowser(t);
  const [first, second] = [await openTab(), await openTab()];
  const migrating = "document.body.innerText.includes('Migration mode')";
  await first.signIn("alice");
  await first.open("/settings/migrate");
  await first.click("Migrate");
  await first.click("Select");
  await first.until(`location.pathname === '/catalogue/2' && ${migrating}`);
  assert.match(await first.evaluate("document.body.innerText"), /Migrate me/);

  // Nor does one that an older version left in the browser.
  await first.evaluate(`localStorage.setItem('migration:state', JSON.stringify({
    from_manga_id: 7, from_source_id: 1, from_title: 'Migrate me', to_source_id: 2 }))`);
  await second.open("/catalogue/2");
  await second.coverIsFavorite();
  assert.equal(await second.evaluate(migrating), false);

  await first.signOut();
  await first.signIn("bob");
  await first.open("/catalogue/2");
  await first.coverIsFavorite();
  assert.equal(await first.evaluate(migrating), false);
});

// What the browser refuses: all access, writing (it is full) or deleting.
const blocked = `for (const name of ["localStorage", "sessionStorage"])
  Object.defineProperty(window, name, { get() { throw new DOMException("denied", "SecurityError"); } });`;
const full = `Storage.prototype.setItem = () => { throw new DOMException("full", "QuotaExceededError"); };`;
const undeletable = `Storage.prototype.removeItem = () => { throw new DOMException("denied", "SecurityError"); };`;
const text = "document.body.innerText";
const onlyThisPage = `${text}.includes("can't save your sign-in")`;
const leftBehind = `${text}.includes("only signed out on this page")`;

test("the app works while the browser blocks its storage", async (t) => {
  const tab = await (await openBrowser(t))();
  await tab.refuse(blocked);
  await tab.signIn("alice");
  await tab.until(onlyThisPage);
  assert.equal(await tab.settledPath(), "/libraries");
  assert.equal(requests.at(-1).userId, 1);

  // Settings hold until the page closes.
  await tab.follow("/settings", "/settings/appearance");
  await tab.click("Dark");
  await tab.until("document.body.classList.contains('dark')");
  await tab.back();
  await tab.follow("/settings/user");
  await tab.back();
  await tab.follow("/settings/appearance");
  assert.equal(await tab.evaluate("document.body.classList.contains('dark')"), true);

  await tab.back();
  await tab.follow("/catalogue");
  await tab.until("document.querySelectorAll('.source-item').length === 2");
  await tab.follow("/settings", "/settings/user");
  await tab.evaluate("document.querySelector('.uninstall-btn').click()");
  await tab.until("location.pathname === '/login'");
  await delay(300);
  assert.equal(requests.at(-1).userId, null);
  assert.equal(await tab.evaluate(leftBehind), false, "nothing was stored");
});

test("a sign-in that can't be saved replaces the previous one", async (t) => {
  const openTab = await openBrowser(t);
  const [first, second] = [await openTab(), await openTab()];
  await second.signIn("bob");
  await first.refuse(full);
  await first.signIn("alice");
  await first.until(onlyThisPage);
  await first.settledPath();
  assert.equal(requests.at(-1).userId, 1);
  // Bob's session is gone, instead of returning when the page is reloaded.
  await second.until("location.pathname === '/login'");
  assert.equal(await first.evaluate("localStorage.getItem('token')"), null);

  // A later sign-in in another tab counts for this one too.
  await second.signIn("bob");
  await delay(300);
  await first.follow("/catalogue");
  await first.until("document.querySelectorAll('.source-item').length === 2");
  assert.equal(requests.at(-1).userId, 2);
});

test("signing out says when the browser keeps the session", async (t) => {
  const tab = await (await openBrowser(t))();
  await tab.refuse(undeletable);
  await tab.signIn("alice");
  assert.equal(await tab.evaluate(onlyThisPage), false);
  await tab.signOut();
  await tab.until(leftBehind);
  await delay(300);
  assert.equal(requests.at(-1).userId, null);
  await tab.signIn("bob");
  await tab.settledPath();
  assert.equal(requests.at(-1).userId, 2);

  // Once deleting works again, so does signing out.
  const other = await (await openBrowser(t))();
  await other.signIn("alice");
  await other.signOut();
  await delay(300);
  assert.equal(await other.evaluate(leftBehind), false);
});
