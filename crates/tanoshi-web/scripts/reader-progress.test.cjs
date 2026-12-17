// Build first: cd crates/tanoshi-web && dx bundle --web --release -p tanoshi-web --profile wasm-release --debug-symbols false
// Run: node --test crates/tanoshi-web/scripts/reader-progress.test.cjs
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
const tokenOf = (id) => ["header", Buffer.from(JSON.stringify({ sub: id, exp: 1 })).toString("base64url"), "signature"].join(".");
const [token, otherToken] = [tokenOf(1), tokenOf(2)];

// What the server saved for each chapter, the saves in the order they came in,
// and how it answers one: after a promise, or with an error.
let saved, saves, answer, orders, activate, waitForChapter;
// Whether the server fails to answer an operation.
let refuse;
let pageCount, pageHeight;
let session = 1_800_000_000_000_000;

const readProgress = (id) => saved[id] && { at: "2026-01-02T00:00:00", ...saved[id] };

async function resolve(operation, variables) {
  if (refuse?.(operation, variables)) return null;
  switch (operation) {
    case "FetchServerStatus": return { serverStatus: { activated: true, loggedin: true, isAdmin: true, version: "test" } };
    case "ReaderSession": return activate(++session);
    case "FetchChapter": {
      const id = variables.chapterId;
      const readerSession = ++session;
      await waitForChapter?.(id);
      return { readerSession, chapter: {
        title: `Chapter ${id}`, number: id, prev: id > 1 ? id - 1 : null, next: id < 3 ? id + 1 : null,
        source: { id: 1, url: "https://fixture.invalid" }, manga: { id: 1, title: "Manga" }, readProgress: readProgress(id),
        pages: Array.from({ length: pageCount }, (_, index) => `${id}-${index}.svg`),
      } };
    }
    case "FetchMangaDetail": return { manga: {
      id: 1, title: "Manga", author: [], genre: [], coverUrl: "cover.svg", description: "", status: "", isFavorite: true,
      link: "https://fixture.invalid", source: { id: 1, name: "Source", icon: "" }, trackers: [], nextChapter: null,
      chapters: [{ id: 1, title: "Opening", number: 1, scanlator: "", uploaded: "2026-01-01T00:00:00",
        readProgress: readProgress(1), downloadedPath: null, isRemoved: false, downloadStatus: null }],
    } };
    case "RefreshChapters": return { refreshChapters: true };
    case "UpdatePageReadAt": {
      const { chapterId, page, isComplete } = variables;
      saves.push([chapterId, page + 1, isComplete]);
      if (await answer?.(saves.length) === "error") return null;
      const { readerId, sequence } = variables;
      const prior = orders[chapterId];
      if (prior && (readerId < prior.readerId || (prior.readerId === readerId && prior.sequence >= sequence))) {
        saved[chapterId].isComplete ||= isComplete;
      } else {
        orders[chapterId] = { readerId, sequence };
        saved[chapterId] = { lastPage: page, isComplete: isComplete || !!saved[chapterId]?.isComplete };
      }
      return { updatePageReadAt: 1 };
    }
    default: return null;
  }
}

