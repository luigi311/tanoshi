// Build first: cd crates/tanoshi-web && dx bundle --web --release -p tanoshi-web --profile wasm-release --debug-symbols false
// Run: node --test crates/tanoshi-web/scripts/reader-rendering.test.cjs
// Optional: TANOSHI_WEB_DIST=/path/to/dist/public CHROMIUM=/path/to/chromium
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const dist = path.resolve(process.env.TANOSHI_WEB_DIST || path.join(__dirname, "../dist/public"));
const pageCount = 400;
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const image = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aN1sAAAAASUVORK5CYII=", "base64");
const shortPanel = '<svg xmlns="http://www.w3.org/2000/svg" width="400" height="40"><rect width="400" height="40" fill="red"/></svg>';
const doubleCases = new Map([
  ["double portrait before landscape", { dimensions: [[800, 400], [400, 800]], order: [1, 0], paired: false }],
  ["double landscape before portrait", { dimensions: [[800, 400], [400, 800]], order: [0, 1], paired: false }],
  ["double portraits second first", { dimensions: [[400, 800], [400, 800]], order: [1, 0], paired: true }],
  ["double portraits first first", { dimensions: [[400, 800], [400, 800]], order: [0, 1], paired: true }],
  ["double current error and retry", { dimensions: [null, [400, 800]], order: [1], currentError: true }],
  ["double late previous landscape", { dimensions: [null, [800, 400], [400, 800]], order: [2, 1], startPage: 3, latePrevious: true }],
  ["double landscape two pages back", { dimensions: [[800, 400], [400, 800], [800, 400]], order: [2, 1, 0], startPage: 3, latePrevious: true }],
  ["single to double portraits", { dimensions: [[400, 800], [400, 800]], order: [0, 1], paired: true, switchMode: true }],
  ["single to double landscape", { dimensions: [[800, 400], [400, 800]], order: [0, 1], paired: false, switchMode: true }],
  ["continuous to double portraits", { dimensions: [[400, 800], [400, 800]], order: [0, 1], paired: true, switchMode: true }],
]);