const server = http.createServer((request, response) => {
  const { pathname } = new URL(request.url, "http://fixture");
  if (pathname.startsWith("/image/")) {
    response.writeHead(200, { "Content-Type": "image/svg+xml" });
    return response.end(`<svg xmlns="http://www.w3.org/2000/svg" width="400" height="${pageHeight}"><rect width="400" height="${pageHeight}" fill="red"/></svg>`);
  }
  if (pathname === "/graphql") {
    let body = "";
    request.on("data", (chunk) => { body += chunk; });
    request.on("end", async () => {
      const { operationName, variables } = JSON.parse(body);
      const data = await resolve(operationName, variables);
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
  profile = fs.mkdtempSync(path.join(os.tmpdir(), "tanoshi-reader-progress-test-"));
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
  saved = {};
  orders = {};
  saves = [];
  answer = null;
  activate = async (readerSession) => {
    await delay(800); // The first turn is ready to save before activation finishes.
    return { readerSession };
  };
  waitForChapter = null;
  refuse = null;
  pageCount = 10;
  pageHeight = 800;
});

async function eventually(condition, what) {
  for (let i = 0; i < 100; i++) {
    if (await condition()) return;
    await delay(50);
  }
  throw Error(`timed out waiting for ${what ?? condition}, saves: ${JSON.stringify(saves)}`);
}

class Reader {
  /** Opens the manga's page. */
  static async open(t, mode) {
    const { browserContextId } = await call("Target.createBrowserContext");
    t.after(() => call("Target.disposeBrowserContext", { browserContextId }));
    const { targetId } = await call("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await call("Target.attachToTarget", { targetId, flatten: true });
    await call("Page.enable", {}, sessionId);
    await call("Page.addScriptToEvaluateOnNewDocument", { source: `if (location.protocol === "http:") {
      localStorage.setItem("token", ${JSON.stringify(token)});
      localStorage.setItem("settings:reader", JSON.stringify({
        reader_mode: "${mode === "continuous" ? "Continous" : "Paged"}", display_mode: "${mode === "double" ? "Double" : "Single"}",
        padding: false, direction: "LeftToRight", background: "White", fit: "All"
      }));
    }` }, sessionId);
    const reader = new Reader();
    Object.assign(reader, { sessionId, mode });
    await call("Page.navigate", { url: `${origin}/manga/1` }, sessionId);
    await reader.openChapter();
    return reader;
  }

  async evaluate(expression) {
    const result = await call("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true }, this.sessionId);
    if (result.exceptionDetails) throw Error(JSON.stringify(result.exceptionDetails));
    return result.result.value;
  }

  until(condition) {
    return eventually(() => this.evaluate(condition).catch(() => false), condition);
  }

  /** Opens the manga's only listed chapter where it was left. */
  async openChapter() {
    await this.until(`location.pathname === "/manga/1" && !!document.querySelector("#chapters li span")`);
    await this.evaluate(`for (const type of ["mousedown", "mouseup"])
      document.querySelector("#chapters li span").dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true }))`);
    await this.opened(1);
  }

  async opened(chapter) {
    await this.until(`location.pathname === "/chapter/${chapter}"
      && document.querySelector("#page-list img[src*='${chapter}-']")?.naturalWidth > 0`);
  }

  page() { return this.evaluate("Number(location.hash.slice(1))"); }

  /** Goes to a page and then runs `next`, before the browser does anything else. */
  async turnTo(page, next = "") {
    const turn = this.mode === "continuous"
      ? `document.getElementById("${page - 1}").scrollIntoView(); await new Promise((done) => addEventListener("scroll", () => setTimeout(done), { once: true }));`
      : `while (Number(location.hash.slice(1)) < ${page}) document.getElementById("next").click();
         while (Number(location.hash.slice(1)) > ${page}) document.getElementById("prev").click();`;
    await this.evaluate(`(async () => { ${turn} ${next} })()`);
  }
}

test("returning to a tab starts a new session while an older save is in flight", async (t) => {
  const reader = await Reader.open(t, "single");
  await eventually(() => orders[1]);
  const original = orders[1].readerId;
  let release;
  answer = (count) => count === 2 && new Promise((resolve) => { release = resolve; });
  await reader.turnTo(3);
  await eventually(() => release);
  await resolve("UpdatePageReadAt", { chapterId: 1, readerId: ++session, sequence: 1, page: 6, isComplete: false });
  release();
  await delay(200);
  assert.equal(saved[1].lastPage, 6);
  await reader.evaluate('document.dispatchEvent(new Event("visibilitychange", { bubbles: true }))');
  await reader.turnTo(5);
  await eventually(() => saved[1].lastPage === 4);
  assert.notEqual(orders[1].readerId, original);
});

for (const displaced of [false, true]) {
  test(`reactivation retries a failed request (displaced: ${displaced})`, async (t) => {
    const reader = await Reader.open(t, "single");
    await eventually(() => orders[1]);
    if (displaced) {
      await resolve("UpdatePageReadAt", { chapterId: 1, readerId: ++session, sequence: 1, page: 6, isComplete: false });
    }
    const previous = orders[1].readerId;
    let attempts = 0;
    activate = (readerSession) => ++attempts === 1 ? null : { readerSession };
    await reader.evaluate('document.dispatchEvent(new Event("visibilitychange", { bubbles: true }))');
    await reader.turnTo(5);
    await eventually(() => saved[1].lastPage === 4);
    assert.equal(attempts, 2);
    assert.ok(orders[1].readerId > previous);
  });
}

test("a reader can keep saving when both activation attempts fail", async (t) => {
  const reader = await Reader.open(t, "single");
  await eventually(() => orders[1]);
  const original = orders[1].readerId;
  let attempts = 0;
  activate = () => { attempts++; return null; };
  await reader.evaluate('document.dispatchEvent(new Event("visibilitychange", { bubbles: true }))');
  await reader.turnTo(5);
  await eventually(() => saved[1].lastPage === 4);
  assert.equal(attempts, 2);
  assert.equal(orders[1].readerId, original);
});

test("a slow chapter response preserves the newer tab activation", async (t) => {
  const reader = await Reader.open(t, "single");
  let release, activation;
  waitForChapter = (id) => id === 2 && new Promise((done) => { release = done; });
  activate = (readerSession) => {
    activation = readerSession;
    return { readerSession };
  };
  await reader.evaluate('document.getElementById("next-chapter-btn").click()');
  await eventually(() => release);
  await reader.evaluate('document.dispatchEvent(new Event("visibilitychange", { bubbles: true }))');
  await eventually(() => activation);
  release();
  await reader.opened(2);
  await reader.turnTo(5);
  await eventually(() => saved[2]?.lastPage === 4);
  assert.equal(orders[2].readerId, activation);
});

for (const mode of ["single", "double", "continuous"]) {
  test(`${mode}: leaving right after a page turn saves it`, { timeout: 20000 }, async (t) => {
    const reader = await Reader.open(t, mode);
    // The manga's page has to wait for it.
    answer = () => delay(200);
    await reader.turnTo(5, "history.back();");
    await reader.openChapter();
    assert.equal(await reader.page(), 5);
    assert.deepEqual(saved, { 1: { lastPage: 4, isComplete: false } });

    // Also one back, and when another chapter opens.
    await reader.turnTo(3, `document.getElementById("next-chapter-btn").click();`);
    await reader.opened(2);
    await eventually(() => saved[1].lastPage === 2);
  });

  test(`${mode}: a slow save does not replace a newer one`, { timeout: 20000 }, async (t) => {
    const reader = await Reader.open(t, mode);
    await eventually(() => saves.length === 1);
    let release;
    answer = (count) => count === 2 && new Promise((resolve) => { release = resolve; });
    await reader.turnTo(3);
    await eventually(() => saves.length === 2);
    await reader.turnTo(5);
    await delay(700);
    await reader.turnTo(7);
    await delay(700);
    assert.equal(saves.length, 2, "one at a time");
    release();
    await eventually(() => saved[1].lastPage === 6);
    await delay(300);
    assert.deepEqual(saves, [[1, 1, false], [1, 3, false], [1, 7, false]], "only the newest of those that waited");
  });

  test(`${mode}: closing the page saves the last page turn`, { timeout: 20000 }, async (t) => {
    const reader = await Reader.open(t, mode);
    await eventually(() => saves.length === 1);
    let release;
    answer = (count) => count === 2 && new Promise((resolve) => { release = resolve; });
    await reader.turnTo(3);
    await eventually(() => saves.length === 2);
    // One waits for the running save, and the last one for another page turn.
    await reader.turnTo(5);
    await delay(700);
    await reader.turnTo(7);
    await call("Page.navigate", { url: "about:blank" }, reader.sessionId);
    await eventually(() => saves.length === 3);
    assert.deepEqual(saves[2], [1, 7, false]);
    await eventually(() => saved[1]?.lastPage === 6);
    release();
    await delay(200);
    assert.equal(saved[1].lastPage, 6);
  });

  test(`${mode}: a completed chapter stays completed when going back`, { timeout: 20000 }, async (t) => {
    const reader = await Reader.open(t, mode);
    if (mode === "continuous") {
      await reader.evaluate("scrollTo(0, document.documentElement.scrollHeight)");
      await delay(200);
      await reader.evaluate("scrollTo(0, document.documentElement.scrollHeight)");
    } else {
      await reader.turnTo(mode === "double" ? 9 : 10);
    }
    await eventually(() => saved[1]?.isComplete);
    assert.equal(saved[1].lastPage, 9);

    await reader.turnTo(3, "history.back();");
    await reader.openChapter();
    assert.deepEqual(saved, { 1: { lastPage: 2, isComplete: true } });
    assert.equal(await reader.page(), 3);
    assert.equal(saves.filter(([, , isComplete]) => isComplete).length, 1);
  });
}

test("continuous: reopening a chapter stays on its page", { timeout: 20000 }, async (t) => {
  saved[1] = { lastPage: 6, isComplete: false };
  const reader = await Reader.open(t, "continuous");
  for (let i = 1; i <= 3; i++) {
    await eventually(() => saves.length === i);
    await delay(300);
    assert.equal(await reader.page(), 7);
    await reader.evaluate("history.back()");
    await reader.openChapter();
  }
  assert.deepEqual(saves, Array(3).fill([1, 7, false]));
});

test("continuous: opening a chapter with several pages on the screen stays on its page", { timeout: 20000 }, async (t) => {
  pageCount = 40;
  pageHeight = 60;
  saved[1] = { lastPage: 10, isComplete: false };
  const reader = await Reader.open(t, "continuous");
  await delay(1500);
  assert.equal(await reader.page(), 11);
  assert.ok(saves.every(([, page, isComplete]) => page === 11 && !isComplete), JSON.stringify(saves));

  await reader.evaluate("scrollBy(0, 100)");
  await reader.until("Number(location.hash.slice(1)) > 11");
});

test("closing the page after leaving the reader saves the last page turn", { timeout: 20000 }, async (t) => {
  const reader = await Reader.open(t, "single");
  await eventually(() => saves.length === 1);
  let release;
  answer = (count) => count === 2 && new Promise((resolve) => { release = resolve; });
  await reader.turnTo(3);
  await eventually(() => saves.length === 2);
  await reader.turnTo(5, "history.back();");
  await reader.until(`location.pathname === "/manga/1"`);
  await call("Page.navigate", { url: "about:blank" }, reader.sessionId);
  await eventually(() => saves.length === 3);
  assert.deepEqual(saves[2], [1, 5, false]);
  release();
});

test("changing the reader mode keeps the page", { timeout: 20000 }, async (t) => {
  const reader = await Reader.open(t, "continuous");
  const change = async (mode) => {
    const option = `[...document.querySelectorAll("button")].find((button) => button.textContent.trim() === "${mode}")`;
    if (!await reader.evaluate(`!!${option}`)) await reader.evaluate(`[...document.querySelectorAll(".topbar button")].at(-1).click()`);
    await reader.until(`!!${option}`);
    await reader.evaluate(`${option}.click()`);
    await delay(500);
  };
  await reader.turnTo(3);
  await change("Paged");
  reader.mode = "single";
  await reader.turnTo(6);
  await change("Continous");
  await delay(700);
  assert.equal(await reader.page(), 6);
  assert.equal(saved[1].lastPage, 5);
});

test("a completion that waited is not lost to a newer page", { timeout: 20000 }, async (t) => {
  const reader = await Reader.open(t, "single");
  await eventually(() => saves.length === 1);
  let release;
  answer = (count) => count === 2 && new Promise((resolve) => { release = resolve; });
  await reader.turnTo(3);
  await eventually(() => saves.length === 2);
  await reader.turnTo(10);
  await delay(700);
  await reader.turnTo(6);
  await delay(700);
  release();
  await eventually(() => saves.length === 3);
  assert.deepEqual(saves[2], [1, 6, true]);
});

test("a completion that waited does not count for whoever signs in next", { timeout: 20000 }, async (t) => {
  const reader = await Reader.open(t, "single");
  await eventually(() => saves.length === 1);
  let release;
  answer = (count) => count === 2 && new Promise((resolve) => { release = resolve; });
  await reader.turnTo(3);
  await eventually(() => saves.length === 2);
  await reader.turnTo(10);
  await delay(700);
  await reader.evaluate(`localStorage.setItem("token", ${JSON.stringify(otherToken)})`);
  await reader.turnTo(6);
  await delay(700);
  release();
  await eventually(() => saves.length === 3);
  assert.deepEqual(saves[2], [1, 6, false]);
});

test("a completion that failed is sent again", { timeout: 20000 }, async (t) => {
  const reader = await Reader.open(t, "single");
  await eventually(() => saves.length === 1);
  answer = (count) => count === 2 && "error";
  await reader.turnTo(10);
  await eventually(() => saves.length === 2);
  await delay(100);
  await reader.evaluate(`document.getElementById("next").click()`);
  await reader.opened(2);
  await eventually(() => saved[1].isComplete);
});

test("opening a chapter for a moment does not save it", { timeout: 20000 }, async (t) => {
  const reader = await Reader.open(t, "single");
  await reader.evaluate("history.back()");
  await reader.until(`location.pathname === "/manga/1"`);
  await delay(700);
  assert.deepEqual(saves, []);
});

test("nothing is saved for whoever signs in next", { timeout: 20000 }, async (t) => {
  const reader = await Reader.open(t, "single");
  await reader.turnTo(5, `localStorage.setItem("token", ${JSON.stringify(otherToken)}); history.back();`);
  await delay(700);
  assert.deepEqual(saves, []);
});

test("turning back before the debounce keeps completion", { timeout: 20000 }, async (t) => {
  const reader = await Reader.open(t, "single");
  await eventually(() => saves.length === 1);
  await reader.turnTo(10);
  await reader.turnTo(6);
  await eventually(() => saved[1]?.lastPage === 5);
  assert.equal(saved[1].isComplete, true);
});

test("a failed refresh keeps the chapters of a manga", { timeout: 20000 }, async (t) => {
  const reader = await Reader.open(t, "single");
  await call("Page.navigate", { url: `${origin}/manga/1` }, reader.sessionId);
  const list = `!!document.querySelector("#chapters li span") && document.body.innerText.includes("Source")`;
  await reader.until(list);

  const [chapters, fromSource, fromServer] = ["RefreshChapters", "FetchMangaDetail true", "FetchMangaDetail false"];
  for (const [refused, expected, error] of [
    [[], [chapters, fromSource], /^$/],
    [[chapters], [chapters, fromServer], /^failed to refresh: .*RefreshChapters failed$/],
    [[fromSource], [chapters, fromSource, fromServer], /^failed to refresh: .*FetchMangaDetail failed$/],
    [[chapters, fromServer], [chapters, fromServer], /FetchMangaDetail failed$/],
  ]) {
    const operations = [];
    refuse = (operation, { refresh }) => {
      const name = refresh === undefined ? operation : `${operation} ${refresh}`;
      operations.push(name);
      return refused.includes(name);
    };
    await reader.evaluate(`document.querySelector("#refresh-btn").click()`);
    await eventually(() => operations.length >= expected.length, `${expected} instead of ${operations}`);
    await delay(200);
    assert.deepEqual(operations, expected);
    assert.ok(await reader.evaluate(list), `the page is empty without ${refused}`);
    assert.match(await reader.evaluate(`document.querySelector(".snackbar span")?.textContent ?? ""`), error);
  }
});