test("image updates preserve unrelated reader pages", { timeout: 60000 }, async (t) => {
  assert.ok(fs.existsSync(path.join(dist, "index.html")), "build tanoshi-web before running this test");
  const pendingImages = new Map();
  let shortPanels = false;
  let loggedIn = true;
  let lastLoginVariables = null;
  const server = http.createServer((request, response) => {
    const pathname = new URL(request.url, "http://fixture").pathname;
    // Hold images so load/error events can be tested independently.
    if (pathname.startsWith("/image/")) {
      if (shortPanels) {
        response.writeHead(200, { "Content-Type": "image/svg+xml", "Cache-Control": "no-store" });
        response.end(shortPanel);
        return;
      }
      pendingImages.set(pathname, response);
      return;
    }
    if (pathname === "/sw.js") {
      response.writeHead(200, { "Content-Type": "text/javascript" });
      response.end("");
      return;
    }
    if (pathname === "/graphql") {
      let body = "";
      request.on("data", (chunk) => { body += chunk; });
      request.on("end", () => {
        const { operationName, variables } = JSON.parse(body);
        if (operationName === "UserLogin") lastLoginVariables = variables;
        const signedIn = request.headers.authorization === "Bearer new-token";
        const results = {
          FetchServerStatus: { serverStatus: { activated: true, loggedin: loggedIn || signedIn, isAdmin: true, version: signedIn ? "signed-in" : "test" } },
          UserLogin: { login: "new-token" },
          ReaderSession: { readerSession: Date.now() },
          FetchChapter: { readerSession: Date.now(), chapter: {
            title: "Reader fixture", number: 1, prev: null, next: null,
            source: { id: 1, url: "https://fixture.invalid" },
            manga: { id: 1, title: "Reader fixture" },
            pages: Array.from({ length: pageCount }, (_, index) => `page-${index}.png`),
          } },
          FetchMangaDetail: { manga: {
            id: 1, title: "Reader fixture", author: ["Author"], genre: ["Action"],
            coverUrl: "page-0.png", description: "Fixture", status: "Ongoing", isFavorite: true,
            link: "https://fixture.invalid", source: { id: 1, name: "Source 1", icon: "" },
            trackers: [], nextChapter: null,
            chapters: [
              { id: 101, title: "Opening", number: 1, scanlator: "Scan", uploaded: "2026-01-01T00:00:00",
                readProgress: { at: "2026-01-02T00:00:00", lastPage: 2, isComplete: false },
                downloadedPath: null, isRemoved: false, downloadStatus: null },
            ],
          } },
          UpdatePageReadAt: { updatePageReadAt: 1 },
        };
        response.writeHead(200, { "Content-Type": "application/json" });
        response.end(JSON.stringify(operationName in results
          ? { data: results[operationName] }
          : { errors: [{ message: `Unexpected operation: ${operationName}` }] }));
      });
      return;
    }
    let file = path.join(dist, pathname);
    if (!fs.existsSync(file) || !fs.statSync(file).isFile()) file = path.join(dist, "index.html");
    const mime = { ".js": "text/javascript", ".wasm": "application/wasm", ".css": "text/css", ".html": "text/html", ".png": "image/png" };
    response.writeHead(200, { "Content-Type": mime[path.extname(file)] || "application/octet-stream" });
    fs.createReadStream(file).pipe(response);
  });
  t.after(() => { server.closeAllConnections(); server.close(); });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const origin = `http://127.0.0.1:${server.address().port}`;
  const profile = fs.mkdtempSync(path.join(os.tmpdir(), "tanoshi-reader-test-"));
  const browser = spawn(process.env.CHROMIUM || "chromium", [
    "--headless", "--disable-gpu", "--no-first-run", "--remote-debugging-pipe", `--user-data-dir=${profile}`,
  ], { stdio: ["ignore", "ignore", "pipe", "pipe", "pipe"] });
  t.after(async () => {
    if (browser.pid && browser.exitCode === null && browser.signalCode === null) {
      const exited = new Promise((resolve) => browser.once("exit", resolve));
      browser.kill();
      await exited;
    }
    fs.rmSync(profile, { recursive: true, force: true });
  });

  let sequence = 0, buffer = "", stderr = "";
  const calls = new Map();
  const sessionExceptions = new Map();
  const rejectCalls = (error) => {
    for (const call of calls.values()) call.reject(error);
    calls.clear();
  };
  browser.on("error", rejectCalls);
  browser.on("exit", () => rejectCalls(new Error(`Chromium exited: ${stderr.slice(-1000)}`)));
  browser.stderr.on("data", (chunk) => { stderr += chunk; });
  browser.stdio[4].on("data", (chunk) => {
    buffer += chunk;
    let end;
    while ((end = buffer.indexOf("\0")) >= 0) {
      const message = JSON.parse(buffer.slice(0, end));
      buffer = buffer.slice(end + 1);
      const call = calls.get(message.id);
      if (call) {
        calls.delete(message.id);
        message.error ? call.reject(new Error(JSON.stringify(message.error))) : call.resolve(message.result);
      } else if (message.method === "Runtime.exceptionThrown" && sessionExceptions.has(message.sessionId)) {
        const d = message.params.exceptionDetails;
        sessionExceptions.get(message.sessionId).push(d.exception?.description || d.text);
      }
    }
  });
  const call = (method, params = {}, sessionId) => new Promise((resolve, reject) => {
    const id = ++sequence;
    calls.set(id, { resolve, reject });
    browser.stdio[3].write(JSON.stringify({ id, method, params, sessionId }) + "\0");
  });

  for (const mode of ["continuous scroll", "continuous scroll narrow", "continuous resume", "continuous", "single", "double", ...doubleCases.keys()]) {
    await t.test(mode, async (t) => {
      pendingImages.clear();
      shortPanels = false;
      loggedIn = true;
      const { browserContextId } = await call("Target.createBrowserContext");
      t.after(() => call("Target.disposeBrowserContext", { browserContextId }));
      const { targetId } = await call("Target.createTarget", { url: "about:blank", browserContextId });
      const { sessionId } = await call("Target.attachToTarget", { targetId, flatten: true });
      const rpc = (method, params) => call(method, params, sessionId);
      const evaluate = async (expression) => {
        const result = await rpc("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
        if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails));
        return result.result.value;
      };
      const until = async (expression) => {
        for (let attempt = 0; attempt < 100; attempt++) {
          if (await evaluate(expression)) return;
          await delay(50);
        }
        assert.fail(`Timed out waiting for ${expression}`);
      };
      await rpc("Page.enable");
      if (mode.endsWith("narrow")) {
        await rpc("Emulation.setDeviceMetricsOverride", { width: 360, height: 800, deviceScaleFactor: 1, mobile: false });
      }
      await rpc("Page.addScriptToEvaluateOnNewDocument", { source: `
        localStorage.setItem("token", "test");
        localStorage.setItem("settings:reader", JSON.stringify({
          reader_mode: "${mode.startsWith("continuous") ? "Continous" : "Paged"}",
          display_mode: "${mode.startsWith("double") ? "Double" : "Single"}",
          padding: false, direction: "LeftToRight", background: "White", fit: "All"
        }));
      ` });
      const startPage = doubleCases.get(mode)?.startPage || (mode.endsWith("resume") ? 101 : 1);
      await rpc("Page.navigate", { url: `${origin}/chapter/1#${startPage}` });
      await until(`document.querySelectorAll("#page-list img").length === ${pageCount}`);
      await evaluate(`
        window.originalPages = [...document.querySelectorAll("#page-list img")];
        window.changes = { added: 0, removed: 0 };
        new MutationObserver(records => {
          for (const record of records) {
            changes.added += [...record.addedNodes].filter(node => node.tagName === "IMG").length;
            changes.removed += [...record.removedNodes].filter(node => node.tagName === "IMG").length;
          }
        }).observe(document.querySelector("#page-list"), { childList: true });
      `);

      if (doubleCases.has(mode)) {
        const { dimensions, order, paired, latePrevious, switchMode, currentError } = doubleCases.get(mode);
        const visiblePages = () => evaluate('[...document.getElementById("page-list").children].filter(node => getComputedStyle(node).display !== "none").map(node => node.id)');
        for (const index of order) {
          const pathname = `/image/page-${index}.png`;
          for (let attempt = 0; !pendingImages.has(pathname) && attempt < 100; attempt++) await delay(50);
          const response = pendingImages.get(pathname);
          assert.ok(response, `page ${index + 1} was requested`);
          const [width, height] = dimensions[index];
          response.writeHead(200, { "Content-Type": "image/svg+xml", "Cache-Control": "max-age=3600" });
          response.end(`<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}"><rect width="${width}" height="${height}" fill="red"/></svg>`);
          await until(`document.querySelectorAll("#page-list img")[${index}].naturalWidth === ${width} && document.querySelectorAll("#page-list img")[${index}].naturalHeight === ${height}`);
          await delay(50);
          if (index === 1) await evaluate('window.secondPage = document.getElementById("1")');
          if (index === 2) await evaluate('window.thirdPage = document.getElementById("2")');
          if (index === 1 && order[0] === 1) {
            assert.deepEqual(await visiblePages(), ["0"], "wait for the current page's dimensions before pairing");
            await evaluate('document.getElementById("next").click()');
            await until('location.hash === "#2"');
            await evaluate('document.getElementById("prev").click()');
            await until('location.hash === "#1"');
          }
        }
        if (currentError) {
          // Error placeholders remain eligible for pairing, including when both pages fail.
          for (const index of [0, 1]) {
            await evaluate(`document.getElementById("${index}").dispatchEvent(new Event("error"))`);
            await until(`document.getElementById("${index}")?.querySelector("button")`);
            assert.deepEqual(await visiblePages(), ["0", "1"]);
            await evaluate('document.getElementById("next").click()');
            await until('location.hash === "#3"');
            await evaluate('document.getElementById("prev").click()');
            await until('location.hash === "#1"');
          }
          // Retrying restores an unresolved current page while the next page still has an error.
          await evaluate('document.getElementById("0").querySelector("button").click()');
          await until('document.getElementById("0")?.tagName === "IMG"');
          assert.ok(await evaluate('document.getElementById("0").getAttribute("src")'), "retrying a failed visible page must immediately set src");
          assert.deepEqual(await visiblePages(), ["0"]);
          await evaluate('document.getElementById("next").click()');
          await until('location.hash === "#2"');
          await evaluate('document.getElementById("prev").click()');
          await until('location.hash === "#1"');
          // Only the error placeholders swap nodes; loads update images in place.
          assert.deepEqual(await evaluate("changes"), { added: 1, removed: 2 });
          assert.equal(await evaluate("originalPages.slice(2).every(node => node.isConnected)"), true);
          return;
        }
        if (switchMode) {
          // Delay the new nodes' load handlers so the initial spread must use existing dimensions.
          await evaluate(`
            window.oldPageList = document.getElementById("page-list");
            window.blockedLoads = 0;
            document.addEventListener("load", event => {
              if (event.target.matches?.("#page-list img")) {
                blockedLoads++;
                event.stopImmediatePropagation();
              }
            }, true);
            const buttons = [...document.querySelectorAll(".reader-settings button")];
            buttons.find(button => button.textContent === "Paged").click();
            buttons.find(button => button.textContent === "Double").click();
          `);
          await until('document.getElementById("page-list") !== oldPageList && blockedLoads >= 2');
          assert.deepEqual(await evaluate('[...document.querySelectorAll("#page-list img")].filter(img => getComputedStyle(img).display !== "none").map(img => img.id)'), paired ? ["0", "1"] : ["0"],
            "the spread must be correct before new image load handlers run");
          assert.equal(await evaluate('document.getElementById("0").style.width'), paired ? "50%" : "initial");
          await evaluate('document.getElementById("next").click()');
          await until(`location.hash === "#${paired ? 3 : 2}"`);
          return;
        }
        if (latePrevious) {
          assert.equal(await evaluate('document.getElementById("2") === thirdPage'), true);
          await evaluate('document.getElementById("prev").click()');
          await until('location.hash === "#2"');
          assert.deepEqual(await evaluate('[...document.querySelectorAll("#page-list img")].filter(img => getComputedStyle(img).display !== "none").map(img => img.id)'), ["1"]);
          await evaluate('document.getElementById("next").click()');
          await until('location.hash === "#3"');
          assert.deepEqual(await evaluate("changes"), { added: 0, removed: 0 });
          if (mode === "double late previous landscape") {
            // Page 2 is portrait and page 3 is still unloaded, so failing and retrying page 2
            // leaves DoublePageLayout completely unchanged (show_second stays false).
            const originalSrc = await evaluate('document.getElementById("2").getAttribute("src")');
            assert.ok(originalSrc, "the page must have a src before it fails");
            await evaluate('document.getElementById("2").dispatchEvent(new Event("error"))');
            await until('document.getElementById("2")?.querySelector("button")');
            assert.deepEqual(await visiblePages(), ["2"]);
            await evaluate('document.getElementById("2").querySelector("button").click()');
            await until('document.getElementById("2")?.tagName === "IMG"');
            assert.equal(await evaluate('document.getElementById("2").getAttribute("src")'), originalSrc,
              "retrying a failed double page when layout is unchanged must restore its src");
            assert.deepEqual(await visiblePages(), ["2"], "the retried page must stay visible");
          }
          return;
        }
        const spread = await evaluate(`({
          visible: [...document.querySelectorAll("#page-list img")].filter(img => getComputedStyle(img).display !== "none").map(img => img.id),
          width: document.getElementById("0").style.width,
          preservedSecond: document.getElementById("1") === secondPage,
          preservedOther: originalPages.slice(2).every(img => img.isConnected)
        })`);
        assert.deepEqual(spread.visible, paired ? ["0", "1"] : ["0"], "visibility must follow both pages' dimensions, regardless of load order");
        assert.equal(spread.width, paired ? "50%" : "initial");
        assert.equal(spread.preservedSecond, true, "loading the first page must retain its neighbour");
        assert.equal(spread.preservedOther, true, "unrelated reader pages must retain their DOM");
        assert.deepEqual(await evaluate("changes"), { added: 0, removed: 0 }, "loading pages must update images in place");
        await evaluate('document.getElementById("next").click()');
        await until(`location.hash === "#${paired ? 3 : 2}"`);
        await evaluate('document.getElementById("prev").click()');
        await until('location.hash === "#1"');
        assert.deepEqual(await evaluate("changes"), { added: 0, removed: 0 }, "navigation must not replace images");
        return;
      }

      if (mode.startsWith("continuous scroll") || mode.endsWith("resume")) {
        // Jump far down while requests are pending, then stop scrolling as panels load.
        if (!mode.endsWith("resume")) {
          await evaluate('document.getElementById("100").scrollIntoView()');
          await until('location.hash === "#101"');
        } else {
          for (let attempt = 0; !pendingImages.has("/image/page-100.png") && attempt < 100; attempt++) await delay(50);
          assert.ok(pendingImages.has("/image/page-100.png"), "request the bookmarked page before restoring its scroll position");
          await delay(200);
          assert.equal(await evaluate("location.hash"), "#101", "a delayed image must not reset the bookmarked page");
        }
        shortPanels = true;
        for (const response of pendingImages.values()) {
          if (!response.destroyed) {
            response.writeHead(200, { "Content-Type": "image/svg+xml", "Cache-Control": "no-store" });
            response.end(shortPanel);
          }
        }
        await delay(1000);
        assert.ok(await evaluate("scrollY > 10000"), "keep the reader far down the chapter");
        const visible = await evaluate(`
          [...document.querySelectorAll("#page-list img")].filter(img => {
            const rect = img.getBoundingClientRect();
            return rect.bottom > 0 && rect.top < innerHeight;
          }).map(img => ({ id: img.id, src: img.getAttribute("src"), complete: img.complete,
            height: img.naturalHeight, loading: img.classList.contains("continuous-image-loading") }))
        `);
        assert.ok(visible.length > 0);
        assert.ok(visible.every(img => img.src && img.complete && img.height > 0 && !img.loading),
          `visible panels must load without another scroll: ${JSON.stringify(visible)}`);
        return;
      }

      // Complete an actual request, including the cached reload of its replacement.
      for (let attempt = 0; !pendingImages.has("/image/page-0.png") && attempt < 100; attempt++) await delay(50);
      const first = pendingImages.get("/image/page-0.png");
      assert.ok(first, "the first page was requested");
      first.writeHead(200, { "Content-Type": "image/png", "Cache-Control": "max-age=3600" });
      first.end(image);
      // Loading updates the image in place: no page's DOM is replaced.
      await until("originalPages[0].complete && originalPages[0].naturalWidth > 0");
      if (mode === "continuous") {
        await until('!document.getElementById("0").classList.contains("continuous-image-loading")');
      }
      await delay(100);
      assert.deepEqual(await evaluate("changes"), { added: 0, removed: 0 });
      assert.equal(await evaluate("originalPages.filter(node => node.isConnected).length"), pageCount);

      // Separate updates stay in place too.
      for (let index = 1; index < 10; index++) {
        await evaluate(`originalPages[${index}].dispatchEvent(new Event("load"))`);
        if (mode === "continuous") {
          await until(`!originalPages[${index}].classList.contains("continuous-image-loading")`);
        }
      }
      await delay(100);
      assert.deepEqual(await evaluate("changes"), { added: 0, removed: 0 });
      assert.equal(await evaluate("originalPages.filter(node => node.isConnected).length"), pageCount);

      // Error and retry replace just that page, keeping its slot and neighbours.
      await evaluate('originalPages[10].dispatchEvent(new Event("error"))');
      await until('document.getElementById("10")?.querySelector("button")');
      assert.equal(await evaluate("changes.removed"), 1);
      assert.equal(await evaluate("originalPages.slice(11).every(node => node.isConnected)"), true);
      assert.equal(await evaluate("originalPages.slice(0, 10).every(node => node.isConnected)"), true);
      await evaluate('document.getElementById("10").querySelector("button").click()');
      await until(`document.querySelectorAll("#page-list img").length === ${pageCount}`);
      assert.deepEqual(await evaluate("changes"), { added: 1, removed: 1 });
      assert.equal(await evaluate('document.querySelectorAll("#page-list img")[10].getAttribute("src")'), null);
    });
  }

  await t.test("chapter click and touch open reader", async (t) => {
    pendingImages.clear();
    shortPanels = true;
    const { browserContextId } = await call("Target.createBrowserContext");
    t.after(() => call("Target.disposeBrowserContext", { browserContextId }));
    const { targetId } = await call("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await call("Target.attachToTarget", { targetId, flatten: true });
    const rpc = (method, params) => call(method, params, sessionId);
    const evaluate = async (expression) => {
      const result = await rpc("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
      if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails));
      return result.result.value;
    };
    const until = async (expression) => {
      for (let attempt = 0; attempt < 100; attempt++) {
        if (await evaluate(expression)) return;
        await delay(50);
      }
      assert.fail(`Timed out waiting for ${expression}`);
    };
    await rpc("Page.enable");
    // Paged mode shows one page at the size of the viewport, whatever its image's.
    await rpc("Page.addScriptToEvaluateOnNewDocument", { source: `
      localStorage.setItem("token", "test");
      localStorage.setItem("settings:reader", JSON.stringify({
        reader_mode: "Paged", display_mode: "Single", padding: false, direction: "LeftToRight", background: "White", fit: "All"
      }));
    ` });
    const bookmarkOpened = async (gesture) => {
      await until('location.pathname === "/chapter/101" && location.hash === "#3"');
      await until(`document.querySelectorAll("#page-list img").length === ${pageCount}`);
      await until('document.querySelectorAll("#page-list img")[2].naturalWidth > 0');
      const displayed = await evaluate(`[...document.querySelectorAll("#page-list img")].filter(img => {
        const rect = img.getBoundingClientRect();
        return rect.height > 0 && rect.top < innerHeight && rect.bottom > 0;
      }).map(img => new URL(img.src).pathname)`);
      assert.deepEqual(displayed, ["/image/page-2.png"], `${gesture} must display the bookmarked page`);
    };
    await rpc("Page.navigate", { url: `${origin}/manga/1` });
    await until('document.querySelector("#chapters li span")');
    // Mouse click on chapter row opens reader at saved page.
    await evaluate(`
      const el = document.querySelector("#chapters li span");
      el.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true }));
      el.dispatchEvent(new MouseEvent("mouseup", { bubbles: true, cancelable: true }));
    `);
    await bookmarkOpened("a click");
    // Go back and verify touch tap (including text-node target) opens reader too.
    await evaluate("history.back()");
    await until('location.pathname === "/manga/1" && !!document.querySelector("#chapters li span")');
    await evaluate(`
      const text = document.querySelector("#chapters li span").firstChild;
      text.dispatchEvent(new Event("touchstart", { bubbles: true, cancelable: true }));
      text.dispatchEvent(new Event("touchend", { bubbles: true, cancelable: true }));
    `);
    await bookmarkOpened("a tap");
  });

  await t.test("logged out status redirects to login without panicking", async (t) => {
    pendingImages.clear();
    shortPanels = false;
    loggedIn = false;
    lastLoginVariables = null;
    t.after(() => { loggedIn = true; });
    const { browserContextId } = await call("Target.createBrowserContext");
    t.after(() => call("Target.disposeBrowserContext", { browserContextId }));
    const { targetId } = await call("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await call("Target.attachToTarget", { targetId, flatten: true });
    const rpc = (method, params) => call(method, params, sessionId);
    const evaluate = async (expression) => {
      const result = await rpc("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
      if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails));
      return result.result.value;
    };
    const until = async (expression) => {
      for (let attempt = 0; attempt < 100; attempt++) {
        if (await evaluate(expression)) return;
        await delay(50);
      }
      assert.fail(`Timed out waiting for ${expression}`);
    };
    const exceptions = [];
    sessionExceptions.set(sessionId, exceptions);
    t.after(() => sessionExceptions.delete(sessionId));
    await rpc("Page.enable");
    await rpc("Runtime.enable");
    await rpc("Page.navigate", { url: `${origin}/library` });
    await until('location.pathname === "/login" && !!document.querySelector("form input") && !!document.querySelector("form button")');
    // Enter username and submit the login form to verify the app still handles events after redirect.
    await evaluate(`
      const input = document.querySelector("form input");
      input.value = "alice";
      input.dispatchEvent(new Event("input", { bubbles: true }));
      document.querySelector("form button").click();
    `);
    const librariesOpen = 'location.pathname === "/libraries" && !!document.querySelector(".topbar .title") && !document.querySelector("form")';
    await until(librariesOpen);
    assert.equal(lastLoginVariables?.login?.username, "alice", "login form must submit the entered username");
    // Only the status refreshed with the new token has this version, and applying it must keep the session.
    await evaluate(`document.querySelector('.bottombar a[href="/settings"]').click()`);
    await until('location.pathname === "/settings" && [...document.querySelectorAll(".content > span")].some(label => label.textContent === "vsigned-in")');
    await evaluate("history.back()");
    await until(librariesOpen);
    assert.deepEqual(exceptions, [], "logged-out redirect must not trigger runtime panics");
  });
});
